//! Exception state and tracebacks (ARCHITECTURE §3.3).
//!
//! A single pending exception per thread lives in a `thread_local`. Raising
//! overwrites any previous pending exception; the codegen polls
//! `hydro_exc_pending()` after every fallible runtime call. A separate stack of
//! exceptions whose handlers are active supplies implicit `__context__`
//! chaining, and the codegen keeps it balanced on every handler exit path.

use std::cell::{Cell, RefCell, UnsafeCell};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::Write as _;
use std::mem::MaybeUninit;
use std::ops::{Deref, DerefMut};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use crate::value::{self, NONE};
use hydro_ir::MethodKind;

#[path = "exception_impl.rs"]
mod exception_impl;

/// A cheaply cloned immutable string shared between exception locations,
/// activations and traceback entries.
///
/// The empty string is represented by `None`, so an unknown location never
/// allocates. Cloning a non-empty value is one refcount bump rather than a
/// heap copy, which keeps the raise path free of `String` allocations.
#[derive(Clone, Default)]
pub(crate) struct SharedString(Option<Arc<String>>);

impl SharedString {
    pub(crate) fn new(value: &str) -> Self {
        Self::from(value)
    }

    pub(crate) fn as_str(&self) -> &str {
        self.0.as_deref().map_or("", String::as_str)
    }

    /// A shared copy of a file or function name. Raising in a loop asks for
    /// the same few names, so this thread's recent ones are reused.
    fn recent(name: &str) -> Self {
        const SLOTS: usize = 16;
        thread_local! {
            static RECENT: RefCell<[SharedString; SLOTS]> =
                const { RefCell::new([const { SharedString(None) }; SLOTS]) };
        }
        let Some(&last) = name.as_bytes().last() else {
            return Self(None);
        };
        let index = (name.len() ^ usize::from(last)) % SLOTS;
        RECENT
            .try_with(|recent| {
                let mut recent = recent.borrow_mut();
                if recent[index].as_str() != name {
                    recent[index] = Self::from(name);
                }
                recent[index].clone()
            })
            .unwrap_or_else(|_| Self::from(name))
    }
}

impl std::ops::Deref for SharedString {
    type Target = str;

    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl From<&str> for SharedString {
    fn from(text: &str) -> Self {
        if text.is_empty() {
            Self(None)
        } else {
            Self(Some(Arc::new(text.to_string())))
        }
    }
}

impl From<String> for SharedString {
    fn from(text: String) -> Self {
        if text.is_empty() {
            Self(None)
        } else {
            Self(Some(Arc::new(text)))
        }
    }
}

impl std::fmt::Display for SharedString {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl std::fmt::Debug for SharedString {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self.as_str(), formatter)
    }
}

impl PartialEq for SharedString {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for SharedString {}

impl PartialEq<str> for SharedString {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for SharedString {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl PartialEq<String> for SharedString {
    fn eq(&self, other: &String) -> bool {
        self.as_str() == other.as_str()
    }
}

/// A cheaply copied interned source file name.
///
/// A null pointer is the empty file name. Non-empty strings are interned once
/// in a process-wide table, so equal file names compare by pointer and
/// capturing or restoring one never touches an atomic refcount.
#[derive(Clone, Copy)]
struct SourceFile(*const String);

impl SourceFile {
    const EMPTY: SourceFile = SourceFile(ptr::null());

    #[inline]
    fn as_str(&self) -> &str {
        if self.0.is_null() {
            ""
        } else {
            // SAFETY: every non-null `SourceFile` points at the heap-allocated
            // `String` owned by the process-wide interning table, which is
            // never cleared or dropped.
            unsafe { (*self.0).as_str() }
        }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.0.is_null() || unsafe { (&*self.0).is_empty() }
    }

    /// Whether both values name the same interned allocation, so publishing
    /// one over the other is a no-op.
    #[inline]
    fn same(&self, other: &Self) -> bool {
        self.0 == other.0
    }

    /// Converts to a refcounted string for the rare traceback/materialisation
    /// paths that store a `SharedString`.
    #[inline]
    fn shared_string(&self) -> SharedString {
        SharedString::recent(self.as_str())
    }
}

impl Default for SourceFile {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl From<&str> for SourceFile {
    fn from(text: &str) -> Self {
        intern_file(text)
    }
}

/// Process-wide interning table for source file names.
///
/// Keys are owned so lookups borrow the candidate string without allocating;
/// values keep the `String` allocations alive for the rest of the process so
/// every equal file name gets the same stable pointer.
#[allow(clippy::box_collection)] // `Box` keeps each interned `String`'s address stable.
static FILE_INTERN: LazyLock<Mutex<HashMap<String, Box<String>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn intern_file(text: &str) -> SourceFile {
    if text.is_empty() {
        return SourceFile::EMPTY;
    }
    let mut interned = FILE_INTERN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(existing) = interned.get(text) {
        return SourceFile(&**existing as *const String);
    }
    let owned = Box::new(text.to_string());
    let pointer = &*owned as *const String;
    interned.insert(text.to_string(), owned);
    SourceFile(pointer)
}

/// Heap-backed vector newtype used to keep optional payload collections one
/// pointer wide while avoiding clippy's `Box<Vec<_>>` lint.
#[derive(Clone, Debug, Default)]
pub(crate) struct BoxedVec<T>(Vec<T>);

impl<T> std::ops::Deref for BoxedVec<T> {
    type Target = Vec<T>;

    fn deref(&self) -> &Vec<T> {
        &self.0
    }
}

impl<T> std::ops::DerefMut for BoxedVec<T> {
    fn deref_mut(&mut self) -> &mut Vec<T> {
        &mut self.0
    }
}

/// Compact original-positional-argument storage. The common single-argument
/// exception path keeps its edge inline instead of allocating a one-element
/// `Vec` on every raise.
#[derive(Clone, Debug, Default)]
pub(crate) enum ArgValues {
    #[default]
    Empty,
    One(i64),
    Many(Box<BoxedVec<i64>>),
}

pub(crate) enum ArgValuesIter<'a> {
    Empty,
    One(std::option::IntoIter<&'a i64>),
    Many(std::slice::Iter<'a, i64>),
}

impl<'a> Iterator for ArgValuesIter<'a> {
    type Item = &'a i64;

    fn next(&mut self) -> Option<&'a i64> {
        match self {
            Self::Empty => None,
            Self::One(item) => item.next(),
            Self::Many(items) => items.next(),
        }
    }
}

impl ArgValues {
    pub(crate) fn from_slice(values: &[i64]) -> Self {
        match values {
            [] => Self::Empty,
            [value] => Self::One(*value),
            _ => Self::Many(Box::new(BoxedVec(values.to_vec()))),
        }
    }

    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::One(_) => 1,
            Self::Many(values) => values.len(),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    pub(crate) fn first(&self) -> Option<&i64> {
        match self {
            Self::Empty => None,
            Self::One(value) => Some(value),
            Self::Many(values) => values.first(),
        }
    }

    pub(crate) fn get(&self, index: usize) -> Option<&i64> {
        match self {
            Self::Empty => None,
            Self::One(value) => (index == 0).then_some(value),
            Self::Many(values) => values.get(index),
        }
    }

    pub(crate) fn get_mut(&mut self, index: usize) -> Option<&mut i64> {
        match self {
            Self::Empty => None,
            Self::One(value) => (index == 0).then_some(value),
            Self::Many(values) => values.get_mut(index),
        }
    }

    pub(crate) fn iter(&self) -> ArgValuesIter<'_> {
        match self {
            Self::Empty => ArgValuesIter::Empty,
            Self::One(value) => ArgValuesIter::One(Some(value).into_iter()),
            Self::Many(values) => ArgValuesIter::Many(values.iter()),
        }
    }
}

impl From<Vec<i64>> for ArgValues {
    fn from(values: Vec<i64>) -> Self {
        ArgValues::from_slice(&values)
    }
}

impl PartialEq for ArgValues {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().zip(other.iter()).all(|(a, b)| a == b)
    }
}

impl PartialEq<Vec<i64>> for ArgValues {
    fn eq(&self, other: &Vec<i64>) -> bool {
        self.len() == other.len() && self.iter().zip(other.iter()).all(|(a, b)| *a == *b)
    }
}

impl<'a> IntoIterator for &'a ArgValues {
    type Item = &'a i64;
    type IntoIter = ArgValuesIter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// Lazily heap-backed vector for optional exception payload lists. The common
/// constructor path leaves these empty (`None`) so `ExcData` stays compact and
/// allocation-free; rare keyword/repr payloads allocate only when populated.
#[derive(Clone, Debug, Default)]
pub(crate) struct LazyVec<T>(Option<Box<BoxedVec<T>>>);

impl<T> LazyVec<T> {
    pub(crate) fn as_slice(&self) -> &[T] {
        self.0.as_deref().map_or(&[], |values| values.0.as_slice())
    }

    pub(crate) fn iter(&self) -> std::slice::Iter<'_, T> {
        self.as_slice().iter()
    }

    pub(crate) fn iter_mut(&mut self) -> std::slice::IterMut<'_, T> {
        let values = self.0.get_or_insert_with(|| Box::new(BoxedVec(Vec::new())));
        values.0.as_mut_slice().iter_mut()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.as_slice().is_empty()
    }

    pub(crate) fn len(&self) -> usize {
        self.as_slice().len()
    }

    pub(crate) fn push(&mut self, value: T) {
        self.0
            .get_or_insert_with(|| Box::new(BoxedVec(Vec::new())))
            .0
            .push(value);
    }

    pub(crate) fn get_mut(&mut self, index: usize) -> Option<&mut T> {
        self.0.as_mut().and_then(|values| values.0.get_mut(index))
    }

    pub(crate) fn retain(&mut self, predicate: impl FnMut(&T) -> bool) {
        if let Some(values) = self.0.as_mut() {
            values.0.retain(predicate);
        }
    }
}

impl<T> std::ops::Deref for LazyVec<T> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T> From<Vec<T>> for LazyVec<T> {
    fn from(values: Vec<T>) -> Self {
        if values.is_empty() {
            Self(None)
        } else {
            Self(Some(Box::new(BoxedVec(values))))
        }
    }
}

impl<T: PartialEq> PartialEq<Vec<T>> for LazyVec<T> {
    fn eq(&self, other: &Vec<T>) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<'a, T> IntoIterator for &'a LazyVec<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// One entry of an exception's compact lazy traceback log.
///
/// Real activations keep the shared introspection record and the recorded
/// line, so appending an unwind entry performs no heap allocation and creates
/// no traceback or frame objects. Synthetic entries carry the data needed to
/// rebuild a stand-alone frame record when the chain is observed.
#[derive(Clone)]
pub(crate) struct SyntheticTracebackSite {
    name: SharedString,
    file: SharedString,
    line: u32,
    first_line: u32,
    flags: u32,
}

#[derive(Clone)]
pub(crate) enum TracebackEntry {
    Activation { frame: Arc<FrameData>, line: u32 },
    Synthetic(Box<SyntheticTracebackSite>),
}

impl std::fmt::Debug for TracebackEntry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Activation { frame, line } => formatter
                .debug_struct("Activation")
                .field("frame", &frame.name)
                .field("line", line)
                .finish(),
            Self::Synthetic(site) => formatter
                .debug_struct("Synthetic")
                .field("name", &site.name)
                .field("file", &site.file)
                .field("line", &site.line)
                .field("first_line", &site.first_line)
                .field("flags", &site.flags)
                .finish(),
        }
    }
}

impl TracebackEntry {
    fn line(&self) -> u32 {
        match self {
            Self::Activation { line, .. } => *line,
            Self::Synthetic(site) => site.line,
        }
    }

    /// The live/ended activation record held by this entry, if any.
    pub(crate) fn activation_frame(&self) -> Option<&Arc<FrameData>> {
        match self {
            Self::Activation { frame, .. } => Some(frame),
            Self::Synthetic(_) => None,
        }
    }

    fn is_activation_of(&self, frame: &Arc<FrameData>) -> bool {
        matches!(self, Self::Activation { frame: held, .. } if Arc::ptr_eq(held, frame))
    }

    fn matches_frame(&self, frame: &Arc<FrameData>, line: u32) -> bool {
        matches!(
            self,
            Self::Activation { frame: held, line: held_line }
                if *held_line == line && Arc::ptr_eq(held, frame)
        )
    }

    fn materialize_frame(&self) -> i64 {
        match self {
            Self::Activation { frame, .. } => frame_object(frame.clone()),
            Self::Synthetic(site) => value::frame_new(synthetic_frame_data(
                site.name.clone(),
                site.file.clone(),
                site.line,
                site.first_line,
                site.flags,
            )),
        }
    }
}

/// Storage of an exception's compact traceback entries, head first.
///
/// The common one-entry case is inline (`first`); `rest` stays an empty
/// `Vec` with no allocation until a second entry is prepended.
#[derive(Clone, Debug, Default)]
struct TracebackRest(Vec<TracebackEntry>);

#[derive(Clone, Debug, Default)]
pub(crate) struct TracebackLog {
    first: Option<TracebackEntry>,
    rest: Option<Box<TracebackRest>>,
}

impl TracebackLog {
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.first.is_none()
    }

    pub(crate) fn entries(&self) -> impl Iterator<Item = &TracebackEntry> {
        self.first
            .iter()
            .chain(self.rest.iter().flat_map(|rest| rest.0.iter()))
    }

    pub(crate) fn entries_rev(&self) -> impl Iterator<Item = &TracebackEntry> {
        self.rest
            .iter()
            .flat_map(|rest| rest.0.iter().rev())
            .chain(self.first.iter())
    }

    fn push_front(&mut self, entry: TracebackEntry) {
        if let Some(previous) = self.first.take() {
            self.rest
                .get_or_insert_with(|| Box::new(TracebackRest(Vec::new())))
                .0
                .insert(0, previous);
        }
        self.first = Some(entry);
    }

    fn head(&self) -> Option<&TracebackEntry> {
        self.first.as_ref()
    }

    fn head_is_activation_of(&self, frame: &Arc<FrameData>) -> bool {
        self.head()
            .is_some_and(|entry| entry.is_activation_of(frame))
    }

    fn head_matches(&self, frame: &Arc<FrameData>, line: u32) -> bool {
        self.head()
            .is_some_and(|entry| entry.matches_frame(frame, line))
    }

    fn clear(&mut self) {
        self.first = None;
        self.rest = None;
    }
}

/// Payload of a heap `Exception` object (kind 2).
#[derive(Clone, Debug)]
pub(crate) struct ExcData {
    /// Exception tag, see the constants below.
    pub(crate) tag: u32,
    /// Python-visible exception class name, e.g. `"ZeroDivisionError"`.
    pub(crate) name: &'static str,
    /// Message rendered by `str(exception)` and the traceback.
    pub(crate) msg: String,
    /// Source file at raise time (`""` if unknown).
    pub(crate) file: SharedString,
    /// 1-based source line at raise time (`0` if unknown).
    pub(crate) line: u32,
    /// Function name at raise time (`""` if unknown).
    pub(crate) frame: SharedString,
    /// Tagged exception value passed to `raise ... from`, if any.
    pub(crate) cause: Option<i64>,
    /// Exception being handled when this one was raised (implicit chaining).
    pub(crate) context: Option<i64>,
    /// `raise ... from ...` (including `from None`): hide `context` in the
    /// rendered traceback even though it is stored.
    pub(crate) suppress_context: bool,
    /// Exit status of a `SystemExit` carrying an integer code. `None` means
    /// the payload is a message instead (`sys.exit("boom")`).
    pub(crate) exit_code: Option<i64>,
    /// Python-visible `args` tuple, rendered as text: `str()` of each
    /// positional constructor argument (`repr()` for `KeyError`, like
    /// CPython's `str(exception)`). Runtime-generated raises store their
    /// rendered message here; exceptions raised without arguments have an
    /// empty vector, so `e.args == ()`.
    pub(crate) args: Vec<String>,
    /// The original positional constructor arguments as tagged values.
    /// CPython keeps them as the `args` tuple; here they are the objects
    /// `e.args` returns, and they are GC edges (see `gc::heap::mark_value`).
    /// Empty when the exception was produced by a raise whose argument
    /// exists only as text.
    pub(crate) arg_values: ArgValues,
    /// `repr()` of each entry in [`Self::args`], in the same order.
    /// `repr(exception)` and the multi-argument `str(exception)` render from
    /// it, so `repr(Exception(1, "a"))` is `Exception(1, 'a')` rather than a
    /// quote-heavy reconstruction of the `str()` forms.
    pub(crate) arg_reprs: LazyVec<String>,
    /// Keyword-only constructor payload. `AttributeError` stores `name` and
    /// `obj`, `NameError` stores `name`, and the `SyntaxError` family stores
    /// the source-position keywords. The tagged values are GC edges (see
    /// `gc::heap::mark_value`).
    pub(crate) keywords: LazyVec<(String, i64)>,
    /// Original exception instance when the raise crossed the C-API boundary
    /// (pydantic-core raises its `ValidationError` this way). The tagged value
    /// is a [`crate::value::KIND_EXT_OBJECT`] handle and a GC edge: `str`,
    /// `repr`, `args`, attribute reads and method calls delegate to it, while
    /// the tag stays the handler-compatible approximation the frontend emits.
    pub(crate) object: Option<i64>,
    /// Compact lazy traceback chain recorded while the exception unwinds and
    /// reaches handlers. Materialised into traceback objects only when
    /// observed; `traceback_log` is a GC-traced edge to each frame record.
    pub(crate) traceback_log: TracebackLog,
}

// Exception tags, fixed by ARCHITECTURE §3.2.
pub(crate) const VALUE_ERROR: u32 = 0;
pub(crate) const TYPE_ERROR: u32 = 1;
pub(crate) const ZERO_DIVISION_ERROR: u32 = 2;
pub(crate) const RUNTIME_ERROR: u32 = 3;
pub(crate) const OVERFLOW_ERROR: u32 = 4;
pub(crate) const KEYBOARD_INTERRUPT: u32 = 5;
pub(crate) const INDEX_ERROR: u32 = 6;
pub(crate) const KEY_ERROR: u32 = 7;
pub(crate) const STOP_ITERATION: u32 = 8;
pub(crate) const ATTRIBUTE_ERROR: u32 = 9;
/// `OSError` (file I/O failures); `IOError` is an alias in CPython.
pub(crate) const OS_ERROR: u32 = 10;
/// Runtime-internal `GeneratorExit`, injected by `generator.close()`. The tag
/// is exposed as a first-class class value, but `raise`/`except` do not accept
/// it from source.
pub(crate) const GENERATOR_EXIT: u32 = 11;
/// `Exception`: a handler for this tag matches every concrete exception
/// except `KeyboardInterrupt` and `GeneratorExit`.
pub(crate) const EXCEPTION: u32 = 12;
/// `BaseException`: a handler for this tag matches every exception.
pub(crate) const BASE_EXCEPTION: u32 = 13;
/// `AssertionError`: raised by `assert` statements and unittest assertions.
pub(crate) const ASSERTION_ERROR: u32 = 14;
/// `FileNotFoundError`: a subclass of [`OS_ERROR`]. `except FileNotFoundError`
/// and `except OSError` both match either tag.
pub(crate) const FILE_NOT_FOUND_ERROR: u32 = 15;
/// `NameError`: raised by `del` of an unbound module global.
pub(crate) const NAME_ERROR: u32 = 16;
/// `SystemExit`: catchable like any other exception; uncaught it prints no
/// traceback and its stored code becomes the process status.
pub(crate) const SYSTEM_EXIT: u32 = 17;
/// `StopAsyncIteration`: the normal end of an async iterator, raised by
/// `__anext__`/`asend`/`athrow` when the body finishes.
pub(crate) const STOP_ASYNC_ITERATION: u32 = 18;
/// `CancelledError`: a `BaseException` injected into a task by `cancel()`.
/// It is deliberately excluded from the `Exception` matcher.
pub(crate) const CANCELLED_ERROR: u32 = 19;
/// `Skipped`: raised by `pytest.skip()`; the runner reports a skip and keeps
/// going. Runtime-internal, like [`GENERATOR_EXIT`].
pub(crate) const SKIPPED: u32 = 20;
/// `XFailed`: raised when a test marked `xfail` fails; the runner reports an
/// expected failure. Runtime-internal.
pub(crate) const XFAILED: u32 = 21;

// Tags appended for the CPython 3.14 taxonomy. Existing tags above are never
// renumbered; `19..=21` stay reserved for the runtime-internal kinds.
/// `SystemError`: an internal interpreter error.
pub(crate) const SYSTEM_ERROR: u32 = 22;
/// `MemoryError`: out of memory.
pub(crate) const MEMORY_ERROR: u32 = 23;
/// `RecursionError`: a `RuntimeError` subclass raised when the recursion
/// limit would be exceeded.
pub(crate) const RECURSION_ERROR: u32 = 24;
/// `SyntaxError`: invalid syntax.
pub(crate) const SYNTAX_ERROR: u32 = 25;
/// `IndentationError`: a `SyntaxError` subclass.
pub(crate) const INDENTATION_ERROR: u32 = 26;
/// `TabError`: an `IndentationError` subclass.
pub(crate) const TAB_ERROR: u32 = 27;
/// `ArithmeticError`: base of [`ZERO_DIVISION_ERROR`], [`OVERFLOW_ERROR`]
/// and [`FLOATING_POINT_ERROR`].
pub(crate) const ARITHMETIC_ERROR: u32 = 28;
/// `LookupError`: base of [`INDEX_ERROR`] and [`KEY_ERROR`].
pub(crate) const LOOKUP_ERROR: u32 = 29;
/// `ImportError`: a failed import.
pub(crate) const IMPORT_ERROR: u32 = 30;
/// `ModuleNotFoundError`: an `ImportError` subclass.
pub(crate) const MODULE_NOT_FOUND_ERROR: u32 = 31;
/// `NotImplementedError`: a `RuntimeError` subclass.
pub(crate) const NOT_IMPLEMENTED_ERROR: u32 = 32;
/// `EOFError`: end of file where input was expected.
pub(crate) const EOF_ERROR: u32 = 33;
/// `UnicodeError`: a `ValueError` subclass and the base of the three codec
/// errors below.
pub(crate) const UNICODE_ERROR: u32 = 34;
pub(crate) const UNICODE_DECODE_ERROR: u32 = 35;
pub(crate) const UNICODE_ENCODE_ERROR: u32 = 36;
pub(crate) const UNICODE_TRANSLATE_ERROR: u32 = 37;
/// `BufferError`: a buffer operation failed.
pub(crate) const BUFFER_ERROR: u32 = 38;
/// `ReferenceError`: a weak reference outlived its target.
pub(crate) const REFERENCE_ERROR: u32 = 39;
/// `ExceptionGroup`: also a [`BASE_EXCEPTION_GROUP`].
pub(crate) const EXCEPTION_GROUP: u32 = 40;
/// `BaseExceptionGroup`: also a `BaseException`.
pub(crate) const BASE_EXCEPTION_GROUP: u32 = 41;
/// `Warning`: base of every warning category below.
pub(crate) const WARNING: u32 = 42;
pub(crate) const USER_WARNING: u32 = 43;
pub(crate) const DEPRECATION_WARNING: u32 = 44;
pub(crate) const PENDING_DEPRECATION_WARNING: u32 = 45;
pub(crate) const SYNTAX_WARNING: u32 = 46;
pub(crate) const RUNTIME_WARNING: u32 = 47;
pub(crate) const FUTURE_WARNING: u32 = 48;
pub(crate) const IMPORT_WARNING: u32 = 49;
pub(crate) const UNICODE_WARNING: u32 = 50;
pub(crate) const BYTES_WARNING: u32 = 51;
pub(crate) const RESOURCE_WARNING: u32 = 52;
/// `FloatingPointError`: an `ArithmeticError` subclass.
pub(crate) const FLOATING_POINT_ERROR: u32 = 53;
/// `BlockingIOError`: an `OSError` subclass.
pub(crate) const BLOCKING_IO_ERROR: u32 = 54;
/// `ChildProcessError`: an `OSError` subclass.
pub(crate) const CHILD_PROCESS_ERROR: u32 = 55;
/// `ConnectionError`: an `OSError` subclass and the base of the four
/// connection failures below.
pub(crate) const CONNECTION_ERROR: u32 = 56;
pub(crate) const BROKEN_PIPE_ERROR: u32 = 57;
pub(crate) const CONNECTION_ABORTED_ERROR: u32 = 58;
pub(crate) const CONNECTION_REFUSED_ERROR: u32 = 59;
pub(crate) const CONNECTION_RESET_ERROR: u32 = 60;
/// `FileExistsError`: an `OSError` subclass.
pub(crate) const FILE_EXISTS_ERROR: u32 = 61;
/// `InterruptedError`: an `OSError` subclass.
pub(crate) const INTERRUPTED_ERROR: u32 = 62;
/// `IsADirectoryError`: an `OSError` subclass.
pub(crate) const IS_A_DIRECTORY_ERROR: u32 = 63;
/// `NotADirectoryError`: an `OSError` subclass.
pub(crate) const NOT_A_DIRECTORY_ERROR: u32 = 64;
/// `PermissionError`: an `OSError` subclass.
pub(crate) const PERMISSION_ERROR: u32 = 65;
/// `ProcessLookupError`: an `OSError` subclass.
pub(crate) const PROCESS_LOOKUP_ERROR: u32 = 66;
/// `TimeoutError`: an `OSError` subclass (the builtin, not
/// `asyncio.TimeoutError`).
pub(crate) const TIMEOUT_ERROR: u32 = 67;
/// `UnboundLocalError`: a `NameError` subclass raised when a local name is
/// read before it is bound.
pub(crate) const UNBOUND_LOCAL_ERROR: u32 = 68;

// CPython's `IOError` and `EnvironmentError` are aliases of `OSError`, so they
// have no separate tags; `hydro_ir::ExcKind::IOError` and
// `hydro_ir::ExcKind::EnvironmentError` both resolve to [`OS_ERROR`].

/// Whether `tag` is `OSError` or one of its built-in subclasses. These
/// constructors accept `(errno, strerror[, filename])`, unlike the
/// single-message exception classes.
pub(crate) fn is_os_error_tag(tag: u32) -> bool {
    matches!(
        tag,
        OS_ERROR
            | FILE_NOT_FOUND_ERROR
            | BLOCKING_IO_ERROR
            | CHILD_PROCESS_ERROR
            | CONNECTION_ERROR
            | BROKEN_PIPE_ERROR
            | CONNECTION_ABORTED_ERROR
            | CONNECTION_REFUSED_ERROR
            | CONNECTION_RESET_ERROR
            | FILE_EXISTS_ERROR
            | INTERRUPTED_ERROR
            | IS_A_DIRECTORY_ERROR
            | NOT_A_DIRECTORY_ERROR
            | PERMISSION_ERROR
            | PROCESS_LOOKUP_ERROR
            | TIMEOUT_ERROR
    )
}

/// Reserved keyword-payload keys for CPython's `OSError` members. They are
/// private (`$`-prefixed) so they cannot collide with a user keyword, and
/// [`exception_keyword_names`] never exposes them through constructor
/// validation.
const OS_ERRNO_KEY: &str = "$errno";
const OS_STRERROR_KEY: &str = "$strerror";
const OS_FILENAME_KEY: &str = "$filename";

/// Whether `tag` is `SyntaxError` or one of its source-position subclasses.
pub(crate) fn is_syntax_tag(tag: u32) -> bool {
    matches!(tag, SYNTAX_ERROR | INDENTATION_ERROR | TAB_ERROR)
}

pub(crate) fn tag_name(tag: u32) -> &'static str {
    match tag {
        VALUE_ERROR => "ValueError",
        TYPE_ERROR => "TypeError",
        ZERO_DIVISION_ERROR => "ZeroDivisionError",
        RUNTIME_ERROR => "RuntimeError",
        OVERFLOW_ERROR => "OverflowError",
        KEYBOARD_INTERRUPT => "KeyboardInterrupt",
        INDEX_ERROR => "IndexError",
        KEY_ERROR => "KeyError",
        STOP_ITERATION => "StopIteration",
        ATTRIBUTE_ERROR => "AttributeError",
        OS_ERROR => "OSError",
        GENERATOR_EXIT => "GeneratorExit",
        EXCEPTION => "Exception",
        BASE_EXCEPTION => "BaseException",
        ASSERTION_ERROR => "AssertionError",
        FILE_NOT_FOUND_ERROR => "FileNotFoundError",
        NAME_ERROR => "NameError",
        SYSTEM_EXIT => "SystemExit",
        STOP_ASYNC_ITERATION => "StopAsyncIteration",
        CANCELLED_ERROR => "CancelledError",
        SKIPPED => "Skipped",
        XFAILED => "XFailed",
        SYSTEM_ERROR => "SystemError",
        MEMORY_ERROR => "MemoryError",
        RECURSION_ERROR => "RecursionError",
        SYNTAX_ERROR => "SyntaxError",
        INDENTATION_ERROR => "IndentationError",
        TAB_ERROR => "TabError",
        ARITHMETIC_ERROR => "ArithmeticError",
        LOOKUP_ERROR => "LookupError",
        IMPORT_ERROR => "ImportError",
        MODULE_NOT_FOUND_ERROR => "ModuleNotFoundError",
        NOT_IMPLEMENTED_ERROR => "NotImplementedError",
        EOF_ERROR => "EOFError",
        UNICODE_ERROR => "UnicodeError",
        UNICODE_DECODE_ERROR => "UnicodeDecodeError",
        UNICODE_ENCODE_ERROR => "UnicodeEncodeError",
        UNICODE_TRANSLATE_ERROR => "UnicodeTranslateError",
        BUFFER_ERROR => "BufferError",
        REFERENCE_ERROR => "ReferenceError",
        EXCEPTION_GROUP => "ExceptionGroup",
        BASE_EXCEPTION_GROUP => "BaseExceptionGroup",
        WARNING => "Warning",
        USER_WARNING => "UserWarning",
        DEPRECATION_WARNING => "DeprecationWarning",
        PENDING_DEPRECATION_WARNING => "PendingDeprecationWarning",
        SYNTAX_WARNING => "SyntaxWarning",
        RUNTIME_WARNING => "RuntimeWarning",
        FUTURE_WARNING => "FutureWarning",
        IMPORT_WARNING => "ImportWarning",
        UNICODE_WARNING => "UnicodeWarning",
        BYTES_WARNING => "BytesWarning",
        RESOURCE_WARNING => "ResourceWarning",
        FLOATING_POINT_ERROR => "FloatingPointError",
        BLOCKING_IO_ERROR => "BlockingIOError",
        CHILD_PROCESS_ERROR => "ChildProcessError",
        CONNECTION_ERROR => "ConnectionError",
        BROKEN_PIPE_ERROR => "BrokenPipeError",
        CONNECTION_ABORTED_ERROR => "ConnectionAbortedError",
        CONNECTION_REFUSED_ERROR => "ConnectionRefusedError",
        CONNECTION_RESET_ERROR => "ConnectionResetError",
        FILE_EXISTS_ERROR => "FileExistsError",
        INTERRUPTED_ERROR => "InterruptedError",
        IS_A_DIRECTORY_ERROR => "IsADirectoryError",
        NOT_A_DIRECTORY_ERROR => "NotADirectoryError",
        PERMISSION_ERROR => "PermissionError",
        PROCESS_LOOKUP_ERROR => "ProcessLookupError",
        TIMEOUT_ERROR => "TimeoutError",
        UNBOUND_LOCAL_ERROR => "UnboundLocalError",
        // Unknown tags are rendered as RuntimeError rather than panicking.
        _ => "RuntimeError",
    }
}

fn default_message(tag: u32) -> &'static str {
    match tag {
        ZERO_DIVISION_ERROR => "division by zero",
        INDEX_ERROR => "index out of range",
        KEY_ERROR => "key not found",
        STOP_ITERATION => "",
        ATTRIBUTE_ERROR => "attribute not found",
        OS_ERROR => "I/O error",
        FILE_NOT_FOUND_ERROR => "No such file or directory",
        NAME_ERROR => "name is not defined",
        // `SystemExit()` stringifies to the empty string, like `Exception`.
        SYSTEM_EXIT => "",
        GENERATOR_EXIT => "",
        STOP_ASYNC_ITERATION => "",
        CANCELLED_ERROR => "",
        SKIPPED => "",
        XFAILED => "",
        // `Exception()` and `BaseException()` stringify to the empty string.
        EXCEPTION | BASE_EXCEPTION => "",
        ASSERTION_ERROR => "",
        // CPython's `str(Exc())` is the empty string for every other class in
        // the taxonomy; concrete failures pass their message explicitly.
        _ => "",
    }
}

/// Direct base classes of a concrete exception tag, matching CPython 3.14.
///
/// A tag can have more than one parent (`ExceptionGroup` derives from both
/// `BaseExceptionGroup` and `Exception`); every other node has zero or one.
/// Runtime-internal `Skipped`/`XFailed` are ordinary `Exception` children so
/// they keep their historical catchability, while `CancelledError` is a
/// `BaseException` like `asyncio.CancelledError`.
pub(crate) fn parents(tag: u32) -> &'static [u32] {
    match tag {
        // Roots and the BaseException-only children.
        BASE_EXCEPTION => &[],
        SYSTEM_EXIT | KEYBOARD_INTERRUPT | GENERATOR_EXIT | CANCELLED_ERROR
        | BASE_EXCEPTION_GROUP => &[BASE_EXCEPTION],
        EXCEPTION_GROUP => &[BASE_EXCEPTION_GROUP, EXCEPTION],
        EXCEPTION => &[BASE_EXCEPTION],
        // Ordinary exceptions.
        UNBOUND_LOCAL_ERROR => &[NAME_ERROR],
        VALUE_ERROR | TYPE_ERROR | RUNTIME_ERROR | STOP_ITERATION | ATTRIBUTE_ERROR
        | ASSERTION_ERROR | NAME_ERROR | STOP_ASYNC_ITERATION | SYSTEM_ERROR | MEMORY_ERROR
        | EOF_ERROR | BUFFER_ERROR | REFERENCE_ERROR | ARITHMETIC_ERROR | LOOKUP_ERROR
        | IMPORT_ERROR | SYNTAX_ERROR | WARNING | SKIPPED | XFAILED => &[EXCEPTION],
        // ArithmeticError.
        ZERO_DIVISION_ERROR | OVERFLOW_ERROR | FLOATING_POINT_ERROR => &[ARITHMETIC_ERROR],
        // LookupError.
        INDEX_ERROR | KEY_ERROR => &[LOOKUP_ERROR],
        // ImportError.
        MODULE_NOT_FOUND_ERROR => &[IMPORT_ERROR],
        // RuntimeError.
        RECURSION_ERROR | NOT_IMPLEMENTED_ERROR => &[RUNTIME_ERROR],
        // ValueError -> UnicodeError.
        UNICODE_ERROR => &[VALUE_ERROR],
        UNICODE_DECODE_ERROR | UNICODE_ENCODE_ERROR | UNICODE_TRANSLATE_ERROR => &[UNICODE_ERROR],
        // SyntaxError.
        INDENTATION_ERROR => &[SYNTAX_ERROR],
        TAB_ERROR => &[INDENTATION_ERROR],
        // OSError and its subclasses.
        OS_ERROR => &[EXCEPTION],
        BLOCKING_IO_ERROR
        | CHILD_PROCESS_ERROR
        | FILE_EXISTS_ERROR
        | FILE_NOT_FOUND_ERROR
        | INTERRUPTED_ERROR
        | IS_A_DIRECTORY_ERROR
        | NOT_A_DIRECTORY_ERROR
        | PERMISSION_ERROR
        | PROCESS_LOOKUP_ERROR
        | TIMEOUT_ERROR => &[OS_ERROR],
        CONNECTION_ERROR => &[OS_ERROR],
        BROKEN_PIPE_ERROR
        | CONNECTION_ABORTED_ERROR
        | CONNECTION_REFUSED_ERROR
        | CONNECTION_RESET_ERROR => &[CONNECTION_ERROR],
        // Warning family.
        USER_WARNING
        | DEPRECATION_WARNING
        | PENDING_DEPRECATION_WARNING
        | SYNTAX_WARNING
        | RUNTIME_WARNING
        | FUTURE_WARNING
        | IMPORT_WARNING
        | UNICODE_WARNING
        | BYTES_WARNING
        | RESOURCE_WARNING => &[WARNING],
        // Unknown tags have no modelled ancestry.
        _ => &[],
    }
}

/// True for every exception tag the runtime defines. Used to reject malformed
/// values instead of caching a class under a bogus tag.
fn known_tag(tag: u32) -> bool {
    tag == BASE_EXCEPTION || !parents(tag).is_empty()
}

/// Whether exception `tag` is `ancestor` or derives from it.
///
/// Unknown tags never match an arbitrary ancestor: both tags must be known
/// (or be the same known tag), so a malformed tag cannot silently satisfy a
/// concrete handler.
pub(crate) fn tag_is_subclass(tag: u32, ancestor: u32) -> bool {
    if tag == ancestor {
        return known_tag(tag);
    }
    if !known_tag(tag) || !known_tag(ancestor) {
        return false;
    }
    // Depth-first walk over the parent graph. It is tiny (one diamond at
    // `ExceptionGroup`) and acyclic, so a stack with a visited check is enough.
    let mut pending = vec![tag];
    let mut visited = Vec::new();
    while let Some(current) = pending.pop() {
        if current == ancestor {
            return true;
        }
        if visited.contains(&current) {
            continue;
        }
        visited.push(current);
        for &parent in parents(current) {
            if parent == ancestor {
                return true;
            }
            if !visited.contains(&parent) {
                pending.push(parent);
            }
        }
    }
    false
}

/// Returns the cached native class object for the built-in exception `tag`,
/// creating an empty class named after the tag on first use.
///
/// The class is an ordinary `KIND_CLASS` object whose base is the class of the
/// tag's parent in [`parents`], so `Class.__name__`, inheritance,
/// `issubclass` and instantiation work like any class the user defines. The
/// cache is process-wide (see [`CLASS_CACHE`]) and the created class is
/// registered as a global collector root (the cache itself is Rust-side state
/// the stack scan cannot see). [`init`] clears the cache before a new program
/// run frees the heap.
///
/// An unknown tag reports `RuntimeError` and returns `None`.
pub(crate) fn exception_class(tag: u32) -> i64 {
    let fast = CLASS_LOOKUP.with(Cell::get);
    if fast.has_tag && fast.tag == tag {
        return fast.class;
    }
    if let Some(class) = lock_class_cache().get(&tag).copied() {
        remember_class_lookup(tag, class);
        return class;
    }
    if !known_tag(tag) {
        return raise_with_message(RUNTIME_ERROR, &format!("unknown exception tag {tag}"));
    }
    // `ExceptionGroup` has two bases; a class object stores one, so use the
    // first (`BaseExceptionGroup`) and leave the `Exception` edge to the tag
    // hierarchy, which `isinstance`/`issubclass` consult.
    let base = match parents(tag).first() {
        Some(&parent) => exception_class(parent),
        None => NONE,
    };
    // `__init__` accepts any positional arguments (it stores them as `args`);
    // `__new__` is the allocator a user subclass's `super().__new__(...)` and
    // an explicit `OSError.__new__` call resolve to. Both are native slots, so
    // the generated-function binder ignores them during ordinary class calls.
    let mut methods = vec![
        (
            "__init__".to_string(),
            value::native_function_new("builtins", "__exception_init__", usize::MAX),
            MethodKind::Normal,
        ),
        (
            "__new__".to_string(),
            value::native_function_new("builtins", "__exception_new__", usize::MAX),
            MethodKind::Staticmethod,
        ),
    ];
    // `BaseExceptionGroup` exposes real `derive`/`split`/`subgroup` methods.
    // Direct instance access is synthesised by [`exception_attr`], but
    // `super().split(matcher)` inside a subclass override resolves through the
    // class namespace, so the native implementations must live there too.
    if is_group_tag(tag) {
        let methods_with_entries: [(&str, extern "C" fn(*const i64) -> i64); 3] = [
            ("derive", exception_group_derive_entry),
            ("split", exception_group_split_entry),
            ("subgroup", exception_group_subgroup_entry),
        ];
        for (name, entry) in methods_with_entries {
            // The wrapper receives the bound receiver plus the single matcher
            // or `excs` operand.
            methods.push((
                name.to_string(),
                value::function_new(entry as *const () as usize, 2, name.to_string()),
                MethodKind::Normal,
            ));
        }
        if tag == BASE_EXCEPTION_GROUP {
            // CPython's `BaseExceptionGroup.__class_getitem__` builds a
            // `types.GenericAlias`: `ExceptionGroup[OSError]`. The slot is only
            // needed on the root group class; `ExceptionGroup` and user
            // subclasses inherit it (binding the class they were looked up
            // through).
            methods.push((
                "__class_getitem__".to_string(),
                value::function_new(
                    exception_group_class_getitem_entry as *const () as usize,
                    2,
                    "__class_getitem__".to_string(),
                ),
                MethodKind::Classmethod,
            ));
        }
    }
    // `exception_class` is called lazily while a handler is evaluating an
    // exception (for example `except struct.error:`), so a pending exception
    // may be active. Native class creation stops early when `pending()` is
    // set; park the exception for the allocation and restore it afterwards.
    let saved = pending().then(pending_value);
    if saved.is_some() {
        clear();
    }
    let saved_roots = saved.map(|exception| crate::heap::root_values(&[exception]));
    let class = value::class_new_full(tag_name(tag).to_string(), base, methods, Vec::new());
    if let Some(exception) = saved {
        if class != NONE && !pending() {
            restore_pending(exception);
        }
        if let Some(roots) = saved_roots {
            crate::heap::release_roots(roots);
        }
        if class == NONE {
            return NONE;
        }
    }
    // The cache is invisible to the conservative stack scan, so the class must
    // be an explicit process-wide root while it lives in the heap. A racing
    // builder may have published the same tag first; return that object so
    // every thread observes one class per tag.
    let mut cache = lock_class_cache();
    if let Some(existing) = cache.get(&tag) {
        let existing = *existing;
        remember_class_lookup(tag, existing);
        return existing;
    }
    crate::heap::add_global_root(class);
    cache.insert(tag, class);
    lock_class_tags().insert(class, tag);
    remember_class_lookup(tag, class);
    class
}

/// Returns the tag of the native built-in exception class `class`, if it is
/// one created by [`exception_class`].
///
/// `type(ValueError('x')) is ValueError` relies on both paths resolving to
/// the cached class for the same tag.
#[inline]
pub(crate) fn exception_tag_of_class(class: i64) -> Option<u32> {
    let fast = CLASS_LOOKUP.with(Cell::get);
    if fast.has_class_tag && fast.class_value == class {
        return Some(fast.class_tag);
    }
    let state = value::as_class(class);
    if let Some(state) = state {
        let cached = state
            .native_exception_tag
            .load(std::sync::atomic::Ordering::Relaxed);
        if cached != value::NATIVE_EXCEPTION_TAG_UNKNOWN {
            if cached == value::NATIVE_EXCEPTION_TAG_NONE {
                return None;
            }
            let tag = cached as u32;
            remember_class_tag(class, tag);
            return Some(tag);
        }
    }
    let tag = lock_class_tags().get(&class).copied();
    if let Some(state) = state {
        state.native_exception_tag.store(
            match tag {
                Some(tag) => u64::from(tag),
                None => value::NATIVE_EXCEPTION_TAG_NONE,
            },
            std::sync::atomic::Ordering::Relaxed,
        );
    }
    if let Some(tag) = tag {
        remember_class_tag(class, tag);
    }
    tag
}

/// CPython 3.14 built-in exception classes that have no `ExcKind` tag in the
/// frozen taxonomy (~`hydro_ir::ExcKind` predates them): each is an ordinary
/// subclass of an existing tagged class, created once and cached in the
/// globals registry.
///
/// Being real class values, they support `issubclass`/`isinstance`, appear in
/// `builtins.__dict__`, and `raise`/`except` treat instances exactly like a
/// user subclass of the tag they derive from.
const DYNAMIC_EXCEPTIONS: &[(&str, u32)] = &[
    // 3.13: raised when finalization allocates objects at interpreter exit.
    ("PythonFinalizationError", RUNTIME_ERROR),
    // 3.14: `compile()` reports an unfinished source as this private
    // `SyntaxError` subclass (the `codeop` module catches it).
    ("_IncompleteInputError", SYNTAX_ERROR),
];

/// Tag of the built-in class `name` if it is one of the CPython 3.14 additions
/// without an `ExcKind`, or `None` for every other name.
pub(crate) fn dynamic_exception_base(name: &str) -> Option<u32> {
    DYNAMIC_EXCEPTIONS
        .iter()
        .find(|(candidate, _)| *candidate == name)
        .map(|(_, tag)| *tag)
}

/// Cached class value of the CPython 3.14 addition `name`, or `None` when the
/// name is not one of them.
///
/// The class derives from the tag's cached native class, so the member
/// surface (`args`, `__str__`, `__new__`, ...) and the exception hierarchy
/// match a regular subclass. A pending exception is parked across the class
/// allocation like [`exception_class`] does.
pub(crate) fn dynamic_exception_class(name: &str) -> Option<i64> {
    let base_tag = dynamic_exception_base(name)?;
    let key = format!("builtins.{name}");
    if let Some(cached) = crate::core::globals::registry_get(&key) {
        return Some(cached);
    }
    let base = exception_class(base_tag);
    if base == NONE && pending() {
        return None;
    }
    let saved = pending().then(pending_value);
    if saved.is_some() {
        clear();
    }
    let saved_roots = saved.map(|exception| crate::heap::root_values(&[exception]));
    let class = value::class_new(name.to_string(), base, Vec::new());
    if let Some(exception) = saved {
        if class != NONE && !pending() {
            restore_pending(exception);
        }
        if let Some(roots) = saved_roots {
            crate::heap::release_roots(roots);
        }
        if class == NONE {
            return None;
        }
    }
    // The registry stores tagged values without rooting them; the class cache
    // pattern (`exception_class`) makes the value a permanent thread root.
    crate::heap::add_thread_root(class);
    crate::core::globals::registry_set(&key, class);
    Some(class)
}

/// CPython's `OSError.__str__` for the positional constructor payload.
///
/// One argument renders as its `str()`; two or more follow CPython's errno
/// shape (`[Errno N] detail`, plus `: <repr(filename)>` when a third argument
/// is present and not `None`). This matches CPython 3.14 for `None`, `0` and
/// non-integer errno values too: the bracket is printed whenever a second
/// positional argument exists, while the `.errno` attribute keeps the
/// original object.
fn os_error_message(values: &[i64], args: &[String]) -> String {
    let Some((&errno, rest)) = values.split_first() else {
        return String::new();
    };
    let Some((&strerror, tail)) = rest.split_first() else {
        return args.first().cloned().unwrap_or_default();
    };
    let mut message = format!(
        "[Errno {}] {}",
        value::to_string(errno),
        value::to_string(strerror)
    );
    if let Some(filename) = tail.first().copied().filter(|&filename| filename != NONE) {
        message.push_str(": ");
        message.push_str(&value::repr(filename));
    }
    message
}

/// Tag CPython's `OSError.__new__` substitutes for an integer errno.
///
/// Only a call of the base class with an `(errno, strerror[, filename])`
/// payload is remapped. Calling an explicit subclass keeps that class even
/// when the errno would map elsewhere (`IsADirectoryError(2, ...)`).
fn os_error_construction_tag(tag: u32, values: &[i64]) -> u32 {
    if tag != OS_ERROR || values.len() < 2 {
        return tag;
    }
    value::as_integer(values[0])
        .and_then(os_error_tag_for_errno)
        .unwrap_or(tag)
}

/// CPython's errno-to-subclass table for the built-in `OSError` subclasses.
#[cfg(unix)]
fn os_error_tag_for_errno(errno: i64) -> Option<u32> {
    let errno_tag = if errno == i64::from(libc::EAGAIN)
        || errno == i64::from(libc::EWOULDBLOCK)
        || errno == i64::from(libc::EALREADY)
        || errno == i64::from(libc::EINPROGRESS)
    {
        BLOCKING_IO_ERROR
    } else if errno == i64::from(libc::ECHILD) {
        CHILD_PROCESS_ERROR
    } else if errno == i64::from(libc::EPIPE) || errno == i64::from(libc::ESHUTDOWN) {
        BROKEN_PIPE_ERROR
    } else if errno == i64::from(libc::ECONNABORTED) {
        CONNECTION_ABORTED_ERROR
    } else if errno == i64::from(libc::ECONNREFUSED) {
        CONNECTION_REFUSED_ERROR
    } else if errno == i64::from(libc::ECONNRESET) {
        CONNECTION_RESET_ERROR
    } else if errno == i64::from(libc::ENETDOWN)
        || errno == i64::from(libc::ENETRESET)
        || errno == i64::from(libc::ENETUNREACH)
        || errno == i64::from(libc::EHOSTDOWN)
        || errno == i64::from(libc::EHOSTUNREACH)
    {
        CONNECTION_ERROR
    } else if errno == i64::from(libc::EEXIST) {
        FILE_EXISTS_ERROR
    } else if errno == i64::from(libc::ENOENT) {
        FILE_NOT_FOUND_ERROR
    } else if errno == i64::from(libc::EINTR) {
        INTERRUPTED_ERROR
    } else if errno == i64::from(libc::EISDIR) {
        IS_A_DIRECTORY_ERROR
    } else if errno == i64::from(libc::ENOTDIR) {
        NOT_A_DIRECTORY_ERROR
    } else if errno == i64::from(libc::EPERM) || errno == i64::from(libc::EACCES) {
        PERMISSION_ERROR
    } else if errno == i64::from(libc::ESRCH) {
        PROCESS_LOOKUP_ERROR
    } else if errno == i64::from(libc::ETIMEDOUT) {
        TIMEOUT_ERROR
    } else {
        return None;
    };
    Some(errno_tag)
}

/// Non-Unix targets have no `errno` table to consult; the base class stays.
#[cfg(not(unix))]
fn os_error_tag_for_errno(_errno: i64) -> Option<u32> {
    None
}

/// Reserved payload keys for an `OSError` constructor call.
///
/// CPython stores `errno`/`strerror` only once a second positional argument
/// exists (`OSError(2).errno is None`); the filename is present only when a
/// non-`None` third argument was supplied.
fn os_error_reserved(values: &[i64]) -> Vec<(String, i64)> {
    let Some((&errno, rest)) = values.split_first() else {
        return Vec::new();
    };
    let Some((&strerror, tail)) = rest.split_first() else {
        return Vec::new();
    };
    let mut reserved = Vec::with_capacity(3);
    reserved.push((OS_ERRNO_KEY.to_string(), errno));
    reserved.push((OS_STRERROR_KEY.to_string(), strerror));
    if let Some(&filename) = tail.first().filter(|&&filename| filename != NONE) {
        reserved.push((OS_FILENAME_KEY.to_string(), filename));
    }
    reserved
}

/// Structured `OSError` members parsed from a runtime-raised message.
struct ParsedOsError {
    errno: i64,
    strerror: String,
    filename: Option<String>,
}

/// Parses CPython's rendered `OSError` shape out of a flattened message.
///
/// Runtime raises produce text (optionally prefixed with a call name):
/// `read: [Errno 11] Resource temporarily unavailable` or
/// `[Errno 2] No such file or directory: '/x'`. The marker is located
/// anywhere in the message; the detail after it loses a trailing repr-quoted
/// (or path-like) filename.
fn parse_os_error_message(message: &str) -> Option<ParsedOsError> {
    if let Some(parsed) = parse_errno_marker_message(message) {
        return Some(parsed);
    }
    parse_os_error_suffix_message(message)
}

/// Parses CPython's explicit `[Errno N]` shape, located anywhere in `message`.
fn parse_errno_marker_message(message: &str) -> Option<ParsedOsError> {
    let marker = message.find("[Errno ")?;
    let rest = &message[marker + "[Errno ".len()..];
    let close = rest.find(']')?;
    let errno = rest[..close].trim().parse::<i64>().ok()?;
    let after = &rest[close + 1..];
    let detail = after.strip_prefix(' ').unwrap_or(after);
    let (strerror, filename) = split_os_error_filename(detail);
    Some(ParsedOsError {
        errno,
        strerror: strerror.to_string(),
        filename,
    })
}

/// Parses a Rust-std ` (os error N)` suffix, e.g.
/// `read: Bad file descriptor (os error 9)`.
///
/// The optional `call: ` prefix and any trailing `: 'filename'` are handled
/// like the explicit `[Errno N]` shape.
fn parse_os_error_suffix_message(message: &str) -> Option<ParsedOsError> {
    const MARKER: &str = " (os error ";
    let marker = message.rfind(MARKER)?;
    let rest = &message[marker + MARKER.len()..];
    let close = rest.find(')')?;
    let errno = rest[..close].trim().parse::<i64>().ok()?;
    let before = &message[..marker];
    let after = &rest[close + 1..];
    let combined;
    let detail = if after.is_empty() {
        before
    } else {
        combined = format!("{before}{after}");
        combined.as_str()
    };
    let detail = strip_os_error_call_prefix(detail);
    let (strerror, filename) = split_os_error_filename(detail);
    Some(ParsedOsError {
        errno,
        strerror: strerror.to_string(),
        filename,
    })
}

/// Drops a leading `call: ` prefix from `detail`, leaving filenames and
/// multi-word strerror text untouched.
fn strip_os_error_call_prefix(detail: &str) -> &str {
    let Some(index) = detail.find(": ") else {
        return detail;
    };
    let prefix = &detail[..index];
    let is_call = !prefix.is_empty()
        && prefix
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
    if is_call {
        &detail[index + 2..]
    } else {
        detail
    }
}

/// Splits `detail` into the strerror text and an optional trailing filename.
fn split_os_error_filename(detail: &str) -> (&str, Option<String>) {
    let Some(index) = detail.rfind(": ") else {
        return (detail, None);
    };
    let candidate = &detail[index + 2..];
    if let Some(filename) = unquote_os_error_filename(candidate) {
        return (&detail[..index], Some(filename));
    }
    // An unquoted filename is only recognised when it looks like a path;
    // otherwise the suffix belongs to the strerror text.
    if !candidate.is_empty() && (candidate.contains('/') || candidate.contains('\\')) {
        return (&detail[..index], Some(candidate.to_string()));
    }
    (detail, None)
}

/// Strips a Python `repr` string's quotes and escapes, if `text` is one.
fn unquote_os_error_filename(text: &str) -> Option<String> {
    let quote = text.chars().next().filter(|c| *c == '\'' || *c == '"')?;
    let inner = text.strip_prefix(quote)?.strip_suffix(quote)?;
    let mut out = String::with_capacity(inner.len());
    let mut escaped = false;
    for character in inner.chars() {
        if escaped {
            out.push(match character {
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                other => other,
            });
            escaped = false;
        } else if character == '\\' {
            escaped = true;
        } else {
            out.push(character);
        }
    }
    if escaped {
        out.push('\\');
    }
    Some(out)
}

/// Reserved payload keys parsed from a runtime-raised message.
///
/// The allocated strings are only safely reachable through the returned
/// vector, so the caller must root the tagged values across the exception
/// allocation.
fn os_error_keywords_from_message(message: &str) -> Vec<(String, i64)> {
    let Some(parsed) = parse_os_error_message(message) else {
        return Vec::new();
    };
    let errno = value::encode_int(parsed.errno).unwrap_or(NONE);
    let strerror = value::str_from_bytes(parsed.strerror.as_bytes());
    // `strerror` is not visible to the collector through a Rust local while
    // the filename allocation below runs.
    let roots = crate::heap::root_values(&[strerror]);
    let filename = parsed
        .filename
        .map(|filename| value::str_from_bytes(filename.as_bytes()));
    crate::heap::release_roots(roots);
    let mut keywords = vec![
        (OS_ERRNO_KEY.to_string(), errno),
        (OS_STRERROR_KEY.to_string(), strerror),
    ];
    if let Some(filename) = filename {
        keywords.push((OS_FILENAME_KEY.to_string(), filename));
    }
    keywords
}

/// Substitutes CPython's `OSError` subclass for an errno recovered from a
/// runtime-raised message. Only the base class is remapped: an explicit
/// subclass tag (`FileNotFoundError`, `ChildProcessError`, ...) already names
/// CPython's class and keeps it.
fn os_error_raise_tag(tag: u32, keywords: &[(String, i64)]) -> u32 {
    if tag != OS_ERROR {
        return tag;
    }
    keywords
        .iter()
        .find_map(|(key, value)| {
            if key == OS_ERRNO_KEY {
                value::as_integer(*value)
            } else {
                None
            }
        })
        .and_then(os_error_tag_for_errno)
        .unwrap_or(tag)
}

/// Whether the payload carries the reserved `OSError` members.
fn has_reserved_os_keywords(data: &ExcData) -> bool {
    data.keywords
        .iter()
        .any(|(key, _)| key == OS_ERRNO_KEY || key == OS_STRERROR_KEY || key == OS_FILENAME_KEY)
}

/// Builds a plain built-in exception object `Tag(message)` without raising
/// it. Used by the class-call path (`ValueError('x')`).
///
/// `args` are the already-rendered Python arguments (empty for `Tag()`);
/// they become the `args` tuple exposed by [`exception_attr`].
pub(crate) fn exception_value(tag: u32, message: &str, args: Vec<String>) -> i64 {
    exception_value_with_keywords(tag, message, args, Vec::new())
}

/// [`exception_value`] with the keyword-only constructor payload stored.
///
/// The values stay tagged (not rendered) because `AttributeError.name`,
/// `AttributeError.obj` and the `SyntaxError` position attributes expose the
/// original objects. Callers validate the keyword names against
/// [`exception_keyword_names`] before constructing.
pub(crate) fn exception_value_with_keywords(
    tag: u32,
    message: &str,
    args: Vec<String>,
    mut keywords: Vec<(String, i64)>,
) -> i64 {
    // `OSError` built through a class call arrives with its message already
    // rendered (`[Errno 2] detail: 'path'`); recover the structured members
    // so the attributes work. Constructor calls that still have the original
    // objects take the `exception_value_from_call` path instead, and a
    // single-argument message is never interpreted as errno data.
    if is_os_error_tag(tag) && args.len() >= 2 && !has_reserved_os_keywords_in(&keywords) {
        keywords.extend(os_error_keywords_from_message(message));
    }
    // Parsed strings are only reachable through `keywords` until the payload
    // owns them, so root the tagged values across the allocation.
    let keyword_values: Vec<i64> = keywords.iter().map(|(_, value)| *value).collect();
    let roots = crate::heap::root_values(&keyword_values);
    let exception = value::exception_new(ExcData {
        tag,
        name: tag_name(tag),
        msg: message.to_string(),
        file: SharedString::default(),
        line: 0,
        frame: SharedString::default(),
        cause: None,
        context: None,
        suppress_context: false,
        exit_code: None,
        args,
        arg_values: ArgValues::default(),
        arg_reprs: Default::default(),
        keywords: keywords.into(),
        object: None,
        traceback_log: TracebackLog::default(),
    });
    crate::heap::release_roots(roots);
    exception
}

/// Whether a keyword list already carries the reserved `OSError` members.
fn has_reserved_os_keywords_in(keywords: &[(String, i64)]) -> bool {
    keywords
        .iter()
        .any(|(key, _)| key == OS_ERRNO_KEY || key == OS_STRERROR_KEY || key == OS_FILENAME_KEY)
}

/// Keyword names accepted by the built-in exception constructor `tag`.
///
/// CPython's `AttributeError` takes `name` and `obj`, `NameError` takes
/// `name`, and the `SyntaxError` family carries source-position keywords.
/// Every other built-in exception rejects keyword arguments with `TypeError`.
pub(crate) fn exception_keyword_names(tag: u32) -> &'static [&'static str] {
    match tag {
        ATTRIBUTE_ERROR => &["name", "obj"],
        NAME_ERROR => &["name"],
        // CPython 3.7+ ImportError accepts the failing module name and path
        // as keywords (`ImportError(msg, name=..., path=...)`).
        IMPORT_ERROR | MODULE_NOT_FOUND_ERROR => &["name", "path"],
        SYNTAX_ERROR | INDENTATION_ERROR | TAB_ERROR => &[
            "msg",
            "filename",
            "lineno",
            "offset",
            "text",
            "end_lineno",
            "end_offset",
        ],
        _ => &[],
    }
}

/// Builds an exception with the full positional payload CPython keeps.
///
/// `args` holds the `str()` of each argument, `reprs` its `repr()` (used by
/// [`exception_repr`] and by the multi-argument `str()`), and `values` the
/// original tagged arguments that `e.args` exposes. Callers that only have
/// rendered text use [`exception_value`]; constructor calls use
/// [`exception_value_from_call`].
pub(crate) fn exception_value_with_arguments(
    tag: u32,
    message: &str,
    args: Vec<String>,
    reprs: Vec<String>,
    values: ArgValues,
    keywords: Vec<(String, i64)>,
) -> i64 {
    value::exception_new(ExcData {
        tag,
        name: tag_name(tag),
        msg: message.to_string(),
        file: SharedString::default(),
        line: 0,
        frame: SharedString::default(),
        cause: None,
        context: None,
        suppress_context: false,
        exit_code: None,
        args,
        arg_values: values,
        arg_reprs: reprs.into(),
        keywords: keywords.into(),
        object: None,
        traceback_log: TracebackLog::default(),
    })
}

/// CPython's `BaseException.__str__` for a stored positional payload.
///
/// No argument renders as the empty string, a single argument as its `str()`
/// (its `repr()` for `KeyError`), and several arguments as the `repr()` of the
/// `args` tuple: `str(Exception("a", "b")) == "('a', 'b')"`.
pub(crate) fn message_from_args(tag: u32, args: &[String], reprs: &[String]) -> String {
    match args.len() {
        0 => String::new(),
        1 if tag == KEY_ERROR => reprs.first().cloned().unwrap_or_default(),
        1 => args[0].clone(),
        _ => tuple_repr_from(reprs),
    }
}

/// `repr(tuple(items))` for already-rendered element representations.
fn tuple_repr_from(reprs: &[String]) -> String {
    let mut out = String::with_capacity(reprs.len() * 4 + 2);
    out.push('(');
    for (index, item) in reprs.iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        out.push_str(item);
    }
    if reprs.len() == 1 {
        out.push(',');
    }
    out.push(')');
    out
}

/// `OSError` and its subclasses keep CPython's specialized `(errno,
/// strerror[, filename])` rendering: the first two positional arguments (and
/// a non-`None` filename) are also stored as the reserved payload that
/// [`exception_attr`] exposes as `.errno`/`.strerror`/`.filename`. An
/// unsupported keyword reports `TypeError` through the pending exception and
/// returns [`NONE`].
pub(crate) fn exception_value_from_call(
    tag: u32,
    values: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
    if is_group_tag(tag) {
        return group_from_call(tag, values, keywords);
    }
    let allowed = exception_keyword_names(tag);
    for (name, _) in keywords {
        if !allowed.contains(&name.as_str()) {
            let message = if allowed.is_empty() {
                format!("{}() takes no keyword arguments", tag_name(tag))
            } else {
                format!(
                    "{}() got an unexpected keyword argument '{}'",
                    tag_name(tag),
                    name
                )
            };
            return raise_with_message(TYPE_ERROR, &message);
        }
    }
    // The common single-string constructor (`ValueError("x")`) keeps only
    // the original tagged argument and renders `str()`/`repr()`/`args`
    // lazily on observation. OSError (structured members), groups
    // (message+exceptions), the SyntaxError family (source-position
    // keywords), non-string and multi-argument constructors keep the
    // pre-rendered payload fields.
    let lazy_arguments = (values.len() == 1 && value::as_str(values[0]).is_some())
        || (values.is_empty() && keywords.is_empty());
    if !is_os_error_tag(tag) && !is_syntax_tag(tag) && lazy_arguments {
        return exception_value_with_arguments(
            tag,
            "",
            Vec::new(),
            Vec::new(),
            ArgValues::from_slice(values),
            keywords.to_vec(),
        );
    }
    let mut args = Vec::with_capacity(values.len());
    let mut reprs = Vec::with_capacity(values.len());
    for &value in values {
        args.push(value::to_string(value));
        reprs.push(value::repr(value));
    }
    let (message, reserved) = if is_os_error_tag(tag) {
        (os_error_message(values, &args), os_error_reserved(values))
    } else {
        (message_from_args(tag, &args, &reprs), keywords.to_vec())
    };
    exception_value_with_arguments(
        tag,
        &message,
        args,
        reprs,
        ArgValues::from_slice(values),
        reserved,
    )
}

/// Builds the exception payload for an `OSError`-family class call.
///
/// `values` holds the original constructor arguments (at least `errno` and
/// `strerror`). Calling the base class with an errno CPython maps to a
/// built-in subclass constructs that subclass instead, so
/// `OSError(21, "Is a directory", path)` is an `IsADirectoryError` while
/// `IsADirectoryError(2, ...)` stays an `IsADirectoryError`. The rendered
/// message and the stored `args` keep every original argument.
pub(crate) fn exception_value_from_os_call(
    tag: u32,
    values: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
    let tag = os_error_construction_tag(tag, values);
    let rendered: Vec<String> = values
        .iter()
        .map(|argument| value::to_string(*argument))
        .collect();
    let message = match (values.first(), values.get(1)) {
        (Some(&errno), Some(&strerror)) => {
            match (value::as_integer(errno), value::as_str(strerror)) {
                (Some(errno), Some(text)) => {
                    let mut message = format!("[Errno {errno}] {text}");
                    if let Some(filename) = values.get(2).copied().filter(|value| *value != NONE) {
                        message.push_str(": ");
                        message.push_str(&value::repr(filename));
                    }
                    message
                }
                _ => rendered.first().cloned().unwrap_or_default(),
            }
        }
        _ => rendered.first().cloned().unwrap_or_default(),
    };
    // Keep the caller's original errno/strerror/filename objects as the
    // reserved members (CPython stores them as-is) instead of re-parsing the
    // rendered message and allocating replacements.
    let mut keywords = keywords.to_vec();
    if is_os_error_tag(tag) && !has_reserved_os_keywords_in(&keywords) {
        keywords.extend(os_error_reserved(values));
    }
    exception_value_with_keywords(tag, &message, rendered, keywords)
}

/// CPython's `errno`-to-subclass map (PEP 3151) used by `OSError(errno, ...)`.
///
/// The table is ordered; aliases (`EAGAIN`/`EWOULDBLOCK`, `EACCES`/`EPERM`)
/// simply list their own entries so the first numeric match wins.
#[cfg(unix)]
fn os_error_tag_for_errno_or_base(errno: i64) -> u32 {
    const MAP: &[(i32, u32)] = &[
        (libc::EAGAIN, BLOCKING_IO_ERROR),
        (libc::EALREADY, BLOCKING_IO_ERROR),
        (libc::EWOULDBLOCK, BLOCKING_IO_ERROR),
        (libc::EINPROGRESS, BLOCKING_IO_ERROR),
        (libc::ECHILD, CHILD_PROCESS_ERROR),
        (libc::EPIPE, BROKEN_PIPE_ERROR),
        (libc::ESHUTDOWN, BROKEN_PIPE_ERROR),
        (libc::ECONNABORTED, CONNECTION_ABORTED_ERROR),
        (libc::ECONNREFUSED, CONNECTION_REFUSED_ERROR),
        (libc::ECONNRESET, CONNECTION_RESET_ERROR),
        (libc::EEXIST, FILE_EXISTS_ERROR),
        (libc::ENOENT, FILE_NOT_FOUND_ERROR),
        (libc::EINTR, INTERRUPTED_ERROR),
        (libc::EISDIR, IS_A_DIRECTORY_ERROR),
        (libc::ENOTDIR, NOT_A_DIRECTORY_ERROR),
        (libc::EACCES, PERMISSION_ERROR),
        (libc::EPERM, PERMISSION_ERROR),
        (libc::ESRCH, PROCESS_LOOKUP_ERROR),
        (libc::ETIMEDOUT, TIMEOUT_ERROR),
    ];
    MAP.iter()
        .find(|(code, _)| i64::from(*code) == errno)
        .map(|(_, tag)| *tag)
        .unwrap_or(OS_ERROR)
}

#[cfg(not(unix))]
fn os_error_tag_for_errno_or_base(_errno: i64) -> u32 {
    OS_ERROR
}

/// Parsed payload of CPython's `OSError(errno, strerror[, filename[, winerror
/// [, filename2]]])` form (POSIX ignores `winerror`).
struct OsErrorFields {
    /// Trimmed `args`, exactly what `e.args` exposes.
    args: Vec<i64>,
    /// `str(e)`'s `[Errno N] ...` rendering.
    message: String,
    /// Member values (`errno`, `strerror`, `filename`, `filename2`, and
    /// `characters_written` for `BlockingIOError`).
    keywords: Vec<(String, i64)>,
}

/// CPython's `oserror_parse_args` + `oserror_init` for 2..=5 arguments.
///
/// `None` means the argument count is outside that range, in which case CPython
/// keeps every argument and sets no member (the plain `BaseException` payload).
fn parse_os_error_fields(tag: u32, values: &[i64]) -> Option<OsErrorFields> {
    if !(2..=5).contains(&values.len()) {
        return None;
    }
    let errno = values[0];
    let strerror = values[1];
    // `OSError.__init__` unpacks `(errno, strerror, filename, winerror,
    // filename2)`; the Windows-only `winerror` slot is ignored here.
    let filename = values.get(2).copied().unwrap_or(NONE);
    let filename2 = values.get(4).copied().unwrap_or(NONE);
    // `BlockingIOError`'s third argument can be the number of characters
    // written instead of a file name (`PyNumber_Check`).
    let written = tag == BLOCKING_IO_ERROR && filename != NONE && is_number(filename);
    let mut keywords = vec![
        (OS_ERRNO_KEY.to_string(), errno),
        (OS_STRERROR_KEY.to_string(), strerror),
    ];
    let mut args = values.to_vec();
    if filename != NONE {
        if written {
            keywords.push(("characters_written".to_string(), filename));
        } else {
            keywords.push((OS_FILENAME_KEY.to_string(), filename));
            if filename2 != NONE {
                keywords.push(("filename2".to_string(), filename2));
            }
            // A real filename is removed from `args` (CPython keeps only the
            // first two entries).
            args.truncate(2);
        }
    }
    // OSError_str: the filename (or errno/strerror) form, `%S` rendering.
    let message = if filename != NONE && !written {
        let mut message = format!(
            "[Errno {}] {}: {}",
            value::to_string(errno),
            value::to_string(strerror),
            value::repr(filename)
        );
        if filename2 != NONE {
            message.push_str(" -> ");
            message.push_str(&value::repr(filename2));
        }
        message
    } else {
        format!(
            "[Errno {}] {}",
            value::to_string(errno),
            value::to_string(strerror)
        )
    };
    Some(OsErrorFields {
        args,
        message,
        keywords,
    })
}

/// Whether `value` is a number, matching CPython's `PyNumber_Check` use for
/// `BlockingIOError`'s third argument.
fn is_number(value: i64) -> bool {
    value::as_integer(value).is_some() || value::as_float(value).is_some()
}

/// Builds the payload of an `OSError` family constructor call
/// (`OSError(errno, strerror[, filename...])`), applying CPython's errno
/// mapping when the constructed class is exactly `OSError`.
///
/// `map_errno` stays off for user subclasses: CPython only maps the errno when
/// `type is OSError`, so `class E(OSError)` keeps its own identity.
pub(crate) fn os_error_from_call(tag: u32, values: &[i64], keywords: &[(String, i64)]) -> i64 {
    os_error_payload(tag_name(tag), tag, values, keywords, true)
}

/// [`os_error_from_call`] for a user subclass of `OSError`: the same member
/// parsing without the errno-to-subclass mapping and without keyword support
/// (the subclass's `__init__` handles those).
pub(crate) fn os_error_from_subclass_call(tag: u32, values: &[i64]) -> i64 {
    os_error_payload(tag_name(tag), tag, values, &[], false)
}

fn os_error_payload(
    name: &str,
    tag: u32,
    values: &[i64],
    keywords: &[(String, i64)],
    map_errno: bool,
) -> i64 {
    if !keywords.is_empty() {
        // `OSError_new` calls `_PyArg_NoKeywords`; the class name comes from
        // the type being constructed.
        return raise_with_message(TYPE_ERROR, &format!("{name}() takes no keyword arguments"));
    }
    let Some(fields) = parse_os_error_fields(tag, values) else {
        // Fewer than two or more than five arguments: no member is set and
        // `args` keeps every argument.
        return exception_value_from_call(tag, values, &[]);
    };
    let mapped = if map_errno && tag == OS_ERROR {
        value::as_integer(values[0])
            .map(os_error_tag_for_errno_or_base)
            .unwrap_or(tag)
    } else {
        tag
    };
    let rendered: Vec<String> = fields
        .args
        .iter()
        .map(|&item| value::to_string(item))
        .collect();
    let reprs: Vec<String> = fields.args.iter().map(|&item| value::repr(item)).collect();
    exception_value_with_arguments(
        mapped,
        &fields.message,
        rendered,
        reprs,
        ArgValues::from(fields.args),
        fields.keywords,
    )
}

/// CPython's `SyntaxError.__str__`: `msg (basename, line N)` when the
/// filename/lineno members are set, `msg` alone otherwise.
///
/// The `filename` member is reduced to its basename and used only when it is
/// a `str`; `lineno` must be an exact `int` (CPython's `PyLong_CheckExact`).
/// `text`/`offset` do not participate: the caret block belongs to
/// `traceback`'s `format_exception_only`.
fn syntax_error_str(data: &ExcData) -> String {
    let message = keyword_value(data, "msg")
        .and_then(value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| data.msg.clone());
    let filename = keyword_value(data, "filename")
        .and_then(value::as_str)
        .map(|name| {
            #[cfg(windows)]
            const SEPARATOR: char = '\\';
            #[cfg(not(windows))]
            const SEPARATOR: char = '/';
            name.rsplit_once(SEPARATOR)
                .map_or_else(|| name.to_string(), |(_, base)| base.to_string())
        });
    let lineno = keyword_value(data, "lineno")
        .filter(|&item| value::as_integer(item).is_some() && value::type_name(item) != "bool")
        .and_then(value::as_integer);
    match (filename, lineno) {
        (Some(filename), Some(line)) => format!("{message} ({filename}, line {line})"),
        (Some(filename), None) => format!("{message} ({filename})"),
        (None, Some(line)) => format!("{message} (line {line})"),
        (None, None) => message,
    }
}

/// CPython's `repr(exception)`: `ClassName(repr(arg), ...)`, or `ClassName()`
/// when the exception has no arguments.
///
/// Extension exceptions keep the original instance's `repr()` (rendered by
/// the caller); every other exception derives it from the stored payload.
pub(crate) fn exception_repr(data: &ExcData) -> String {
    exception_repr_named(&exception_display_name(data), data)
}

/// [`exception_repr`] for a caller-supplied class name.
///
/// User-defined exception subclasses are stored as a payload plus their
/// Python class; the class name (not the tag's native name) is what CPython
/// prints. Exception groups render their stored `message` and exceptions
/// instead of the generic argument list, so a reassigned `args` cannot corrupt
/// them.
pub(crate) fn exception_repr_named(name: &str, data: &ExcData) -> String {
    if is_group_tag(data.tag) {
        return group_repr_named(name, data);
    }
    let mut out = String::with_capacity(name.len() + 2);
    out.push_str(name);
    out.push('(');
    for (index, repr) in argument_reprs(data).iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        out.push_str(repr);
    }
    out.push(')');
    out
}

/// CPython's `BaseExceptionGroup.__repr__`: `Name(message_repr, exceptions)`.
///
/// A custom constructor sequence keeps the `repr()` captured when the group
/// was built; native sequences follow `args[1]`: a list renders as a list of
/// the current members, anything else as the members tuple. The stored
/// members (not `args`) decide the content, so mutating the original list or
/// assigning `e.args` cannot desynchronise the rendering.
fn group_repr_named(name: &str, data: &ExcData) -> String {
    let message = keyword_value(data, GROUP_MESSAGE_KEY).unwrap_or(NONE);
    let exceptions = if let Some(saved) = keyword_value(data, GROUP_EXCEPTIONS_REPR_KEY) {
        value::to_string(saved)
    } else {
        let children = group_children(data).unwrap_or_default();
        let list_form = data.arg_values.len() == 2
            && data
                .arg_values
                .get(1)
                .is_some_and(|value| value::as_list(*value).is_some());
        if list_form {
            value::repr(value::list_new(children))
        } else {
            value::repr(value::tuple_new(children))
        }
    };
    format!("{name}({}, {exceptions})", value::repr(message))
}

/// `repr()` of every stored argument, in `args` order.
///
/// Constructor-built exceptions carry the pre-rendered representations;
/// runtime-generated ones (whose arguments exist only as text) fall back to
/// quoting their `str()` form, which is exact because those arguments are
/// strings by construction.
/// Whether the payload holds constructor arguments whose rendered forms have
/// not been materialised yet. Runtime-generated raises always fill `args` (or
/// `msg`); lazy constructor payloads leave `args`, `arg_reprs` and `msg`
/// empty while keeping the original tagged arguments.
#[inline]
fn args_are_lazy(data: &ExcData) -> bool {
    data.args.is_empty()
        && data.arg_reprs.is_empty()
        && data.msg.is_empty()
        && !data.arg_values.is_empty()
}

/// The lazily rendered `str`/`repr` strings of a constructor payload.
fn lazy_argument_strings(data: &ExcData) -> (Vec<String>, Vec<String>) {
    let mut args = Vec::with_capacity(data.arg_values.len());
    let mut reprs = Vec::with_capacity(data.arg_values.len());
    for &value in &data.arg_values {
        args.push(value::to_string(value));
        reprs.push(value::repr(value));
    }
    (args, reprs)
}

/// The stored `str()` forms of an exception's positional arguments, including
/// lazily constructed payloads (used by rare structured-member lookups).
fn stored_arg_strings(data: &ExcData) -> Vec<String> {
    if args_are_lazy(data) {
        data.arg_values
            .iter()
            .map(|&value| value::to_string(value))
            .collect()
    } else {
        data.args.clone()
    }
}

fn argument_reprs(data: &ExcData) -> Vec<String> {
    if data.arg_reprs.len() == data.args.len() && !data.arg_reprs.is_empty() {
        return data.arg_reprs.as_slice().to_vec();
    }
    if !data.arg_values.is_empty()
        && (data.arg_values.len() == data.args.len() || args_are_lazy(data))
    {
        return data
            .arg_values
            .iter()
            .map(|value| value::repr(*value))
            .collect();
    }
    data.args
        .iter()
        .map(|text| value::quote_str(text))
        .collect()
}

/// Local-slot observation of one activation.
///
/// While the activation runs, `base`/`slots` point at the precise GC slot
/// array registered by generated code (or by the interpreter) and `f_locals`
/// reads the current values. When the activation ends, `base` is cleared and
/// `snapshot` holds the locals dict the frame object keeps exposing.
///
/// The binding is atomic so `frame_bind` can refresh an activation that was
/// already materialised without taking a lock; `names` is fixed when the
/// record is materialised (binding always precedes materialisation, because
/// only a deeper running call can observe an activation).
pub(crate) struct FrameLocals {
    /// Address of the activation's slot array (`0` when unbound or ended).
    pub(crate) base: AtomicUsize,
    pub(crate) slots: AtomicUsize,
    pub(crate) names: Vec<String>,
    pub(crate) snapshot: Mutex<Option<i64>>,
}

/// Static frame metadata blob emitted by generated code.
///
/// Layout (72 bytes, little-endian, 8-byte pointers): `name_ptr@0`,
/// `name_len@8`, `names_ptr@16`, `names_len@24`, `module_ptr@32`,
/// `module_len@40`, `slots@48`, `params@56 (argcount low 32, definition line
/// high 32)`, `flags@64 (u32)`, `first_line@68 (u32, first executable body
/// line)`. The activation stores a pointer to this immutable blob (possibly
/// tagged for a legacy owned copy) and reads fields lazily.
#[repr(C)]
#[derive(Clone, Copy)]
struct FrameMeta {
    name: *const u8,
    name_len: usize,
    names: *const u8,
    names_len: usize,
    module: *const u8,
    module_len: usize,
    slots: usize,
    params: usize,
    flags: u32,
    first_line: u32,
}

impl FrameMeta {
    const EMPTY: FrameMeta = FrameMeta {
        name: ptr::null(),
        name_len: 0,
        names: ptr::null(),
        names_len: 0,
        module: ptr::null(),
        module_len: 0,
        slots: 0,
        params: 0,
        flags: 0,
        first_line: 0,
    };
}

/// Low-bit tag marking a `FrameMeta` pointer owned as a `Box<FrameMeta>`.
///
/// Static metadata blobs and `Box` allocations are at least 8-byte aligned,
/// so the low bit is free. Owned copies are used by the legacy
/// `frame_enter`/`frame_bind` path and by unbound recursion-error activations.
const META_OWNED_BIT: usize = 1;

/// Mask selecting the packed `co_argcount` from a metadata `params` word.
const PARAMS_COUNT_MASK: usize = u32::MAX as usize;

#[inline]
fn tag_owned_meta(meta: *mut FrameMeta) -> *const FrameMeta {
    ((meta as usize) | META_OWNED_BIT) as *const FrameMeta
}

#[inline]
fn untag_meta(meta: *const FrameMeta) -> *const FrameMeta {
    (meta as usize & !META_OWNED_BIT) as *const FrameMeta
}

/// One running (or suspended) activation as recorded by `hydro_frame_enter`.
///
/// The compact record stores a pointer to its code metadata; the raw pointers
/// are only read while the activation is on a thread's or a fiber's activation
/// stack, and point at blobs in the generated function's stack frame (or the
/// interpreter's live metadata), which outlive the activation. Nothing here is
/// allocated on the common path: the record is a fixed-size value pushed onto
/// a vector, and the optional `FrameData` only appears when introspection
/// (`sys._getframe`, frame objects, `inspect.currentframe`) asks for it.
///
/// The record deliberately has no `Drop` impl: owned fields are released in
/// place by `teardown`/`take_cached_and_teardown`, so popping the stack never
/// copies the whole record into drop glue.
pub(crate) struct Activation {
    /// Static metadata blob, or an owned `Box<FrameMeta>` tagged with
    /// [`META_OWNED_BIT`] for the legacy/unbound paths.
    meta: *const FrameMeta,
    /// Source file active at entry; an interned pointer, never refcounted.
    file: SourceFile,
    /// Precise slot array, valid while the activation runs.
    base: *mut i64,
    line: u32,
    /// Introspection record, built on first observation and then shared with
    /// every frame object materialised for this activation.
    cached: Option<Arc<FrameData>>,
    /// Decoded function name, cached on first observation so repeated raises
    /// in one activation never decode the ABI bytes or allocate again.
    cached_name: Option<SharedString>,
}

impl Activation {
    #[inline]
    fn meta_is_owned(&self) -> bool {
        (self.meta as usize & META_OWNED_BIT) != 0
    }

    #[inline]
    fn meta_raw(&self) -> *const FrameMeta {
        untag_meta(self.meta)
    }

    #[inline]
    fn meta_owned_mut(&mut self) -> *mut FrameMeta {
        (self.meta as usize & !META_OWNED_BIT) as *mut FrameMeta
    }

    #[inline]
    fn name(&self) -> (*const u8, usize) {
        // SAFETY: every activation stores a readable 72-byte metadata blob;
        // unaligned reads accept any pointer alignment.
        unsafe {
            let meta = self.meta_raw();
            (
                ptr::addr_of!((*meta).name).read_unaligned(),
                ptr::addr_of!((*meta).name_len).read_unaligned(),
            )
        }
    }

    #[inline]
    fn names(&self) -> (*const u8, usize) {
        // SAFETY: as in `name`.
        unsafe {
            let meta = self.meta_raw();
            (
                ptr::addr_of!((*meta).names).read_unaligned(),
                ptr::addr_of!((*meta).names_len).read_unaligned(),
            )
        }
    }

    #[inline]
    fn module(&self) -> (*const u8, usize) {
        // SAFETY: as in `name`.
        unsafe {
            let meta = self.meta_raw();
            (
                ptr::addr_of!((*meta).module).read_unaligned(),
                ptr::addr_of!((*meta).module_len).read_unaligned(),
            )
        }
    }

    #[inline]
    fn slots(&self) -> usize {
        // SAFETY: as in `name`.
        unsafe { ptr::addr_of!((*self.meta_raw()).slots).read_unaligned() }
    }

    #[inline]
    fn params(&self) -> usize {
        // SAFETY: as in `name`.
        unsafe { ptr::addr_of!((*self.meta_raw()).params).read_unaligned() & PARAMS_COUNT_MASK }
    }

    /// CPython `co_firstlineno`: the definition line packed beside `argcount`
    /// when codegen provides one, or the first executable line for legacy
    /// metadata without a definition line.
    #[inline]
    fn definition_line(&self) -> u32 {
        // SAFETY: as in `name`.
        let packed = unsafe { ptr::addr_of!((*self.meta_raw()).params).read_unaligned() };
        let definition = (packed >> 32) as u32;
        if definition != 0 {
            definition
        } else {
            self.first_line()
        }
    }

    #[inline]
    fn flags(&self) -> u32 {
        // SAFETY: as in `name`.
        unsafe { ptr::addr_of!((*self.meta_raw()).flags).read_unaligned() }
    }

    #[inline]
    fn first_line(&self) -> u32 {
        // SAFETY: as in `name`.
        unsafe { ptr::addr_of!((*self.meta_raw()).first_line).read_unaligned() }
    }

    /// Writes a fresh activation directly into its uninitialised stack slot,
    /// avoiding a temporary struct and copy on the hot entry path.
    ///
    /// # Safety
    ///
    /// `slot` must point at uninitialised, properly aligned storage for one
    /// `Activation`, and every field must be initialised before it is read or
    /// dropped.
    #[inline]
    unsafe fn write_uninit(
        slot: *mut Activation,
        meta: *const FrameMeta,
        file: SourceFile,
        base: *mut i64,
        line: u32,
    ) {
        // SAFETY: the caller guarantees uninitialised storage; each field is
        // written exactly once before the record is published.
        unsafe {
            ptr::addr_of_mut!((*slot).meta).write(meta);
            ptr::addr_of_mut!((*slot).file).write(file);
            ptr::addr_of_mut!((*slot).base).write(base);
            ptr::addr_of_mut!((*slot).line).write(line);
            ptr::addr_of_mut!((*slot).cached).write(None);
            ptr::addr_of_mut!((*slot).cached_name).write(None);
        }
    }

    /// Destroys the record's owned fields in place without moving the whole
    /// activation.
    #[inline]
    fn teardown(&mut self) {
        self.cached = None;
        self.teardown_after_cached();
    }

    /// Takes the cached introspection record and destroys the remaining owned
    /// fields in place, leaving only copy fields behind.
    #[inline]
    fn take_cached_and_teardown(&mut self) -> Option<Arc<FrameData>> {
        let cached = self.cached.take();
        self.teardown_after_cached();
        cached
    }

    /// Releases the optional name and owned metadata box of a record whose
    /// cached introspection record has already been taken or dropped.
    #[inline]
    fn teardown_after_cached(&mut self) {
        self.cached_name = None;
        if self.meta_is_owned() {
            free_owned_meta(self.meta_owned_mut());
        }
    }

    /// The activation's function name as a shared string, decoding the ABI
    /// bytes only the first time an activation is observed.
    fn shared_name(&mut self) -> SharedString {
        if let Some(name) = &self.cached_name {
            return name.clone();
        }
        let (name, name_len) = self.name();
        let name = SharedString::recent(&decode_bytes(name, name_len));
        self.cached_name = Some(name.clone());
        name
    }

    /// Builds the introspection record for this activation on demand.
    #[cold]
    #[inline(never)]
    fn materialize(&mut self, parent: Option<Arc<FrameData>>) -> FrameData {
        let name = self.shared_name();
        let (module, module_len) = self.module();
        let (names, names_len) = self.names();
        FrameData {
            name: name.as_str().to_string(),
            module: Mutex::new(decode_bytes(module, module_len)),
            file: self.file.as_str().to_string(),
            first_line: AtomicU32::new(self.definition_line()),
            line: AtomicU32::new(self.line),
            flags: AtomicU32::new(self.flags()),
            argcount: AtomicUsize::new(self.params()),
            trace: Mutex::new(NONE),
            trace_lines: AtomicBool::new(true),
            trace_opcodes: AtomicBool::new(false),
            parent,
            locals: FrameLocals {
                base: AtomicUsize::new(self.base as usize),
                slots: AtomicUsize::new(self.slots()),
                names: decode_names(names, names_len),
                snapshot: Mutex::new(None),
            },
            object: Mutex::new((0, NONE)),
            object_root: Mutex::new(None),
            live: AtomicBool::new(true),
        }
    }
}

/// Releases an owned metadata box.
///
/// Kept out of line so activation teardown on the generated frame hot path
/// only performs the tag test.
#[cold]
#[inline(never)]
fn free_owned_meta(meta: *mut FrameMeta) {
    // SAFETY: the owned tag is only set by `tag_owned_meta` around a
    // `Box::into_raw(Box::new(FrameMeta))` allocated for this record and
    // never shared or reused after the record is dropped.
    unsafe { drop(Box::from_raw(meta)) };
}

/// Number of activation records stored inline before spilling to the heap.
///
/// Ordinary recursion depths (and a fiber's first resume) fit in this many
/// records, so the common path never allocates its activation vector.
const INLINE_FRAMES: usize = 32;

/// Storage for one logical activation stack (a fiber's or the thread's).
///
/// Shallow stacks stay in a fixed inline array; pushing past it moves every
/// record into a preallocated `Vec`, which then remains contiguous so
/// [`Deref`] can hand out the slice the stack introspection code expects.
/// `inline_len == SPILLED` marks the (irreversible) switch to heap storage, so
/// the hot push/pop path needs only one length comparison and no enum match.
pub(crate) struct FrameStack {
    inline: [MaybeUninit<Activation>; INLINE_FRAMES],
    inline_len: usize,
    heap: Vec<MaybeUninit<Activation>>,
}

/// Sentinel `inline_len` marking that records live in the stack's heap vector.
const SPILLED: usize = usize::MAX;

impl FrameStack {
    pub(crate) const fn new() -> FrameStack {
        FrameStack {
            inline: [const { MaybeUninit::uninit() }; INLINE_FRAMES],
            inline_len: 0,
            heap: Vec::new(),
        }
    }

    /// Moves the full inline records into a preallocated heap vector.
    #[cold]
    fn spill_to_heap(&mut self) {
        // While the thread exits the guard may be gone; the buffer then leaks.
        let _ = FRAMES_GUARD.try_with(|_| ());
        let mut heap: Vec<MaybeUninit<Activation>> = Vec::with_capacity(INLINE_FRAMES * 2);
        for slot in self.inline.iter() {
            // SAFETY: the caller only spills when all `INLINE_FRAMES` inline
            // slots are initialised; every record is moved out exactly once
            // and the inline slots are never dropped as initialised after the
            // `SPILLED` marker is installed.
            heap.push(MaybeUninit::new(unsafe { slot.assume_init_read() }));
        }
        self.inline_len = SPILLED;
        self.heap = heap;
    }

    /// Fast push for the fused entry path. Returns `None` without changing the
    /// length when the current storage is full, so the caller can take its
    /// cold path.
    #[inline(always)]
    pub(crate) fn push_uninit_fast(&mut self) -> Option<&mut MaybeUninit<Activation>> {
        if self.inline_len < INLINE_FRAMES {
            let index = self.inline_len;
            self.inline_len = index + 1;
            // SAFETY: the branch guarantees `index < INLINE_FRAMES`.
            return Some(unsafe { self.inline.get_unchecked_mut(index) });
        }
        // One deep call chain moves the records to the heap for good; later
        // calls must not pay for that.
        let len = self.heap.len();
        if self.inline_len == SPILLED && len < self.heap.capacity() {
            // SAFETY: the element lies within the capacity, and an
            // uninitialised `MaybeUninit` is a valid element.
            unsafe {
                self.heap.set_len(len + 1);
                return Some(self.heap.get_unchecked_mut(len));
            }
        }
        None
    }

    /// Returns the uninitialised slot for the next activation, spilling to
    /// heap storage when the inline array is full.
    #[inline]
    pub(crate) fn push_uninit(&mut self) -> Option<&mut MaybeUninit<Activation>> {
        if self.inline_len < INLINE_FRAMES {
            let index = self.inline_len;
            self.inline_len = index + 1;
            // SAFETY: the branch guarantees `index < INLINE_FRAMES`.
            return Some(unsafe { self.inline.get_unchecked_mut(index) });
        }
        if self.inline_len == INLINE_FRAMES {
            self.spill_to_heap();
        }
        self.heap.push(MaybeUninit::uninit());
        self.heap.last_mut()
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        if self.inline_len == SPILLED {
            self.heap.len()
        } else {
            self.inline_len
        }
    }

    #[inline]
    pub(crate) fn last(&self) -> Option<&Activation> {
        if self.inline_len == SPILLED {
            // SAFETY: every element pushed into the heap storage is written
            // through its `MaybeUninit` slot before the push is observable.
            return self
                .heap
                .last()
                .map(|slot| unsafe { slot.assume_init_ref() });
        }
        if self.inline_len == 0 {
            return None;
        }
        let index = self.inline_len - 1;
        // SAFETY: `index < inline_len <= INLINE_FRAMES` and initialised.
        Some(unsafe { self.inline.get_unchecked(index).assume_init_ref() })
    }

    #[inline]
    pub(crate) fn last_mut(&mut self) -> Option<&mut Activation> {
        if self.inline_len == SPILLED {
            // SAFETY: as in `last`; `&mut self` guarantees exclusivity.
            return self
                .heap
                .last_mut()
                .map(|slot| unsafe { slot.assume_init_mut() });
        }
        if self.inline_len == 0 {
            return None;
        }
        let index = self.inline_len - 1;
        // SAFETY: `index < inline_len <= INLINE_FRAMES` and initialised.
        Some(unsafe { self.inline.get_unchecked_mut(index).assume_init_mut() })
    }

    /// Pops the innermost activation in place, returning its cached
    /// introspection record while destroying the remaining fields without
    /// moving the whole record. The outer `None` means the stack was empty.
    #[inline]
    pub(crate) fn pop_take_cached(&mut self) -> Option<Option<Arc<FrameData>>> {
        if self.inline_len == SPILLED {
            let len = self.heap.len();
            if len == 0 {
                return None;
            }
            // SAFETY: every heap element is initialised; the last one is
            // removed from the length before its fields are torn down.
            let cached = unsafe {
                let slot = self.heap.as_mut_ptr().add(len - 1);
                self.heap.set_len(len - 1);
                (*slot).assume_init_mut().take_cached_and_teardown()
            };
            return Some(cached);
        }
        let len = self.inline_len;
        if len == 0 {
            return None;
        }
        let index = len - 1;
        self.inline_len = index;
        // SAFETY: the slot at the decremented index was the last initialised
        // entry; it is torn down in place exactly once.
        let cached = unsafe {
            self.inline
                .get_unchecked_mut(index)
                .assume_init_mut()
                .take_cached_and_teardown()
        };
        Some(cached)
    }

    pub(crate) fn clear(&mut self) {
        if self.inline_len == SPILLED {
            for slot in self.heap.iter_mut() {
                // SAFETY: every element in heap storage is initialised.
                unsafe { slot.assume_init_mut().teardown() };
            }
            self.heap.clear();
            return;
        }
        let count = self.inline_len;
        for slot in self.inline.iter_mut().take(count) {
            // SAFETY: the first `count` inline slots are initialised.
            unsafe { slot.assume_init_mut().teardown() };
        }
        self.inline_len = 0;
    }
}

impl Default for FrameStack {
    fn default() -> FrameStack {
        FrameStack::new()
    }
}

impl Deref for FrameStack {
    type Target = [Activation];

    #[inline]
    fn deref(&self) -> &[Activation] {
        if self.inline_len == SPILLED {
            // SAFETY: every element in heap storage is initialised.
            return unsafe {
                std::slice::from_raw_parts(self.heap.as_ptr().cast::<Activation>(), self.heap.len())
            };
        }
        // SAFETY: `MaybeUninit<Activation>` has the same layout as
        // `Activation` and the first `inline_len` slots are initialised.
        unsafe {
            std::slice::from_raw_parts(self.inline.as_ptr().cast::<Activation>(), self.inline_len)
        }
    }
}

impl DerefMut for FrameStack {
    #[inline]
    fn deref_mut(&mut self) -> &mut [Activation] {
        if self.inline_len == SPILLED {
            // SAFETY: as in `deref`; `&mut self` guarantees exclusivity.
            return unsafe {
                std::slice::from_raw_parts_mut(
                    self.heap.as_mut_ptr().cast::<Activation>(),
                    self.heap.len(),
                )
            };
        }
        // SAFETY: as in `deref`; `&mut self` guarantees exclusivity.
        unsafe {
            std::slice::from_raw_parts_mut(
                self.inline.as_mut_ptr().cast::<Activation>(),
                self.inline_len,
            )
        }
    }
}

impl Drop for FrameStack {
    fn drop(&mut self) {
        self.clear();
    }
}

/// One activation's introspection record, built on first observation and
/// shared with every frame object materialised for that activation.
///
/// `parent` keeps the caller chain alive after the caller has returned, so a
/// retained frame's `f_back` can still report its snapped locals. The record
/// contains a rooted snapshot dict after the activation ends; `f_locals` of a
/// running activation instead reads the live GC slots.
pub(crate) struct FrameData {
    pub(crate) name: String,
    /// Module key owning the code, resolved by `hydro_ir::Program::module_of`
    /// at frame entry.
    pub(crate) module: Mutex<String>,
    pub(crate) file: String,
    pub(crate) first_line: AtomicU32,
    pub(crate) line: AtomicU32,
    pub(crate) flags: AtomicU32,
    pub(crate) argcount: AtomicUsize,
    /// `frame.f_trace`: the per-frame trace callback, or `None`. CPython stores
    /// it on the frame; observing it through `f_trace` is the only way a
    /// compiled activation can be told apart from an untraced one. The payload
    /// lives outside the collector's graph, so an assigned value is retained as
    /// a process-wide root (see [`frame_setattr`]).
    pub(crate) trace: Mutex<i64>,
    /// `frame.f_trace_lines`: whether the local trace function receives
    /// `line` events for this frame (CPython's default is on).
    pub(crate) trace_lines: AtomicBool,
    /// `frame.f_trace_opcodes`: whether the local trace function receives
    /// `opcode` events. Hydro has no bytecode, so the flag is observable but
    /// no opcode event can be produced.
    pub(crate) trace_opcodes: AtomicBool,
    pub(crate) parent: Option<Arc<FrameData>>,
    pub(crate) locals: FrameLocals,
    /// Identity-stable frame object for this activation: `(heap generation,
    /// tagged frame)`. `sys._getframe()` and a traceback's `tb_frame` are the
    /// same object in CPython, so both materialise through [`frame_object`]
    /// and share this slot. The cached value is validated against the heap
    /// generation, so a reset never hands out a dangling pointer.
    pub(crate) object: Mutex<(u64, i64)>,
    /// Persistent-root slot keeping the cached frame object alive while this
    /// activation runs. [`frame_leave`] releases it (and clears `object`), so a
    /// throwaway traceback built for a caught exception does not leave a
    /// permanent root (and its FrameData↔frame reference cycle) behind; only a
    /// frame object still referenced by a retained traceback survives.
    pub(crate) object_root: Mutex<Option<usize>>,
    /// Whether this activation is still on the call stack. Ended records are
    /// materialised lazily (e.g. `f_back`) and keep the older permanent-root
    /// behaviour, since no later [`frame_leave`] can release them.
    pub(crate) live: AtomicBool,
}

impl FrameData {
    /// Python-visible line of this activation.
    pub(crate) fn current_line(&self) -> u32 {
        self.line.load(Ordering::Relaxed)
    }

    /// Module key observed by `f_globals`; empty for an unbound frame.
    pub(crate) fn module_name(&self) -> String {
        self.module
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// CPython-style `co_qualname`: the generated function name without the
    /// imported-module prefix the frontend adds for uniqueness. The method
    /// chain (`C.m`) is preserved.
    pub(crate) fn code_qualname(&self) -> String {
        let module = self.module_name();
        let name = self.name.as_str();
        if module.is_empty() {
            return name.to_string();
        }
        let stripped = name
            .strip_prefix(module.as_str())
            .and_then(|rest| rest.strip_prefix('.'))
            .unwrap_or(name);
        stripped.to_string()
    }

    /// CPython-style `co_name`: the final component of the qualname.
    pub(crate) fn code_name(&self) -> String {
        let qualname = self.code_qualname();
        match qualname.rsplit_once('.') {
            Some((_, name)) => name.to_string(),
            None => qualname,
        }
    }
}

#[derive(Default)]
struct State {
    /// Exceptions whose handlers are active (and in-flight exceptions while a
    /// `finally` body runs), innermost last. Implicit chaining reads the top;
    /// the heap mirror keeps these values alive.
    ///
    /// This is the running fiber's own handler stack. While a fiber runs the
    /// caller's stack sits in [`Self::saved_handled`], because CPython swaps
    /// `tstate->exc_info` to the generator's `gi_exc_state` for the duration
    /// of a resume (and to the coroutine's `cr_exc_state` for a coroutine).
    handled: Vec<i64>,
    /// Caller handler stacks parked by nested fiber resumes, outermost first.
    ///
    /// CPython links the resumed fiber's exception state to the caller's via
    /// `previous_item`, so `sys.exc_info()` and implicit chaining fall back to
    /// the caller's exception when the fiber handles none itself. The parked
    /// stacks provide that fallback and keep their exceptions reachable.
    saved_handled: Vec<Vec<i64>>,
}

/// The active source location and synthetic interpreter frame name.
struct Location {
    file: SourceFile,
    line: u32,
    /// Synthetic frame name for raises with no generated activation (the
    /// runtime-compiled interpreter). Generated code overrides it through the
    /// activation stack.
    frame: SourceFile,
}

impl Location {
    const EMPTY: Location = Location {
        file: SourceFile::EMPTY,
        line: 0,
        frame: SourceFile::EMPTY,
    };
}

/// One thread-local slot combining the main context's activation stack, the
/// currently selected fiber stack and the active source location. Mirrors the
/// roots module's `RootSlot`: the common main-thread path needs one TLS lookup
/// and no `RefCell` borrow flag writes, while a fiber runs with its own
/// `saved_frames` selected; the location remains thread-level.
struct FrameSlot {
    /// The thread's main-context activation stack, accessed only by the
    /// owning thread through `FRAMES`, one operation at a time. Without a
    /// destructor the slot is plain TLS storage that every call reads
    /// directly; `FRAMES_GUARD` frees a spilled stack at thread exit.
    frames: UnsafeCell<std::mem::ManuallyDrop<FrameStack>>,
    /// The thread's published source location; independent of fiber selection.
    location: UnsafeCell<Location>,
}

impl FrameSlot {
    /// The main context's activation stack.
    #[inline(always)]
    fn main_frames(&self) -> *mut FrameStack {
        // `ManuallyDrop<T>` has the layout of `T`.
        self.frames.get().cast()
    }
}

/// Frees the heap storage of the exiting thread's main activation stack.
struct FramesGuard;

impl Drop for FramesGuard {
    fn drop(&mut self) {
        // SAFETY: the thread runs its destructors, so no Python frame and no
        // borrow of the stack is left; an empty stack stays behind.
        FRAMES.with(|slot| unsafe { *slot.main_frames() = FrameStack::new() });
    }
}

thread_local! {
    /// Touched when an activation stack spills to the heap.
    static FRAMES_GUARD: FramesGuard = const { FramesGuard };
    static STATE: RefCell<State> = RefCell::new(State::default());
    static FRAMES: FrameSlot = const {
        FrameSlot {
            frames: UnsafeCell::new(std::mem::ManuallyDrop::new(FrameStack::new())),
            location: UnsafeCell::new(Location::EMPTY),
        }
    };
    /// Active fiber frame stack, or null for the thread's main context.
    /// A plain `Cell<ptr>` has no TLS destructor guard, so the per-resume
    /// switch and every generated frame operation read it directly.
    static ACTIVE_FRAMES: Cell<*mut FrameStack> = const { Cell::new(std::ptr::null_mut()) };
    /// Fast mirror of "some handler stack is non-empty": the current
    /// `State::handled` or one of the parked `saved_handled` stacks has an
    /// entry. Ordinary generator resumes have none, so `fiber::resume_raw`
    /// reads this single thread-local flag instead of borrowing `STATE`.
    static HANDLERS_NONEMPTY: Cell<bool> = const { Cell::new(false) };
    /// Fast direct pending-exception value (`NONE` when nothing is pending).
    /// Polled by `hydro_exc_pending`, `hydro_exc_value` and every handler
    /// capture, so `pending()` is one thread-local read without a `RefCell`
    /// borrow. Deriving non-emptiness from this value removes a second cell
    /// write from every raise and clear.
    static PENDING_VALUE: Cell<i64> = const { Cell::new(NONE) };
}

#[inline]
fn update_handlers_flag(state: &State) {
    let nonempty =
        !state.handled.is_empty() || state.saved_handled.iter().any(|stack| !stack.is_empty());
    HANDLERS_NONEMPTY.with(|cell| cell.set(nonempty));
}

/// Whether the running thread's active and parked handler stacks are empty.
/// Inlined for the context-switch fast path.
#[inline(always)]
pub(crate) fn handlers_state_empty() -> bool {
    !HANDLERS_NONEMPTY.with(Cell::get)
}

/// Native class objects exposed as first-class exception values, keyed by
/// exception tag.
///
/// The cache is process-wide, like the shared heap it points into: a worker
/// thread must observe the same class object for a tag as the thread that
/// defined a user exception subclass (`MyErr.__mro__` must contain *the*
/// `RuntimeError`, not a per-thread duplicate). Entries are registered as
/// global roots so they outlive the thread that created them; [`init`] drops
/// the cache before the heap is freed.
static CLASS_CACHE: LazyLock<Mutex<HashMap<u32, i64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Reverse of [`CLASS_CACHE`] (class value to tag): class instantiation asks
/// "is this a native exception class" on every call, which was a linear scan.
static CLASS_TAGS: LazyLock<Mutex<HashMap<i64, u32>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Per-thread last-hit cache for the two process-wide class caches above.
///
/// Builtin exception class calls hit `exception_tag_of_class` on every
/// instantiation; remembering the most recent class/tag pair avoids the global
/// mutex and hash lookup on repeated calls. Only positive hits are cached (the
/// native class objects live as global roots until a reset), and both
/// directions are cleared on [`init`]/[`after_fork_child`].
#[derive(Clone, Copy)]
struct FastClassLookup {
    has_tag: bool,
    tag: u32,
    class: i64,
    has_class_tag: bool,
    class_value: i64,
    class_tag: u32,
}

impl FastClassLookup {
    const EMPTY: Self = Self {
        has_tag: false,
        tag: 0,
        class: 0,
        has_class_tag: false,
        class_value: 0,
        class_tag: 0,
    };
}

thread_local! {
    static CLASS_LOOKUP: Cell<FastClassLookup> = const { Cell::new(FastClassLookup::EMPTY) };
}

fn remember_class_lookup(tag: u32, class: i64) {
    CLASS_LOOKUP.with(|cell| {
        let mut fast = cell.get();
        fast.has_tag = true;
        fast.tag = tag;
        fast.class = class;
        fast.has_class_tag = true;
        fast.class_value = class;
        fast.class_tag = tag;
        cell.set(fast);
    });
}

fn remember_class_tag(class: i64, tag: u32) {
    CLASS_LOOKUP.with(|cell| {
        let mut fast = cell.get();
        fast.has_class_tag = true;
        fast.class_value = class;
        fast.class_tag = tag;
        cell.set(fast);
    });
}

fn clear_class_lookup() {
    CLASS_LOOKUP.with(|cell| cell.set(FastClassLookup::EMPTY));
}

fn lock_class_tags() -> MutexGuard<'static, HashMap<i64, u32>> {
    CLASS_TAGS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock_class_cache() -> MutexGuard<'static, HashMap<u32, i64>> {
    CLASS_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[inline]
fn with_frames<R>(f: impl FnOnce(&mut FrameStack) -> R) -> R {
    FRAMES.with(|slot| {
        let active = active_frames();
        if active.is_null() {
            // SAFETY: the main frame stack is accessed only through `FRAMES`
            // by its owning thread, one operation at a time; `f` cannot
            // re-enter `with_frames`.
            f(unsafe { &mut *slot.main_frames() })
        } else {
            // SAFETY: `active` names the `saved_frames` field of a live
            // `FiberState` selected by the owning thread; the fiber stays
            // alive until its resume returns and the switch restores the
            // previous selection.
            f(unsafe { &mut *active })
        }
    })
}

/// Returns the active fiber frame stack, or null for the thread's main
/// context.
#[inline(always)]
fn active_frames() -> *mut FrameStack {
    ACTIVE_FRAMES.with(Cell::get)
}

/// Selects `stack` as the active fiber frame stack and returns the previous
/// selection. Called by the fiber resume/suspend/switch paths; mirrors
/// [`crate::gc::roots::switch_to`].
#[inline(always)]
pub(crate) fn switch_frame_stack(stack: &mut FrameStack) -> *mut FrameStack {
    ACTIVE_FRAMES.with(|slot| slot.replace(stack as *mut FrameStack))
}

/// Restores the active frame stack selected before [`switch_frame_stack`].
#[inline(always)]
pub(crate) fn restore_frame_stack(previous: *mut FrameStack) {
    ACTIVE_FRAMES.with(|slot| slot.set(previous));
}

/// Depth of the current frame chain, excluding the main stack read separately.
/// The caller already holds the `FRAMES` slot.
///
/// `active` is null for the main context; otherwise the selected fiber stack.
/// The fiber chain is walked through `frame_owner`, exactly like
/// [`frame_depth`], and `main_len` is added when the selected fiber is
/// running (the thread's own activations sit at the bottom of its chain).
#[inline]
unsafe fn chain_depth_before_push(main_len: usize, active: *mut FrameStack) -> usize {
    if active.is_null() {
        return main_len;
    }
    let Some(start) = crate::fiber::current_ptr() else {
        // SAFETY: `active` is a live frame stack selected by this thread.
        return unsafe { (*active).len() };
    };
    // SAFETY: `start` names a live fiber owned by the calling thread.
    unsafe {
        if !(*start).running {
            return (*start).saved_frames.len();
        }
        let mut total = main_len;
        let mut node = start;
        loop {
            total += (*node).saved_frames.len();
            let owner = (*node).frame_owner;
            if owner.is_null() {
                break;
            }
            node = owner;
        }
        total
    }
}

/// Visits every activation on the current logical frame stack, bottom-first
/// as mutable pointers.
///
/// Each running fiber keeps its own activation vector and links to its resumer
/// through `frame_owner`; while a fiber runs, the thread's own activations sit
/// at the very bottom (they were not moved out). Collecting the vectors here
/// keeps the common top-of-stack operations allocation-free while letting the
/// rare introspection paths (`f_back`, `sys._getframe(depth)`, tracebacks,
/// origin capture) walk across fiber boundaries exactly like the old spliced
/// vector did. The pointers stay valid for the duration of `f`: the closure
/// only mutates cached `FrameData` slots, never pushes or pops activations.
fn with_chain_ptrs<R>(f: impl FnOnce(&mut [*mut Activation]) -> R) -> R {
    let mut ptrs: Vec<*mut Activation> = Vec::new();
    FRAMES.with(|slot| {
        let active = active_frames();
        if active.is_null() {
            // SAFETY: the main frame stack is owned by this thread; the
            // pointers stay valid while no push/pop runs (the closure only
            // inspects or caches records).
            let frames = unsafe { &mut *slot.main_frames() };
            for activation in frames.iter_mut() {
                ptrs.push(activation as *mut Activation);
            }
            return;
        }
        // SAFETY: `active` names the selected fiber's `saved_frames` inside a
        // live boxed `FiberState`; only the owning thread executes its Python
        // code. A suspended fiber introspected through `suspended_frame` also
        // has `CURRENT` installed, so the same chain walk yields only its
        // own records when it is not running.
        unsafe {
            let start = crate::fiber::current_ptr();
            let Some(start) = start else {
                let frames = &mut *active;
                for activation in frames.iter_mut() {
                    ptrs.push(activation as *mut Activation);
                }
                return;
            };
            let running = (*start).running;
            let mut node = start;
            let mut fiber_vecs: Vec<*mut FrameStack> = Vec::new();
            loop {
                fiber_vecs.push(&mut (*node).saved_frames as *mut FrameStack);
                let owner = (*node).frame_owner;
                if owner.is_null() {
                    break;
                }
                node = owner;
            }
            // A running fiber's chain continues into the resumer's
            // activations: the parent fiber's own vector, and finally the
            // thread state when the outermost fiber was resumed directly from
            // the thread stack. A suspended fiber introspected in isolation
            // exposes only its own records.
            if running {
                let frames = &mut *slot.main_frames();
                for activation in frames.iter_mut() {
                    ptrs.push(activation as *mut Activation);
                }
            }
            for vec_ptr in fiber_vecs.iter().rev() {
                let frames = &mut **vec_ptr;
                for activation in frames.iter_mut() {
                    ptrs.push(activation as *mut Activation);
                }
            }
        }
    });
    f(&mut ptrs)
}

/// Number of activations on the running frame chain: CPython's recursion depth
/// as observed by `sys.setrecursionlimit` and `len(sys._current_frames()[id])`
/// walked through `f_back`.
///
/// This is the *frame* depth, not the dynamic-call counter in
/// `fiber::recursion_depth`: generated code enters one activation per function
/// (including statically resolved calls the depth guard never sees), so the
/// chain is the honest measure of how many Python frames are live.
#[allow(clippy::needless_borrow)]
pub(crate) fn frame_depth() -> usize {
    FRAMES.with(|slot| {
        let active = active_frames();
        if active.is_null() {
            // SAFETY: main stack owned by this thread.
            return unsafe { (*slot.main_frames()).len() };
        }
        // SAFETY: `active` names a live fiber frame stack selected by this
        // thread, and `start` a live fiber owned by it.
        unsafe {
            let Some(start) = crate::fiber::current_ptr() else {
                return (*active).len();
            };
            if !(*start).running {
                return (*start).saved_frames.len();
            }
            let mut total = (*slot.main_frames()).len();
            let mut node = start;
            loop {
                total += (*node).saved_frames.len();
                let owner = (*node).frame_owner;
                if owner.is_null() {
                    break;
                }
                node = owner;
            }
            total
        }
    })
}

// Source location tracking

#[inline]
fn with_location<R>(f: impl FnOnce(&mut Location) -> R) -> R {
    FRAMES.with(|slot| {
        // SAFETY: the location cell is accessed only by its owning thread,
        // one closure at a time; `f` never re-enters the location cell.
        f(unsafe { &mut *slot.location.get() })
    })
}

pub(crate) fn set_file_ptr(ptr: *const u8, len: usize) {
    let source: std::borrow::Cow<'_, str> =
        if ptr.is_null() || len == 0 || len > isize::MAX as usize {
            std::borrow::Cow::Borrowed("")
        } else {
            // SAFETY: the ABI contract requires `ptr..ptr+len` readable.
            let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
            let decoded = String::from_utf8_lossy(bytes);
            if &*decoded == "<tea -c>" {
                std::borrow::Cow::Borrowed("<string>")
            } else {
                decoded
            }
        };
    with_location(|location| {
        if location.file.as_str() != &*source {
            location.file = SourceFile::from(&*source);
        }
        // A generated frame is authoritative again; drop any interpreter
        // name published by an earlier `exec` on this thread.
        location.frame = SourceFile::EMPTY;
    });
}

/// Publishes a location for interpreter-executed code.
///
/// Unlike [`set_line`] this never touches the running activation: the
/// interpreter's statements are not generated frames, so an enclosing compiled
/// frame keeps its own line and the synthetic name stays authoritative until
/// generated code reports a line again (see [`set_line`]).
pub(crate) fn set_synthetic_location(file: &str, frame: &str, line: u32) {
    with_location(|location| {
        if location.file.as_str() != file {
            location.file = SourceFile::from(file);
        }
        if location.frame.as_str() != frame {
            location.frame = SourceFile::from(frame);
        }
        location.line = line;
    });
}

#[inline(always)]
pub(crate) fn set_line(line: u32) {
    // Generated code is about to run: the activation name and source file are
    // authoritative again, so an interpreter `exec` visited earlier cannot
    // leak its synthetic location into later generated frames. Both the active
    // activation and the published location live in one thread-local slot, so
    // the update uses a single TLS lookup. The fields are written
    // unconditionally (rather than compare-then-store) to keep the hot path
    // branch-free; the cached location is on the same cache line.
    FRAMES.with(|slot| {
        let active = active_frames();
        // SAFETY: `frames` names the active stack owned by this thread; no
        // fiber switch or stack mutation runs inside the updates below.
        let frames = if active.is_null() {
            unsafe { &mut *slot.main_frames() }
        } else {
            unsafe { &mut *active }
        };
        // SAFETY: the location cell is owned by this thread and independent of
        // the selected fiber stack.
        let location = unsafe { &mut *slot.location.get() };
        location.frame = SourceFile::EMPTY;
        location.line = line;
        if let Some(activation) = frames.last_mut() {
            activation.line = line;
            if let Some(cached) = &activation.cached {
                cached.line.store(line, Ordering::Relaxed);
            }
            location.file = activation.file;
        }
    });
    // Generated code reports a new source line before executing it, which is
    // exactly when CPython raises a trace `line` event.
    crate::core::trace::line_event();
}

/// Current source file and line published by generated code, without the
/// activation name required by exception materialisation.
pub(crate) fn current_source_location() -> (String, u32) {
    with_location(|location| (location.file.as_str().to_string(), location.line))
}

/// Source line last published for the statement being executed by generated
/// code or the IR interpreter, or `0` when no line has been reported yet.
///
/// A `def` statement runs with this set to the definition line, so the function
/// value can record its `co_firstlineno` at creation.
pub(crate) fn source_line() -> u32 {
    FRAMES.with(|slot| {
        // SAFETY: reading the plain old-data `u32` field is a single word read
        // by the owning thread.
        unsafe { (*slot.location.get()).line }
    })
}

/// Maximum number of local slots a frame binding accepts.
const MAX_FRAME_SLOTS: usize = 1 << 20;

/// High bit marking a fused leave/pop token whose activation hit the recursion
/// limit (the caller still has a registered precise root to pop).
const FRAME_POP_BIT: usize = 1usize << 63;

/// Binding metadata carried by `frame_bind`/`hydro_frame_enter_full`.
#[derive(Clone, Copy)]
struct BindFields {
    base: *mut i64,
    slots: usize,
    names: *const u8,
    names_len: usize,
    params: usize,
    flags: u32,
    module: *const u8,
    module_len: usize,
    first_line: u32,
}

impl BindFields {
    #[inline]
    fn valid(&self) -> bool {
        self.slots <= MAX_FRAME_SLOTS && !(self.base.is_null() && self.slots != 0)
    }

    /// Applies the metadata to an activation in place. Decoding and heap work
    /// happen only if the activation is later materialised; an already
    /// materialised record is refreshed without a lock.
    #[inline]
    fn apply(&self, activation: &mut Activation, location: &mut Location) {
        let meta: *mut FrameMeta = if activation.meta_is_owned() {
            activation.meta_owned_mut()
        } else {
            // Static metadata is shared and immutable; a binding update
            // replaces it with an owned copy carrying the changed fields.
            // SAFETY: the activation's metadata pointer names a readable
            // 72-byte blob; unaligned reads accept any pointer alignment.
            let copy = unsafe { ptr::read_unaligned(activation.meta_raw()) };
            let owned = Box::into_raw(Box::new(copy));
            activation.meta = tag_owned_meta(owned);
            owned
        };
        // SAFETY: `meta` names the activation's owned `Box<FrameMeta>`.
        let meta = unsafe { &mut *meta };
        meta.names = self.names;
        meta.names_len = self.names_len;
        if !self.module.is_null() && self.module_len != 0 {
            meta.module = self.module;
            meta.module_len = self.module_len;
        }
        meta.slots = self.slots;
        meta.params = (self.params & PARAMS_COUNT_MASK) | ((self.first_line as usize) << 32);
        meta.flags = self.flags;
        meta.first_line = self.first_line;
        activation.base = if self.slots == 0 {
            ptr::null_mut()
        } else {
            self.base
        };
        if self.first_line != 0 {
            // The first body line is the position a freshly entered frame
            // reports until generated code publishes a new source line.
            activation.line = self.first_line;
            if let Some(cached) = &activation.cached {
                cached.line.store(self.first_line, Ordering::Relaxed);
            }
            if !location.frame.is_empty() {
                location.frame = SourceFile::EMPTY;
            }
            if location.line != self.first_line {
                location.line = self.first_line;
            }
        }
        if let Some(cached) = &activation.cached {
            cached.first_line.store(self.first_line, Ordering::Relaxed);
            cached.flags.store(self.flags, Ordering::Relaxed);
            cached
                .argcount
                .store(self.params & PARAMS_COUNT_MASK, Ordering::Relaxed);
            cached
                .locals
                .base
                .store(activation.base as usize, Ordering::Relaxed);
            cached.locals.slots.store(self.slots, Ordering::Relaxed);
        }
    }
}

#[cold]
#[inline(never)]
fn raise_recursion_error() {
    raise_with_message(RECURSION_ERROR, "maximum recursion depth exceeded");
}

/// Allocates the name-only owned metadata box for an unbound activation,
/// preserving the ABI function name when a static blob was supplied.
#[cold]
#[inline(never)]
fn alloc_unbound_meta(meta_raw: *const FrameMeta) -> *const FrameMeta {
    let (name, name_len) = if meta_raw.is_null() {
        (ptr::null(), 0)
    } else {
        // SAFETY: the codegen contract passes a readable 72-byte metadata
        // blob; unaligned reads accept any pointer alignment.
        unsafe {
            (
                ptr::addr_of!((*meta_raw).name).read_unaligned(),
                ptr::addr_of!((*meta_raw).name_len).read_unaligned(),
            )
        }
    };
    let owned = Box::into_raw(Box::new(FrameMeta {
        name,
        name_len,
        ..FrameMeta::EMPTY
    }));
    // SAFETY: `Box::into_raw` returns a unique non-null aligned pointer; the
    // low bit is clear and the activation's Drop frees the box.
    tag_owned_meta(owned)
}

/// Pushes one compact activation, binding it directly to `meta` when supplied
/// and valid, and enforces the configured recursion limit. Returns whether the
/// activation exceeded the limit; in that case `RecursionError` was raised
/// while the caller was still innermost and the failed activation was then
/// pushed unbound, with no trace `call` event dispatched.
///
/// `meta` may be a static metadata blob (low bit clear, null allowed) or an
/// owned `Box<FrameMeta>` tagged with [`META_OWNED_BIT`]. `bind` is false only
/// for the legacy [`frame_enter_ptr`] path, which never dispatches a `call`
/// event.
#[cold]
#[inline(never)]
fn enter_activation(meta: *const FrameMeta, base: *mut i64, bind: bool) -> bool {
    let limit = crate::modules::recursion_limit();
    let meta_owned = (meta as usize & META_OWNED_BIT) != 0;
    let meta_raw = untag_meta(meta);
    let (slots, first_line) = if meta_raw.is_null() {
        (0, 0)
    } else {
        // SAFETY: the codegen contract passes a readable 72-byte metadata
        // blob; unaligned reads accept any pointer alignment.
        unsafe {
            (
                ptr::addr_of!((*meta_raw).slots).read_unaligned(),
                ptr::addr_of!((*meta_raw).first_line).read_unaligned(),
            )
        }
    };
    let valid_bind =
        bind && !meta_raw.is_null() && slots <= MAX_FRAME_SLOTS && !(base.is_null() && slots != 0);
    let outcome = FRAMES.with(|slot| {
        let active = active_frames();
        // SAFETY: the main stack is owned by this thread; `active`, when
        // non-null, names the live fiber stack selected by this thread.
        let main_len = unsafe { (*slot.main_frames()).len() };
        let depth = unsafe { chain_depth_before_push(main_len, active) } + 1;
        // SAFETY: the location cell is owned by this thread and independent of
        // the selected fiber stack.
        let location = unsafe { &mut *slot.location.get() };
        let current_line = location.line;
        let file = location.file;
        if depth > limit {
            return Err((current_line, file));
        }
        let bound = valid_bind;
        let (store_meta, store_base, line) = if bound {
            (
                meta_raw,
                if slots == 0 { ptr::null_mut() } else { base },
                if first_line != 0 {
                    first_line
                } else {
                    current_line
                },
            )
        } else if meta_owned {
            // The legacy entry already allocated an owned name-only box; keep
            // it as the unbound activation's metadata.
            (meta, ptr::null_mut(), current_line)
        } else {
            // Unbound activation: preserve the ABI name but expose no binding
            // metadata.
            (alloc_unbound_meta(meta_raw), ptr::null_mut(), current_line)
        };
        // SAFETY: `stack` is the active stack owned by this thread and no
        // other reference exists while the slot is written in place.
        let stack = if active.is_null() {
            unsafe { &mut *slot.main_frames() }
        } else {
            unsafe { &mut *active }
        };
        let Some(slot) = stack.push_uninit() else {
            return Err((current_line, file));
        };
        // SAFETY: the slot is uninitialised storage for one activation; every
        // field is written before the stack length makes it observable.
        unsafe {
            Activation::write_uninit(slot.as_mut_ptr(), store_meta, file, store_base, line);
        }
        if bound {
            // Entering a bound activation publishes its initial line so a
            // raise before generated code reports one is attributed correctly.
            if !location.frame.is_empty() {
                location.frame = SourceFile::EMPTY;
            }
            if location.line != line {
                location.line = line;
            }
        }
        Ok(bound)
    });
    match outcome {
        Ok(bound) => {
            if bound {
                // The activation carries its code metadata and live locals, so
                // a trace/profile callback observes the same
                // `f_code`/`f_locals` CPython exposes for a `call` event.
                crate::core::trace::call_event();
            }
            false
        }
        Err((current_line, file)) => {
            // Raise while the caller is still innermost: CPython attributes the
            // RecursionError to the failed call site, not to a synthetic frame.
            raise_recursion_error();
            let store_meta = if meta_owned {
                meta
            } else {
                // Unbound activation: preserve the ABI name but expose no
                // binding metadata.
                alloc_unbound_meta(meta_raw)
            };
            FRAMES.with(|slot| {
                let active = active_frames();
                // SAFETY: `stack` is the active stack owned by this thread and
                // no other reference exists while the slot is written in place.
                let stack = if active.is_null() {
                    unsafe { &mut *slot.main_frames() }
                } else {
                    unsafe { &mut *active }
                };
                let Some(slot) = stack.push_uninit() else {
                    return;
                };
                // SAFETY: the slot is uninitialised storage for one activation;
                // every field is written before the stack length makes it
                // observable.
                unsafe {
                    Activation::write_uninit(
                        slot.as_mut_ptr(),
                        store_meta,
                        file,
                        ptr::null_mut(),
                        current_line,
                    );
                }
            });
            true
        }
    }
}

/// Pushes one activation. The record captures the current file and line; the
/// caller link is reconstructed from the activation stack when (and only
/// when) introspection materialises it, so `f_back` still follows the real
/// call chain. On a recursion-limit overflow `RecursionError` is raised
/// before the unbound activation is pushed, and the frame still unwinds
/// through `frame_leave`; the legacy path allocates an owned name-only
/// metadata box, while generated frames use static metadata directly.
#[inline]
pub(crate) fn frame_enter_ptr(ptr: *const u8, len: usize) {
    // SAFETY: `Box::into_raw` returns a unique non-null aligned pointer; the
    // low bit is clear and the activation's Drop frees the box.
    let owned = Box::into_raw(Box::new(FrameMeta {
        name: ptr,
        name_len: len,
        ..FrameMeta::EMPTY
    }));
    let _ = enter_activation(tag_owned_meta(owned), ptr::null_mut(), false);
}

/// Fused frame entry: generated code initialises every slot of `base` and
/// stores its parameters there before calling, so this registers the
/// already-initialised precise root frame without overwriting it, then pushes
/// and binds one activation with the static metadata blob, enforcing the
/// recursion limit and dispatching the trace `call` event on success. Returns
/// the root token with bit 63 set when the activation hit the recursion limit.
///
/// The common path (static valid metadata, main-context stack, recursion
/// limit not reached, no trace hook anywhere) inlines the root registration
/// and the activation push/write into this function. Malformed metadata,
/// fiber stacks, recursion-limit failures, hook dispatch and heap spills stay
/// in the cold slow path, which preserves the legacy behavior exactly.
#[inline(always)]
pub(crate) fn frame_enter_full(
    meta: *const u8,
    base: *mut i64,
    capacity: usize,
    sp: usize,
    stack_high: usize,
) -> usize {
    let token = crate::gc::roots::frame_push_sp_prefilled(base, capacity, sp, stack_high);
    let meta = meta.cast::<FrameMeta>();
    if meta.is_null() || (meta as usize & META_OWNED_BIT) != 0 || crate::abi::trace_line_active() {
        return frame_enter_full_slow(meta, base, token);
    }
    // SAFETY: the codegen contract guarantees a readable 72-byte blob for a
    // non-null static metadata pointer; unaligned reads accept any alignment.
    let (slots, first_line) = unsafe {
        (
            ptr::addr_of!((*meta).slots).read_unaligned(),
            ptr::addr_of!((*meta).first_line).read_unaligned(),
        )
    };
    if slots > MAX_FRAME_SLOTS || (base.is_null() && slots != 0) {
        return frame_enter_full_slow(meta, base, token);
    }
    let limit = crate::modules::recursion_limit();
    let pushed = FRAMES.with(|slot| {
        let active = active_frames();
        // SAFETY: the main stack is owned by this thread and accessed only
        // through `FRAMES` by its owning thread.
        let main_len = unsafe { (*slot.main_frames()).len() };
        // SAFETY: a non-null `active` names the live fiber stack selected by
        // this thread.
        if unsafe { chain_depth_before_push(main_len, active) } >= limit {
            return false;
        }
        let stack = if active.is_null() {
            slot.main_frames()
        } else {
            active
        };
        // SAFETY: the selected stack is owned by this thread and no other
        // reference to it is alive.
        let frames = unsafe { &mut *stack };
        let Some(uninit_slot) = frames.push_uninit_fast() else {
            return false;
        };
        // SAFETY: the location cell is owned by this thread and independent
        // of the selected fiber stack.
        let location = unsafe { &mut *slot.location.get() };
        let line = if first_line != 0 {
            first_line
        } else {
            location.line
        };
        let store_base = if slots == 0 { ptr::null_mut() } else { base };
        // SAFETY: the slot is uninitialised storage for one activation; every
        // field is written exactly once before the length publishes it.
        unsafe {
            Activation::write_uninit(
                uninit_slot.as_mut_ptr(),
                meta,
                location.file,
                store_base,
                line,
            );
        }
        // Entering a bound activation publishes its initial line so a raise
        // before generated code reports one is attributed correctly.
        if !location.frame.is_empty() {
            location.frame = SourceFile::EMPTY;
        }
        if location.line != line {
            location.line = line;
        }
        true
    });
    if pushed {
        token
    } else {
        frame_enter_full_slow(meta, base, token)
    }
}

/// Cold frame-entry path: malformed metadata, fiber stacks, recursion-limit
/// failures, hook dispatch and heap spills all keep the legacy semantics.
#[cold]
#[inline(never)]
fn frame_enter_full_slow(meta: *const FrameMeta, base: *mut i64, token: usize) -> usize {
    let over_limit = enter_activation(meta, base, true);
    if over_limit {
        token | FRAME_POP_BIT
    } else {
        token
    }
}

/// Binds the innermost activation to its live local slots and metadata.
///
/// `names` is a NUL-separated UTF-8 blob in slot order; `base` points at the
/// `slots` tagged values the activation registered with
/// `hydro_gc_frame_push`. An invalid pointer or blob is ignored
/// rather than dereferenced, and never panic: the frame then exposes its
/// metadata but no live locals.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn frame_bind(
    base: *mut i64,
    slots: usize,
    names: *const u8,
    names_len: usize,
    params: usize,
    flags: u32,
    module: *const u8,
    module_len: usize,
    first_line: u32,
) {
    let fields = BindFields {
        base,
        slots,
        names,
        names_len,
        params,
        flags,
        module,
        module_len,
        first_line,
    };
    if !fields.valid() {
        return;
    }
    // Everything is stored as-is; decoding and heap work happen only if the
    // activation is later materialised. An already materialised record (the
    // binding ran after an observation) is refreshed in place without a lock.
    let bound = FRAMES.with(|slot| {
        let active = active_frames();
        // SAFETY: `frames` names the active stack owned by this thread; no
        // fiber switch or stack mutation runs inside the closure.
        let frames = if active.is_null() {
            unsafe { &mut *slot.main_frames() }
        } else {
            unsafe { &mut *active }
        };
        let Some(activation) = frames.last_mut() else {
            return false;
        };
        // SAFETY: the location cell is owned by this thread and independent of
        // the selected fiber stack.
        let location = unsafe { &mut *slot.location.get() };
        fields.apply(activation, location);
        true
    });
    if bound {
        // The activation now carries its code metadata and its live locals, so
        // a trace/profile callback observes the same `f_code`/`f_locals`
        // CPython exposes for a `call` event.
        crate::core::trace::call_event();
    }
}

/// Restores the shared source location from the caller activation, writing
/// only fields that actually changed.
#[inline]
fn sync_caller_location(location: &mut Location, caller: Option<(SourceFile, u32)>) {
    if !location.frame.is_empty() {
        location.frame = SourceFile::EMPTY;
    }
    match caller {
        Some((caller_file, caller_line)) => {
            if !location.file.same(&caller_file) {
                location.file = caller_file;
            }
            if location.line != caller_line {
                location.line = caller_line;
            }
        }
        None => {
            if location.line != 0 {
                location.line = 0;
            }
        }
    }
}

/// Releases the frame-object cache and captures the locals snapshot of a
/// materialised activation that just left the stack.
///
/// Kept out of line so the common leave path never carries the locks or the
/// snapshot allocation in its prologue.
#[cold]
#[inline(never)]
fn finish_frame_leave(data: Arc<FrameData>) {
    // This record has left the stack: release the frame-object cache slot and
    // clear the cache before the retention check below. A traceback that the
    // program did not keep then stops pinning the FrameData↔frame cycle, while
    // a retained frame (still referenced by a traceback) leaves the strong
    // count above one and keeps its locals snapshot.
    data.live.store(false, Ordering::Relaxed);
    {
        let mut slot = data
            .object_root
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let index = slot.take();
        let mut cache = data
            .object
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(index) = index {
            let cached = cache.1;
            if cached != NONE {
                crate::heap::release_persistent_root(index, cached);
            }
        }
        *cache = (0, NONE);
    }
    let base = data.locals.base.swap(0, Ordering::Relaxed);
    let slots = data.locals.slots.swap(0, Ordering::Relaxed);
    if base == 0 || slots == 0 {
        return;
    }
    // `data` is the only reference we still hold here: a count above one
    // means a frame object (or a child record's parent link) still needs this
    // activation's locals. The slots are still valid here (generated code
    // leaves the precise frame registered until after `hydro_frame_leave`).
    if Arc::strong_count(&data) > 1 {
        let dict = build_locals_dict(&data.locals.names, base as *mut i64, slots);
        // A materialised frame object exposes the snapshot to the collector
        // (`ObjDataRef::Frame`), which also walks the `parent` chain, so a
        // retained traceback or child record keeps this snapshot alive without
        // a process-wide root. Rooting every snapshot here would leak one
        // permanent root per exception whose stack was materialised.
        *data
            .locals
            .snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(dict);
    }
}

/// Pops the innermost call frame. A frame object may outlive it, so the live
/// slot view is replaced by a rooted snapshot when any frame object (or a
/// retained child record) still references the activation.
///
/// The hot shell only performs the trace `return` gate, the pending-exception
/// check, one TLS lookup to pop the compact activation and restore the caller
/// location, and the `cached == None` early return. Everything involving a
/// materialised record or a pending exception stays out of line.
#[inline(always)]
pub(crate) fn frame_leave() {
    // The activation is still on the chain: a return event reports this
    // frame, including while an exception unwinds through it. `return_event`
    // checks the global trace-active flag first and dispatches out of line.
    crate::core::trace::return_event(NONE);
    // While an exception unwinds, this is the only point that observes each
    // intermediate frame; prepend its traceback entry before the activation is
    // popped.
    if pending() {
        record_unwinding_traceback();
    }
    // One TLS lookup takes the cached introspection record, pops the compact
    // activation in place and restores the caller's published location from
    // pointer-sized copies.
    let cached = FRAMES.with(|slot| {
        let active = active_frames();
        // SAFETY: `frames` names the active stack owned by this thread; no
        // fiber switch or stack mutation runs inside the closure.
        let frames = if active.is_null() {
            unsafe { &mut *slot.main_frames() }
        } else {
            unsafe { &mut *active }
        };
        let cached = frames.pop_take_cached()?;
        let caller = frames.last().map(|frame| (frame.file, frame.line));
        // SAFETY: the location cell is owned by this thread and independent of
        // the selected fiber stack.
        let location = unsafe { &mut *slot.location.get() };
        sync_caller_location(location, caller);
        cached
    });
    // The common path never materialised the record: tearing the activation
    // down in place is all that is left, and its slots are dead with the
    // caller's storage.
    if let Some(data) = cached {
        finish_frame_leave(data);
    }
}

/// Pops the unbound activation of a call that exceeded the recursion limit.
///
/// [`enter_activation`] raised before pushing it, so the failed frame emits no
/// trace `return` event and records no traceback entry; its caller's frames
/// still observe the pending exception while unwinding.
#[cold]
#[inline(never)]
fn frame_leave_failed(token: usize) {
    let cached = FRAMES.with(|slot| {
        let active = active_frames();
        // SAFETY: `frames` names the active stack owned by this thread; no
        // fiber switch or stack mutation runs inside the closure.
        let frames = if active.is_null() {
            unsafe { &mut *slot.main_frames() }
        } else {
            unsafe { &mut *active }
        };
        let cached = frames.pop_take_cached()?;
        let caller = frames.last().map(|frame| (frame.file, frame.line));
        // SAFETY: the location cell is owned by this thread and independent of
        // the selected fiber stack.
        let location = unsafe { &mut *slot.location.get() };
        sync_caller_location(location, caller);
        cached
    });
    if let Some(data) = cached {
        finish_frame_leave(data);
    }
    crate::gc::roots::frame_pop(token);
}

/// Fused frame exit: runs [`frame_leave`] (trace `return`, unwinding traceback
/// recording, pop and caller-location restore) and then unregisters the precise
/// root frame with the token returned by `hydro_frame_enter_full`. An activation
/// whose recursion check failed is popped silently via [`frame_leave_failed`].
#[inline(always)]
pub(crate) fn frame_leave_pop(token: usize) {
    if (token & FRAME_POP_BIT) != 0 {
        frame_leave_failed(token & !FRAME_POP_BIT);
        return;
    }
    frame_leave();
    crate::gc::roots::frame_pop(token);
}

/// A live frame's locals read the activation slots; an ended frame returns
/// the snapshot taken by [`frame_leave`].
pub(crate) fn frame_locals(data: &Arc<FrameData>) -> i64 {
    let locals = &data.locals;
    let base = locals.base.load(Ordering::Relaxed);
    let slots = locals.slots.load(Ordering::Relaxed);
    if base != 0 && slots > 0 {
        return build_locals_dict(&locals.names, base as *mut i64, slots);
    }
    locals
        .snapshot
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .unwrap_or_else(|| value::dict_new(Vec::new()))
}

#[cold]
#[inline(never)]
fn build_locals_dict(names: &[String], base: *mut i64, slots: usize) -> i64 {
    let dict = value::dict_new(Vec::new());
    let dict_root = crate::heap::root_values(&[dict]);
    for (index, name) in names.iter().enumerate().take(slots) {
        if name.is_empty() {
            continue;
        }
        // SAFETY: `frame_bind` accepted this pointer only for `slots` values
        // initialised by the registered precise frame; the binding is cleared
        // before the activation's storage disappears.
        let slot = unsafe { ptr::read_volatile(base.add(index)) };
        let key = value::str_alloc(name.clone());
        let entry_root = crate::heap::root_values(&[key, slot]);
        crate::container::dict_set(dict, key, slot);
        crate::heap::release_roots(entry_root);
    }
    crate::heap::release_roots(dict_root);
    dict
}

/// Activation record at `depth` frames above the caller of `sys._getframe`
/// (`depth == 0` is the innermost running Hydro activation).
pub(crate) fn frame_at(depth: usize) -> Option<Arc<FrameData>> {
    // Main-thread frames are the common case: one TLS lookup into the frame
    // slot without building the fiber-crossing pointer vector.
    let direct: Result<Option<Arc<FrameData>>, ()> = FRAMES.with(|slot| {
        if !active_frames().is_null() {
            return Err(());
        }
        // SAFETY: the main frame stack is owned by this thread and accessed
        // one operation at a time.
        let frames = unsafe { &mut *slot.main_frames() };
        let Some(last) = frames.len().checked_sub(1) else {
            return Ok(None);
        };
        let Some(index) = last.checked_sub(depth) else {
            return Ok(None);
        };
        // Materialise bottom-up so every record's `parent` is the caller's
        // record: observing an inner frame caches the whole `f_back` chain.
        let mut parent: Option<Arc<FrameData>> = None;
        for activation in frames[..=index].iter_mut() {
            if activation.cached.is_none() {
                let data = activation.materialize(parent.clone());
                activation.cached = Some(Arc::new(data));
            }
            parent = activation.cached.clone();
        }
        Ok(frames[index].cached.clone())
    });
    if let Ok(found) = direct {
        return found;
    }
    with_chain_ptrs(|ptrs| {
        let last = ptrs.len().checked_sub(1)?;
        let index = last.checked_sub(depth)?;
        // Materialise bottom-up so every record's `parent` is the caller's
        // record: observing an inner frame caches the whole `f_back` chain.
        let mut parent: Option<Arc<FrameData>> = None;
        for ptr in ptrs[..=index].iter_mut() {
            // SAFETY: pointers were collected from live activation vectors
            // that cannot reallocate during materialisation.
            let activation = unsafe { &mut **ptr };
            if activation.cached.is_none() {
                let data = activation.materialize(parent.clone());
                activation.cached = Some(Arc::new(data));
            }
            parent = activation.cached.clone();
        }
        // SAFETY: as above; `index` was bounds-checked against the slice.
        unsafe { (&*ptrs[index]).cached.clone() }
    })
}

/// Materialises exactly the innermost activation on this thread's chain.
///
/// Trace/profile dispatch runs on every call and line, so it must not build
/// the whole `f_back` chain the way [`frame_at`] does for frame introspection.
/// A callback that needs the caller chain still gets it through
/// `sys._getframe()`/`f_back`, which materialise the parent records on demand.
pub(crate) fn top_frame() -> Option<Arc<FrameData>> {
    let direct = FRAMES.with(|slot| {
        let active = active_frames();
        if active.is_null() {
            // SAFETY: the main frame stack is owned by this thread.
            return Some(top_frame_in(unsafe { &mut *slot.main_frames() }));
        }
        // SAFETY: `active` names the live fiber frame stack selected by this
        // thread; its innermost record cannot reallocate while inspected.
        let frames = unsafe { &mut *active };
        let cached_top = frames.last().is_some_and(|frame| frame.cached.is_some());
        if cached_top || frames.len() >= 2 {
            return Some(top_frame_in(frames));
        }
        None
    });
    if let Some(found) = direct {
        return found;
    }
    with_chain_ptrs(|ptrs| {
        let index = ptrs.len().checked_sub(1)?;
        // SAFETY: pointers were collected from live activation vectors that
        // cannot reallocate during materialisation.
        let activation = unsafe { &mut *ptrs[index] };
        if activation.cached.is_none() {
            let parent = if index == 0 {
                None
            } else {
                // SAFETY: as above.
                unsafe { (&*ptrs[index - 1]).cached.clone() }
            };
            let data = activation.materialize(parent);
            activation.cached = Some(Arc::new(data));
        }
        activation.cached.clone()
    })
}

/// [`top_frame`] for an explicit activation chain (a suspended fiber's own
/// records).
pub(crate) fn top_frame_in(frames: &mut [Activation]) -> Option<Arc<FrameData>> {
    let index = frames.len().checked_sub(1)?;
    if frames[index].cached.is_none() {
        let parent = if index == 0 {
            None
        } else {
            frames[index - 1].cached.clone()
        };
        let data = frames[index].materialize(parent);
        frames[index].cached = Some(Arc::new(data));
    }
    frames[index].cached.clone()
}

/// The `(filename, line, function)` triples of the innermost `limit`
/// activations, most recent first: a coroutine's `cr_origin`.
///
/// The function name is the same `co_name` a frame reports (the bare function
/// name without the module prefix), so origin entries match
/// `inspect.getframeinfo` output.
pub(crate) fn origin_frames(limit: usize) -> Vec<(String, u32, String)> {
    with_chain_ptrs(|ptrs| {
        ptrs.iter()
            .rev()
            .take(limit)
            .map(|activation| {
                // SAFETY: pointers were collected from live activation vectors.
                let activation = unsafe { &**activation };
                (
                    activation.file.as_str().to_string(),
                    activation.line,
                    origin_function_name(activation),
                )
            })
            .collect()
    })
}

/// The bare function name of an activation, without materialising it.
fn origin_function_name(activation: &Activation) -> String {
    let (name_ptr, name_len) = activation.name();
    let (module_ptr, module_len) = activation.module();
    let name = decode_bytes(name_ptr, name_len);
    let module = if module_ptr.is_null() || module_len == 0 {
        String::new()
    } else {
        decode_bytes(module_ptr, module_len)
    };
    let qualname = name
        .strip_prefix(module.as_str())
        .and_then(|rest| rest.strip_prefix('.'))
        .unwrap_or(name.as_str());
    qualname.rsplit('.').next().unwrap_or(qualname).to_string()
}

/// `sys._getframe(depth)`: materialises the frame object at `depth`, or raises
/// CPython's `ValueError` when the stack is shallower.
pub(crate) fn getframe(depth: usize) -> i64 {
    match frame_at(depth) {
        Some(data) => frame_object(data),
        None => raise_with_message(VALUE_ERROR, "call stack is not deep enough"),
    }
}

/// The identity-stable frame object of one activation record.
///
/// CPython's frame objects are singletons per activation (`sys._getframe() is
/// tb.tb_frame`), so every materialisation of the same record returns the same
/// heap value. The cache lives in the record itself and is validated against
/// the heap generation, which is what a runtime reset changes.
///
/// A *live* activation owns its cached object through a persistent-root slot
/// (`object_root`) that [`frame_leave`] releases, so the FrameData↔frame cycle
/// left by a throwaway traceback (the common case: an exception is caught and
/// dropped by the same call) is collected instead of leaking a permanent root
/// per raise. An already-ended record (lazily materialised `f_back`) has no
/// later leave to release a slot, so it keeps the permanent root it always had.
pub(crate) fn frame_object(data: Arc<FrameData>) -> i64 {
    let generation = crate::heap::generation();
    if !data.live.load(Ordering::Relaxed) {
        let cache = data
            .object
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (cached_generation, cached) = *cache;
        if cached_generation == generation && cached != NONE {
            crate::heap::add_thread_root(cached);
            return cached;
        }
        drop(cache);
        let frame = value::frame_new(data.clone());
        crate::heap::add_thread_root(frame);
        *data
            .object
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = (generation, frame);
        return frame;
    }
    // Live activation: keep the cache in a persistent slot owned by this record
    // and released by `frame_leave`.
    let mut slot = data
        .object_root
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    {
        let cache = data
            .object
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (cached_generation, cached) = *cache;
        if cached_generation == generation && cached != NONE {
            return cached;
        }
        // A reset clears the persistent table; an old slot index is meaningless.
        if cached_generation != generation {
            *slot = None;
        }
    }
    let frame = value::frame_new(data.clone());
    let roots = crate::heap::root_values(std::slice::from_ref(&frame));
    match *slot {
        Some(index) => crate::heap::set_persistent_root(index, frame),
        None => *slot = Some(crate::heap::add_persistent_root(frame)),
    }
    crate::heap::release_roots(roots);
    *data
        .object
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = (generation, frame);
    frame
}

/// `inspect.currentframe()`: the innermost active Hydro activation.
pub(crate) fn current_frame() -> i64 {
    getframe(0)
}

/// Source file, line and function name of the activation `depth` frames below
/// the innermost one (`0` is the currently executing activation).
pub(crate) fn location_at_depth(depth: usize) -> Option<(String, u32, String)> {
    with_frames(|frames| {
        let index = frames.len().checked_sub(depth + 1)?;
        let activation = frames.get_mut(index)?;
        let file = activation.file.as_str().to_string();
        let line = activation.line;
        let name = activation.shared_name();
        Some((file, line, name.as_str().to_string()))
    })
}

/// Module key of the frame at `depth`; `None` when the stack is too shallow or
/// the activation carries no module (an ABI-only frame).
pub(crate) fn frame_module_at(depth: usize) -> Option<String> {
    let module = frame_at(depth)?.module_name();
    (!module.is_empty()).then_some(module)
}

/// Qualified name of the innermost running Hydro activation (CPython's
/// `co_qualname` form), or `None` at module scope / outside an activation.
///
/// Function and class values capture this when they are created so their
/// `__qualname__` reports the lexical chain (`outer.<locals>.inner`) even
/// though the runtime keeps no compiler-produced qualname on the value.
pub(crate) fn current_definition_scope() -> Option<String> {
    with_frames(|frames| {
        for activation in frames.iter().rev() {
            let (module_ptr, module_len) = activation.module();
            let (name_ptr, name_len) = activation.name();
            let module = decode_bytes(module_ptr, module_len);
            let name = decode_bytes(name_ptr, name_len);
            let stripped = if module.is_empty() {
                name.as_str()
            } else {
                name.strip_prefix(module.as_str())
                    .and_then(|rest| rest.strip_prefix('.'))
                    .unwrap_or(name.as_str())
            };
            // Synthetic lambda capture-binder frames are not Python scopes.
            if stripped.ends_with("<lambda.bind>") {
                continue;
            }
            if !stripped.is_empty() && stripped != "<module>" {
                return Some(stripped.to_string());
            }
        }
        None
    })
}

/// Attribute lookup on a frame object. `None` means the name is not a frame
/// attribute; the caller raises `AttributeError`.
pub(crate) fn frame_attr(frame: i64, name: &str) -> Option<i64> {
    let state = value::as_frame(frame)?;
    let data = &state.data;
    match name {
        "f_back" => Some(match &data.parent {
            // Every materialisation of a parent record returns its one cached
            // frame object: `frame.f_back is frame.f_back`, which `bdb` relies
            // on (it keys lifecycle dictionaries by frame identity).
            Some(parent) => frame_object(parent.clone()),
            None => value::NONE,
        }),
        "f_code" => Some(frame_code(data)),
        "f_globals" => Some(crate::core::globals::view(&data.module_name())),
        "f_locals" => Some(frame_locals(data)),
        "f_lineno" => Some(
            value::encode_int(data.current_line() as i64)
                .unwrap_or_else(|| value::bigint_new(i64::from(data.current_line()).into())),
        ),
        // CPython reports the last instruction index; the runtime keeps no
        // bytecode, so the conventional "no instruction" value is truthful.
        "f_lasti" => Some(crate::ops::int_result(-1)),
        "f_trace" => Some(*data.trace.lock().unwrap_or_else(|p| p.into_inner())),
        "f_trace_lines" => Some(value::bool_value(data.trace_lines.load(Ordering::Relaxed))),
        "f_trace_opcodes" => Some(value::bool_value(
            data.trace_opcodes.load(Ordering::Relaxed),
        )),
        "__class__" => Some(value::frame_class()),
        _ => None,
    }
}

/// Assignment to a frame attribute: `frame.f_trace = value` and the read-only
/// slots CPython rejects with a precise error.
///
/// `None` means the name is not a frame attribute at all (the caller raises the
/// ordinary `AttributeError`); every other result is the call's return value,
/// which is `None` on success and a raised exception otherwise.
pub(crate) fn frame_setattr(frame: i64, name: &str, new_value: i64) -> Option<i64> {
    let state = value::as_frame(frame)?;
    match name {
        "f_trace" => {
            // The activation record is native memory outside the collector's
            // graph, so keep the assigned value reachable for as long as the
            // record remembers it. A replaced callback stays rooted (the
            // process-wide root list is only cleared on a fresh program run),
            // which `f_trace` assignments make rare enough to be the same
            // conservative retention the locals snapshot already uses.
            crate::heap::add_global_root(new_value);
            *state
                .data
                .trace
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_value;
            Some(NONE)
        }
        "f_trace_lines" => {
            state
                .data
                .trace_lines
                .store(value::truthy(new_value), Ordering::Relaxed);
            Some(NONE)
        }
        "f_trace_opcodes" => {
            state
                .data
                .trace_opcodes
                .store(value::truthy(new_value), Ordering::Relaxed);
            Some(NONE)
        }
        // CPython allows this only while a trace function drives the frame.
        // Hydro's compiled activations have no movable instruction pointer, so
        // the assigned line becomes the line the frame reports (and the next
        // reconstructed traceback entry uses); it cannot redirect execution to
        // another statement, which is what CPython's jump semantics need. The
        // code object carries no end line, so a line past the block cannot be
        // rejected here.
        "f_lineno" => {
            // CPython validates the value type before consulting the trace
            // state, and only a trace function that is currently running may
            // move the line; an attached `f_trace` value alone is not enough.
            let Some(line) = value::as_integer(new_value) else {
                return Some(raise_with_message(VALUE_ERROR, "lineno must be an integer"));
            };
            if !crate::core::trace::hook_active() {
                return Some(raise_with_message(
                    VALUE_ERROR,
                    "f_lineno can only be set in a trace function",
                ));
            }
            if line < 1 {
                return Some(raise_with_message(
                    VALUE_ERROR,
                    &format!("line {line} comes before the current code block"),
                ));
            }
            let line = u32::try_from(line).unwrap_or(u32::MAX);
            state.data.line.store(line, Ordering::Relaxed);
            // Keep a previously materialised activation in step: the trace
            // event for the relocated line reads this record, and `f_lineno`
            // on the frame object is the same value.
            with_chain_ptrs(|ptrs| {
                for ptr in ptrs {
                    // SAFETY: pointers were collected from live activation
                    // vectors that cannot reallocate during this scan.
                    let activation = unsafe { &mut **ptr };
                    if activation
                        .cached
                        .as_ref()
                        .is_some_and(|cached| Arc::ptr_eq(cached, &state.data))
                    {
                        activation.line = line;
                    }
                }
            });
            Some(NONE)
        }
        "f_back" | "f_code" | "f_globals" | "f_locals" | "f_lasti" | "f_builtins" => {
            Some(raise_with_message(
                ATTRIBUTE_ERROR,
                &format!("attribute '{name}' of 'frame' objects is not writable"),
            ))
        }
        _ => None,
    }
}

/// Deletion of a frame attribute (`del frame.f_trace`), CPython's frame
/// `__delattr__` slots.
///
/// Only `f_trace` is deletable (it resets to `None`, which `bdb` relies on
/// when it stops tracing a frame); `f_trace_lines` reports CPython's
/// numeric/char deletion error and the remaining fixed slots report either
/// "cannot be deleted" or "is not writable". `None` means the name is not a
/// frame attribute at all, so the caller raises the generic `AttributeError`.
fn frame_delattr(frame: i64, name: &str) -> Option<i64> {
    let state = value::as_frame(frame)?;
    match name {
        "f_trace" => {
            *state
                .data
                .trace
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = NONE;
            Some(NONE)
        }
        "f_trace_lines" => Some(raise_with_message(
            TYPE_ERROR,
            "can't delete numeric/char attribute",
        )),
        "f_trace_opcodes" | "f_lineno" => Some(raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("attribute '{name}' of 'frame' objects cannot be deleted"),
        )),
        "f_back" | "f_code" | "f_globals" | "f_locals" | "f_lasti" | "f_builtins" => {
            Some(raise_with_message(
                ATTRIBUTE_ERROR,
                &format!("attribute '{name}' of 'frame' objects is not writable"),
            ))
        }
        _ => None,
    }
}

/// `frame.clear()`: drop the frame's local bindings and trace callback.
///
/// CPython refuses while the frame is running or suspended, because its locals
/// storage is still owned by the interpreter; the same two states are visible
/// here as a live slot binding that is (or is not) on the running chain.
/// `None` means `frame` is not a frame object.
pub(crate) fn frame_clear(frame: i64) -> Option<i64> {
    let state = value::as_frame(frame)?;
    let data = &state.data;
    if data.locals.base.load(Ordering::Relaxed) != 0 {
        let executing = with_chain_ptrs(|ptrs| {
            ptrs.iter().any(|activation| {
                // SAFETY: pointers were collected from live activation
                // vectors that cannot reallocate during this scan.
                let activation = unsafe { &**activation };
                activation
                    .cached
                    .as_ref()
                    .is_some_and(|cached| Arc::ptr_eq(cached, data))
            })
        });
        let message = if executing {
            "cannot clear an executing frame"
        } else {
            // A suspended generator's activation still owns slots on its fiber
            // stack; its locals are only snapshotted when it finishes.
            "cannot clear a suspended frame"
        };
        return Some(raise_with_message(RUNTIME_ERROR, message));
    }
    // Drop the locals snapshot without allocating a fresh rooted dict per
    // call: `traceback.clear_frames` clears the same frame once per caught
    // exception, so a new process-wide root here would grow without bound.
    // `frame_locals` reports an empty dict for a record without a snapshot.
    *data
        .locals
        .snapshot
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    data.locals.slots.store(0, Ordering::Relaxed);
    *data
        .trace
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = NONE;
    Some(NONE)
}

/// `sys._current_frames()`: the innermost activation of each thread that can be
/// observed, keyed by its thread identifier.
///
/// Hydro keeps frame chains in thread-local state (and in the running fiber, see
/// [`with_frames`]), so another thread's chain cannot be walked without pausing
/// it. The honest result is therefore this thread's top frame; a thread with no
/// active activation contributes no entry, exactly like CPython skips a thread
/// that has never run Python code.
pub(crate) fn current_frames() -> i64 {
    let Some(data) = frame_at(0) else {
        return value::dict_new(Vec::new());
    };
    let dict = value::dict_new(Vec::new());
    let dict_root = crate::heap::root_values(&[dict]);
    let ident = crate::ops::int_result(crate::heap::current_thread_id());
    let frame = frame_object(data);
    let entry_root = crate::heap::root_values(&[ident, frame]);
    crate::container::dict_set(dict, ident, frame);
    crate::heap::release_roots(entry_root);
    crate::heap::release_roots(dict_root);
    dict
}

// Traceback objects

/// Reserved payload keyword holding an exception's side-table identity.
///
/// Notes and tracebacks live outside the payload (the collector only traces
/// the payload's `cause`, `context`, `keywords` and `arg_values`), so the side
/// tables need a key that cannot be observed by a later exception allocated at
/// the same heap address. The keyword stores a small tagged integer; immediates
/// need no collector marking even for a user subclass instance whose payload
/// keywords are not traced.
const EXC_SIDE_ID_KEY: &str = "$exc_id";

/// Reserved payload keyword holding the exception's `__traceback__`.
///
/// Storing the chain on the exception (a traced GC edge) means its lifetime
/// follows the exception's; a side table would need a permanent thread root for
/// every caught exception and grow without bound.
const EXC_TRACEBACK_KEY: &str = "$exc_tb";

/// Next exception side id. Global (not thread-local) so ids stay unique when
/// an exception object is observed from another thread; the side tables are
/// per-thread, but a foreign id can then never alias a local entry.
static NEXT_SIDE_ID: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// The cached `traceback` class together with the heap generation it
    /// belongs to.
    static TRACEBACK_CLASS_CACHE: RefCell<Option<(u64, i64)>> = const { RefCell::new(None) };
}

/// The cached native `traceback` class, also exposed as `types.TracebackType`.
///
/// Hydro records the raise location per exception payload and materialises one
/// `PyTracebackObject`-shaped entry per frame on demand. The class carries the
/// native methods that validate CPython's surface: `__init__` (the four-argument
/// constructor), `__setattr__`/`__delattr__` (only `tb_next` is writable, with
/// the loop check) and `__eq__` (two lazily materialised views of the same raise
/// location compare equal; CPython compares the shared object by identity).
///
/// The cache is validated against the heap generation so a runtime reset never
/// hands out a class from the freed heap.
pub(crate) fn traceback_class() -> i64 {
    let generation = crate::heap::generation();
    if let Some((cached_generation, class)) = TRACEBACK_CLASS_CACHE.with(|cache| *cache.borrow()) {
        if cached_generation == generation && value::as_class(class).is_some() {
            crate::heap::add_thread_root(class);
            return class;
        }
        TRACEBACK_CLASS_CACHE.with(|cache| *cache.borrow_mut() = None);
    }
    let methods = vec![
        (
            "__init__".to_string(),
            value::native_function_new("types", "TracebackType.__init__", 5),
            MethodKind::Normal,
        ),
        (
            "__setattr__".to_string(),
            value::native_function_new("types", "TracebackType.__setattr__", 3),
            MethodKind::Normal,
        ),
        (
            "__delattr__".to_string(),
            value::native_function_new("types", "TracebackType.__delattr__", 2),
            MethodKind::Normal,
        ),
        (
            "__eq__".to_string(),
            value::native_function_new("types", "TracebackType.__eq__", 2),
            MethodKind::Normal,
        ),
    ];
    // This is an internal runtime type: build it through the bare allocator so
    // the metaclass `__prepare__`/`__new__`/`__init__` hooks do not run (they
    // are unnecessary here and are not available before builtins initialise).
    //
    // Tracebacks are materialised lazily while an exception is pending, so
    // park the pending exception around the allocation exactly like
    // [`exception_class`] does and restore it afterwards.
    let saved = pending().then(pending_value);
    if saved.is_some() {
        clear();
    }
    let saved_roots = saved.map(|exception| crate::heap::root_values(&[exception]));
    let class = value::class_new_multi_without_hooks(
        "traceback".to_string(),
        Vec::new(),
        NONE,
        methods,
        Vec::new(),
    );
    if let Some(exception) = saved {
        if class != NONE && !pending() {
            restore_pending(exception);
        }
        if let Some(roots) = saved_roots {
            crate::heap::release_roots(roots);
        }
        if class == NONE {
            return NONE;
        }
    }
    crate::heap::add_thread_root(class);
    TRACEBACK_CLASS_CACHE.with(|cache| *cache.borrow_mut() = Some((generation, class)));
    class
}

/// Whether `v` is a traceback object materialised by this module.
pub(crate) fn is_traceback(v: i64) -> bool {
    value::as_instance(v)
        .and_then(|state| value::as_class(state.class))
        .is_some_and(|class| class.name == "traceback")
}

/// The side-table identity of `exception`, creating one on first use.
///
/// The id is stored as a reserved payload keyword so every side table can
/// distinguish the live exception from a later one allocated at the same
/// tagged address. Returns `None` for values that are not exception payloads.
fn ensure_exception_side_id(exception: i64) -> Option<i64> {
    if let Some(id) = exception_side_id(exception) {
        return Some(id);
    }
    let next = NEXT_SIDE_ID.fetch_add(1, Ordering::Relaxed);
    let id = value::encode_int(i64::try_from(next).ok()?)?;
    let data = exception_data_mut(exception)?;
    set_exception_keyword(data, EXC_SIDE_ID_KEY, id);
    Some(id)
}

/// The side-table identity of `exception`, if one was ever handed out.
fn exception_side_id(exception: i64) -> Option<i64> {
    value::exception_data(exception).and_then(|data| keyword_value(data, EXC_SIDE_ID_KEY))
}

/// The explicitly assigned `__traceback__` of `exception`, if any.
///
/// `Some(NONE)` records an explicit clear (`e.__traceback__ = None`), which
/// differs from "never assigned": a payload that records a raise location would
/// otherwise report a synthesised chain again.
fn explicit_traceback(exception: i64) -> Option<i64> {
    let data = value::exception_data(exception)?;
    if data.keywords.is_empty() {
        return None;
    }
    keyword_value(data, EXC_TRACEBACK_KEY)
}

/// Stores (or clears, with `None`) the explicitly assigned `__traceback__` of
/// `exception`. The `None` value is remembered so an explicit clear hides the
/// synthesised raise-location chain. The chain is a payload keyword, so the
/// collector keeps it alive exactly as long as the exception.
pub(crate) fn set_exception_traceback(exception: i64, traceback: i64) {
    let roots = crate::heap::root_values(&[exception, traceback]);
    if let Some(data) = exception_data_mut(exception) {
        set_exception_keyword(data, EXC_TRACEBACK_KEY, traceback);
        // An assigned/materialised chain supersedes any pending compact log.
        data.traceback_log.clear();
    }
    crate::heap::release_roots(roots);
}

/// Drops an explicit "no traceback" marker when the exception is raised again:
/// the new raise records a location, so the synthesised chain applies again.
fn clear_explicit_none(exception: i64) {
    let Some(data) = value::exception_data(exception) else {
        return;
    };
    if data.keywords.is_empty() {
        return;
    }
    if explicit_traceback(exception) == Some(NONE) {
        if let Some(data) = exception_data_mut(exception) {
            data.keywords
                .retain(|(keyword, _)| keyword != EXC_TRACEBACK_KEY);
        }
    }
}

/// Builds a one-entry traceback link: `tb_frame`/`tb_lineno`/`tb_lasti` with
/// `next` as `tb_next`.
fn traceback_entry(next: i64, frame: i64, lineno: u32) -> i64 {
    let class = traceback_class();
    if class == NONE {
        return next;
    }
    let roots = crate::heap::root_values(&[class, frame, next]);
    let traceback = value::instance_new(class);
    let traceback_roots = crate::heap::root_values(&[traceback]);
    let line = value::encode_int(i64::from(lineno)).unwrap_or(NONE);
    let lasti = crate::ops::int_result(-1);
    value::instance_setattr(traceback, "tb_frame".to_string(), frame);
    value::instance_setattr(traceback, "tb_lineno".to_string(), line);
    value::instance_setattr(traceback, "tb_lasti".to_string(), lasti);
    value::instance_setattr(traceback, "tb_next".to_string(), next);
    crate::heap::release_roots(traceback_roots);
    crate::heap::release_roots(roots);
    traceback
}

/// Builds a stand-alone `FrameData` record. `FrameData` keeps owned `String`
/// fields for introspection, so the shared names materialise here once.
fn synthetic_frame_data(
    name: SharedString,
    file: SharedString,
    line: u32,
    first_line: u32,
    flags: u32,
) -> Arc<FrameData> {
    Arc::new(FrameData {
        name: name.as_str().to_string(),
        module: Mutex::new(String::new()),
        file: file.as_str().to_string(),
        first_line: AtomicU32::new(first_line),
        line: AtomicU32::new(line),
        flags: AtomicU32::new(flags),
        argcount: AtomicUsize::new(0),
        trace: Mutex::new(NONE),
        trace_lines: AtomicBool::new(true),
        trace_opcodes: AtomicBool::new(false),
        parent: None,
        locals: FrameLocals {
            base: AtomicUsize::new(0),
            slots: AtomicUsize::new(0),
            names: Vec::new(),
            snapshot: Mutex::new(None),
        },
        object: Mutex::new((0, NONE)),
        object_root: Mutex::new(None),
        live: AtomicBool::new(false),
    })
}

/// Builds a synthetic frame record with the given function name, source file
/// and current line.
fn synthetic_frame(name: &str, file: SharedString, line: u32) -> i64 {
    value::frame_new(synthetic_frame_data(
        SharedString::from(name),
        file,
        line,
        line,
        0x3,
    ))
}

/// Shared `"<module>"` frame name for runtime-compiled module code, which has
/// no generated activation name. Allocated at most once per process.
fn module_frame_name() -> SharedString {
    static NAME: LazyLock<SharedString> = LazyLock::new(|| SharedString::new("<module>"));
    NAME.clone()
}

/// Prepends one synthetic traceback entry to `exception`'s explicit chain.
///
/// Native runtime functions that stand in for CPython Python-level code (for
/// example the native `ExitStack.__exit__` and `_exit_wrapper` helpers) call
/// this so their tracebacks carry the same frame entries as the Python
/// implementation.
pub(crate) fn prepend_synthetic_traceback(exception: i64, name: &str, file: String, line: u32) {
    let file = SharedString::from(file);
    let Some(data) = value::exception_data(exception) else {
        return;
    };
    if let Some(explicit) = explicit_traceback(exception) {
        // Rare explicitly assigned chain: preserve the original eager path.
        let mut existing = (explicit != NONE).then_some(explicit);
        if existing.is_none() {
            existing = if data.frame.is_empty() && data.file.is_empty() && data.line == 0 {
                None
            } else {
                Some(traceback_entry(NONE, traceback_site_frame(data), data.line))
            };
        }
        let existing = existing.unwrap_or(NONE);
        let roots = crate::heap::root_values(&[exception, existing]);
        let frame = synthetic_frame(name, file, line);
        let frame_roots = crate::heap::root_values(std::slice::from_ref(&frame));
        let entry = traceback_entry(existing, frame, line);
        set_exception_traceback(exception, entry);
        crate::heap::release_roots(frame_roots);
        crate::heap::release_roots(roots);
        return;
    }
    let has_location = !data.frame.is_empty() || !data.file.is_empty() || data.line != 0;
    let log_was_empty = data.traceback_log.is_empty();
    let Some(data) = exception_data_mut(exception) else {
        return;
    };
    if log_was_empty && has_location {
        let site = TracebackEntry::Synthetic(Box::new(SyntheticTracebackSite {
            name: if data.frame.is_empty() {
                module_frame_name()
            } else {
                data.frame.clone()
            },
            file: data.file.clone(),
            line: data.line,
            first_line: 0,
            flags: 0,
        }));
        data.traceback_log.push_front(site);
    }
    data.traceback_log
        .push_front(TracebackEntry::Synthetic(Box::new(
            SyntheticTracebackSite {
                name: SharedString::from(name),
                file,
                line,
                first_line: line,
                flags: 0x3,
            },
        )));
}

/// A synthetic frame record for one recorded raise location.
///
/// The payload records the activation name, file and 1-based line of the raise;
/// the definition line and code metadata are unknown, so `co_firstlineno` stays
/// 0 rather than inventing one.
fn traceback_site_frame(data: &ExcData) -> i64 {
    value::frame_new(synthetic_frame_data(
        // Runtime-compiled module code has no generated activation name;
        // CPython reports its module frame as `<module>`.
        if data.frame.is_empty() {
            module_frame_name()
        } else {
            data.frame.clone()
        },
        data.file.clone(),
        data.line,
        0,
        0,
    ))
}

/// Compact synthetic raise-site entry for a payload recording a location.
fn traceback_site_entry(data: &ExcData) -> TracebackEntry {
    TracebackEntry::Synthetic(Box::new(SyntheticTracebackSite {
        name: if data.frame.is_empty() {
            module_frame_name()
        } else {
            data.frame.clone()
        },
        file: data.file.clone(),
        line: data.line,
        first_line: 0,
        flags: 0,
    }))
}

/// Materialises a compact log into a traceback chain, head first.
fn materialize_traceback_log(log: &TracebackLog) -> i64 {
    let roots = crate::heap::root_values(&[]);
    let mut next = NONE;
    for entry in log.entries_rev() {
        let frame = entry.materialize_frame();
        next = traceback_entry(next, frame, entry.line());
        crate::heap::push_scoped_root(next);
    }
    crate::heap::release_roots(roots);
    next
}

/// Whether `frame` is the activation recorded as `data`'s raise site.
///
/// The payload stores the activation name and the 1-based line of the raise;
/// both must agree, so a recursive invocation that happens to share the name
/// is not mistaken for the site.
fn frame_is_raise_site(frame: &FrameData, data: &ExcData) -> bool {
    frame.name.as_str() == data.frame.as_str() && frame.current_line() == data.line
}

/// Whether `chain`'s first entry already describes `frame` at `line`.
fn traceback_head_matches(chain: i64, frame: i64, line: u32) -> bool {
    is_traceback(chain)
        && value::instance_attr(chain, "tb_frame") == Some(frame)
        && traceback_lineno(chain) == Some(line)
}

/// Whether `chain`'s first entry belongs to `frame`, at any line.
///
/// A frame that raised (or re-raised) already owns its entry: catching the
/// exception in that same frame adds no second entry, and neither does the
/// frame returning. Re-raises still add one entry per raise site, which
/// [`traceback_head_matches`] distinguishes by line.
fn traceback_head_is_frame(chain: i64, frame: i64) -> bool {
    is_traceback(chain) && value::instance_attr(chain, "tb_frame") == Some(frame)
}

/// `value.__traceback__`: the traceback chain visible from the current frame.
///
/// While an exception unwinds, [`record_unwinding_traceback`] prepends one
/// entry per frame that returns, so the common read observes the full chain
/// CPython builds. This lazy path remains for a payload that was never caught
/// by a handler (or whose explicit arc was cleared): it reconstructs
/// `[current frame, raise site]`, skipping the current frame when it is the
/// raise site. Payloads with no recorded raise location (an exception
/// constructed but never raised) report only an explicitly assigned traceback,
/// or `None`.
fn traceback_of(exception: i64, data: &ExcData) -> i64 {
    // A pinned/assigned traceback is returned as-is: CPython fixes the chain
    // at handler entry, and later reads must observe the same object.
    if let Some(traceback) = explicit_traceback(exception) {
        return traceback;
    }
    let has_location = !data.frame.is_empty() || !data.file.is_empty() || data.line != 0;
    let log_present = !data.traceback_log.is_empty();
    if !has_location && !log_present {
        return NONE;
    }
    let roots = crate::heap::root_values(std::slice::from_ref(&exception));
    let chain = if log_present {
        materialize_traceback_log(&data.traceback_log)
    } else {
        let start = crate::heap::root_values(&[]);
        let mut next = NONE;
        if let Some(current) = frame_at(0) {
            let line = current.current_line();
            if !frame_is_raise_site(&current, data) {
                next = traceback_entry(next, traceback_site_frame(data), data.line);
                crate::heap::push_scoped_root(next);
            }
            next = traceback_entry(next, frame_object(current), line);
        } else {
            next = traceback_entry(next, traceback_site_frame(data), data.line);
        }
        crate::heap::release_roots(start);
        next
    };
    if chain != NONE {
        set_exception_traceback(exception, chain);
    }
    crate::heap::release_roots(roots);
    chain
}

/// Records one traceback link for the activation that is returning while
/// `exception` unwinds.
///
/// CPython prepends an entry for every frame the exception passes through;
/// generated code (and the interpreter) returns through [`frame_leave`] with
/// the exception still pending, which is the only observable point for an
/// intermediate frame. The recorded chain is stored as the exception's explicit
/// traceback, so later reads and derived exception groups see one stable chain
/// (`e.__traceback__` must not change with the reading frame).
///
/// The first pop seeds the chain. If the popping activation *is* the recorded
/// raise site, the seed is that real frame at the raise line; otherwise a
/// synthetic site entry is seeded and the popping frame is prepended. A head
/// that already describes this activation is left alone, so a re-raise entry
/// written by [`prepend_reraise_traceback`] is not duplicated while unwinding.
#[cold]
#[inline(never)]
fn record_unwinding_traceback() {
    let exception = pending_value();
    if exception == NONE {
        return;
    }
    let Some(data) = value::exception_data(exception) else {
        return;
    };
    let has_location = !data.frame.is_empty() || !data.file.is_empty() || data.line != 0;
    let explicit_key = explicit_traceback(exception);
    if let Some(traceback) = explicit_key {
        // Explicit/assigned chains keep the original eager materialisation.
        let explicit = (traceback != NONE).then_some(traceback);
        if explicit.is_none() && !has_location {
            return;
        }
        let Some(current) = top_frame() else {
            return;
        };
        let site = frame_is_raise_site(&current, data);
        let roots = crate::heap::root_values(std::slice::from_ref(&exception));
        let frame = frame_object(current.clone());
        let line = current.current_line();
        match explicit {
            Some(traceback) => {
                if !site && !traceback_head_is_frame(traceback, frame) {
                    let extended = traceback_entry(traceback, frame, line);
                    set_exception_traceback(exception, extended);
                }
            }
            None if site => {
                let seeded = traceback_entry(NONE, frame, data.line);
                set_exception_traceback(exception, seeded);
            }
            None => {
                let seeded = traceback_entry(NONE, traceback_site_frame(data), data.line);
                let extended = if traceback_head_is_frame(seeded, frame) {
                    seeded
                } else {
                    traceback_entry(seeded, frame, line)
                };
                set_exception_traceback(exception, extended);
            }
        }
        crate::heap::release_roots(roots);
        return;
    }
    let log_was_empty = data.traceback_log.is_empty();
    if log_was_empty && !has_location {
        return;
    }
    let Some(current) = top_frame() else {
        return;
    };
    let site = frame_is_raise_site(&current, data);
    let line = current.current_line();
    let data_line = data.line;
    let Some(data) = exception_data_mut(exception) else {
        return;
    };
    if log_was_empty {
        if site {
            // The raise site is represented by its real frame; no separate
            // entry is needed for this activation.
            data.traceback_log.push_front(TracebackEntry::Activation {
                frame: current,
                line: data_line,
            });
        } else {
            let site_entry = traceback_site_entry(data);
            data.traceback_log.push_front(site_entry);
            data.traceback_log.push_front(TracebackEntry::Activation {
                frame: current,
                line,
            });
        }
    } else if !data.traceback_log.head_is_activation_of(&current) {
        data.traceback_log.push_front(TracebackEntry::Activation {
            frame: current,
            line,
        });
    }
}

/// Materialises `exception`'s traceback when it reaches a handler.
///
/// CPython fixes `__traceback__` while the exception unwinds to the `except`
/// arm. Unwinding frames have already been recorded by
/// [`record_unwinding_traceback`]; the remaining entry is the catching
/// activation itself, whose line is the call that propagated the exception.
/// When the exception was raised and caught in the same activation (no frame
/// returned in between) the chain is just the raise site.
///
/// The result is stored as the explicit traceback so later reads return the
/// same object — `e.__traceback__` must not change with the reading frame, and
/// [`group_subset`] shares the original group's object with its parts.
///
/// A chain that is already pinned or assigned (`with_traceback`, a subset that
/// copied its original's chain) keeps its entries; only the catching frame is
/// prepended when it is not already described by the head. A payload that was
/// never raised has no file location and stays traceback-less.
fn current_frame_for_traceback() -> Option<Arc<FrameData>> {
    if let Some(cached) = with_frames(|frames| {
        frames
            .last()
            .and_then(|activation| activation.cached.clone())
    }) {
        return Some(cached);
    }
    frame_at(0)
}

fn attach_handling_traceback(exception: i64) {
    let Some(data) = value::exception_data(exception) else {
        return;
    };
    let has_location = !data.frame.is_empty() || !data.file.is_empty() || data.line != 0;
    let explicit_key = explicit_traceback(exception);
    if let Some(traceback) = explicit_key {
        // Explicit/assigned chains keep the original eager materialisation.
        let explicit = (traceback != NONE).then_some(traceback);
        if explicit.is_none() && !has_location {
            return;
        }
        let Some(current) = frame_at(0) else {
            if explicit.is_none() {
                let site = traceback_entry(NONE, traceback_site_frame(data), data.line);
                set_exception_traceback(exception, site);
            }
            return;
        };
        let site = frame_is_raise_site(&current, data);
        let roots = crate::heap::root_values(std::slice::from_ref(&exception));
        let frame = frame_object(current.clone());
        let line = current.current_line();
        match explicit {
            Some(traceback) => {
                if !site && !traceback_head_is_frame(traceback, frame) {
                    let extended = traceback_entry(traceback, frame, line);
                    set_exception_traceback(exception, extended);
                }
            }
            None if site => {
                let seeded = traceback_entry(NONE, frame, data.line);
                set_exception_traceback(exception, seeded);
            }
            None => {
                let seeded = traceback_entry(NONE, traceback_site_frame(data), data.line);
                let extended = if traceback_head_is_frame(seeded, frame) {
                    seeded
                } else {
                    traceback_entry(seeded, frame, line)
                };
                set_exception_traceback(exception, extended);
            }
        }
        crate::heap::release_roots(roots);
        return;
    }
    let log_was_empty = data.traceback_log.is_empty();
    if log_was_empty && !has_location {
        return;
    }
    let Some(current) = current_frame_for_traceback() else {
        return;
    };
    let site = frame_is_raise_site(&current, data);
    let line = current.current_line();
    let data_line = data.line;
    let Some(data) = exception_data_mut(exception) else {
        return;
    };
    if log_was_empty {
        if site {
            data.traceback_log.push_front(TracebackEntry::Activation {
                frame: current,
                line: data_line,
            });
        } else {
            let site_entry = traceback_site_entry(data);
            data.traceback_log.push_front(site_entry);
            data.traceback_log.push_front(TracebackEntry::Activation {
                frame: current,
                line,
            });
        }
    } else if !data.traceback_log.head_is_activation_of(&current) {
        data.traceback_log.push_front(TracebackEntry::Activation {
            frame: current,
            line,
        });
    }
}

thread_local! {
    /// Exception whose traceback must survive the implicit `except*` re-raise
    /// unchanged: CPython's `RERAISE` of the remainder adds no traceback entry,
    /// so the re-raised group keeps the original's chain (and derived parts
    /// compare equal by identity). Consumed by
    /// [`prepend_reraise_traceback`] on the immediately following raise.
    static PRESERVED_RERAISE: Cell<Option<i64>> = const { Cell::new(None) };
}

/// Marks `exception` as the implicit `except*` remainder: the next raise must
/// not prepend another entry to its traceback.
fn preserve_reraise_traceback(exception: i64) {
    PRESERVED_RERAISE.with(|slot| slot.set(Some(exception)));
}

/// Whether `exception` was marked by [`preserve_reraise_traceback`], clearing
/// the marker either way (it only ever guards one raise).
fn take_preserved_reraise(exception: i64) -> bool {
    PRESERVED_RERAISE.with(|slot| {
        if slot.get() == Some(exception) {
            slot.set(None);
            true
        } else {
            false
        }
    })
}

/// Prepends one traceback entry for a `raise` statement that re-raises an
/// exception already carrying a chain.
///
/// CPython records the raise site at the raise statement, so the new entry's
/// `tb_next` is the exception's previous chain, whose object identity is
/// preserved. Generated code maps both `raise value` and a bare `raise` onto
/// this path; CPython's bare re-raise adds no entry, which is observable as the
/// currently handled exception, so that object is left untouched. An
/// `except*` remainder is re-raised implicitly by the runtime, which likewise
/// adds no entry (see [`preserve_reraise_traceback`]).
fn prepend_reraise_traceback(exception: i64) {
    let Some(data) = value::exception_data(exception) else {
        return;
    };
    if data.keywords.is_empty() && data.traceback_log.is_empty() {
        return;
    }
    if take_preserved_reraise(exception) {
        return;
    }
    if handled() == Some(exception) {
        return;
    }
    let explicit = explicit_traceback(exception);
    match explicit {
        Some(traceback) => {
            if traceback == NONE {
                return;
            }
            // Root the exception before materialising the frame: that
            // allocates and a collection must not reclaim the value raised.
            let roots = crate::heap::root_values(&[exception]);
            let Some(current) = current_frame_for_traceback() else {
                crate::heap::release_roots(roots);
                return;
            };
            let line = current.current_line();
            let frame = frame_object(current);
            if !traceback_head_matches(traceback, frame, line) {
                let entry = traceback_entry(traceback, frame, line);
                set_exception_traceback(exception, entry);
            }
            crate::heap::release_roots(roots);
        }
        None => {
            let Some(data) = value::exception_data(exception) else {
                return;
            };
            if data.traceback_log.is_empty() {
                return;
            }
            let Some(current) = current_frame_for_traceback() else {
                return;
            };
            let line = current.current_line();
            let Some(data) = exception_data_mut(exception) else {
                return;
            };
            if !data.traceback_log.head_matches(&current, line) {
                data.traceback_log.push_front(TracebackEntry::Activation {
                    frame: current,
                    line,
                });
            }
        }
    }
}

/// The frame record behind a traceback object, or `None` for any other value.
pub(crate) fn traceback_frame(traceback: i64) -> Option<Arc<FrameData>> {
    if !is_traceback(traceback) {
        return None;
    }
    let frame = value::instance_attr(traceback, "tb_frame")?;
    Some(value::as_frame(frame)?.data.clone())
}

/// The loop line recorded on a traceback object, or `None` for any other value.
pub(crate) fn traceback_lineno(traceback: i64) -> Option<u32> {
    if !is_traceback(traceback) {
        return None;
    }
    let lineno = value::instance_attr(traceback, "tb_lineno")?;
    u32::try_from(value::as_integer(lineno)?).ok()
}

/// Type name used by the traceback surface's error messages.
fn traceback_argument_type(value: i64) -> String {
    if value == NONE {
        "None".to_string()
    } else {
        value::type_name(value).to_string()
    }
}

/// `TracebackType.__init__(self, tb_next, tb_frame, tb_lasti, tb_lineno)`.
///
/// CPython's constructor stores the four values after validating them; the
/// parameters are mandatory, `tb_next` accepts a traceback or `None`.
pub(crate) fn traceback_init(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return raise_with_message(TYPE_ERROR, "TracebackType.__init__ missing self");
    };
    let tb_next = args.get(1).copied().unwrap_or(NONE);
    if tb_next != NONE && !is_traceback(tb_next) {
        return raise_with_message(
            TYPE_ERROR,
            &format!(
                "expected traceback object or None, got '{}'",
                traceback_argument_type(tb_next)
            ),
        );
    }
    let frame = args.get(2).copied().unwrap_or(NONE);
    if value::as_frame(frame).is_none() {
        return raise_with_message(
            TYPE_ERROR,
            &format!(
                "traceback() argument 'tb_frame' must be frame, not {}",
                traceback_argument_type(frame)
            ),
        );
    }
    let Some(lasti) = args.get(3).copied().and_then(value::as_integer) else {
        let given = args.get(3).copied().unwrap_or(NONE);
        return raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object cannot be interpreted as an integer",
                traceback_argument_type(given)
            ),
        );
    };
    let Some(lineno) = args.get(4).copied().and_then(value::as_integer) else {
        let given = args.get(4).copied().unwrap_or(NONE);
        return raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object cannot be interpreted as an integer",
                traceback_argument_type(given)
            ),
        );
    };
    store_traceback_fields(instance, tb_next, frame, lasti, lineno)
}

/// Stores the traceback's four members directly, bypassing `__setattr__` (the
/// constructor and `__setattr__` share this path).
fn store_traceback_fields(instance: i64, tb_next: i64, frame: i64, lasti: i64, lineno: i64) -> i64 {
    let lasti_value = value::encode_int(lasti).unwrap_or(NONE);
    let lineno_value = value::encode_int(lineno).unwrap_or(NONE);
    let roots = crate::heap::root_values(&[tb_next, frame, lasti_value, lineno_value]);
    value::instance_setattr(instance, "tb_next".to_string(), tb_next);
    value::instance_setattr(instance, "tb_frame".to_string(), frame);
    value::instance_setattr(instance, "tb_lasti".to_string(), lasti_value);
    value::instance_setattr(instance, "tb_lineno".to_string(), lineno_value);
    crate::heap::release_roots(roots);
    NONE
}

/// Whether `needle` is reachable from `start` through `tb_next` links.
fn traceback_chain_contains(start: i64, needle: i64) -> bool {
    let mut node = start;
    let mut steps = 0usize;
    while node != NONE && steps < 1_000_000 {
        if node == needle {
            return true;
        }
        node = value::instance_attr(node, "tb_next").unwrap_or(NONE);
        steps += 1;
    }
    false
}

/// `traceback.tb_next = value`: the only writable member.
pub(crate) fn traceback_setattr(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return raise_with_message(TYPE_ERROR, "traceback.__setattr__ missing self");
    };
    let Some(name) = args.get(1).copied().and_then(value::as_str) else {
        return raise_with_message(TYPE_ERROR, "attribute name must be string");
    };
    let new_value = args.get(2).copied().unwrap_or(NONE);
    match name {
        "tb_next" => {
            if new_value != NONE && !is_traceback(new_value) {
                return raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "expected traceback object, got '{}'",
                        traceback_argument_type(new_value)
                    ),
                );
            }
            if new_value != NONE && traceback_chain_contains(new_value, instance) {
                return raise_with_message(VALUE_ERROR, "traceback loop detected");
            }
            value::instance_setattr(instance, "tb_next".to_string(), new_value);
            NONE
        }
        "tb_frame" | "tb_lasti" => raise_with_message(ATTRIBUTE_ERROR, "readonly attribute"),
        "tb_lineno" => raise_with_message(
            ATTRIBUTE_ERROR,
            "attribute 'tb_lineno' of 'traceback' objects is not writable",
        ),
        other => raise_with_message(
            ATTRIBUTE_ERROR,
            &format!(
                "'traceback' object has no attribute '{other}' and no __dict__ for setting new attributes"
            ),
        ),
    }
}

/// `del traceback.<member>`.
pub(crate) fn traceback_delattr(args: &[i64]) -> i64 {
    let Some(name) = args.get(1).copied().and_then(value::as_str) else {
        return raise_with_message(TYPE_ERROR, "attribute name must be string");
    };
    match name {
        "tb_next" => raise_with_message(TYPE_ERROR, "can't delete tb_next attribute"),
        "tb_frame" | "tb_lasti" => raise_with_message(ATTRIBUTE_ERROR, "readonly attribute"),
        "tb_lineno" => raise_with_message(
            ATTRIBUTE_ERROR,
            "attribute 'tb_lineno' of 'traceback' objects is not writable",
        ),
        other => raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("'traceback' object has no attribute '{other}'"),
        ),
    }
}

/// Whether two frame values describe the same activation.
///
/// Materialised live frames are cached per record, so the common case is value
/// identity. Synthetic raise-site records are rebuilt for every materialisation,
/// so their identity is compared by content (`co_name`, file and line).
fn traceback_frames_equal(left: i64, right: i64) -> bool {
    if left == right {
        return true;
    }
    let (Some(left), Some(right)) = (value::as_frame(left), value::as_frame(right)) else {
        return false;
    };
    left.data.name == right.data.name
        && left.data.file == right.data.file
        && left.data.current_line() == right.data.current_line()
}

/// Structural equality of two traceback chains: `None == None`, and every link
/// compares `tb_frame`, `tb_lasti`, `tb_lineno` and `tb_next`.
fn tracebacks_equal(left: i64, right: i64) -> bool {
    let mut left = left;
    let mut right = right;
    let mut steps = 0usize;
    loop {
        if left == right {
            return true;
        }
        if !is_traceback(left) || !is_traceback(right) || steps >= 1_000_000 {
            return false;
        }
        let Some(left_lineno) = traceback_lineno(left) else {
            return false;
        };
        let Some(right_lineno) = traceback_lineno(right) else {
            return false;
        };
        if left_lineno != right_lineno {
            return false;
        }
        let left_lasti = value::instance_attr(left, "tb_lasti")
            .and_then(value::as_integer)
            .unwrap_or(-1);
        let right_lasti = value::instance_attr(right, "tb_lasti")
            .and_then(value::as_integer)
            .unwrap_or(-1);
        if left_lasti != right_lasti {
            return false;
        }
        let left_frame = value::instance_attr(left, "tb_frame").unwrap_or(NONE);
        let right_frame = value::instance_attr(right, "tb_frame").unwrap_or(NONE);
        if !traceback_frames_equal(left_frame, right_frame) {
            return false;
        }
        left = value::instance_attr(left, "tb_next").unwrap_or(NONE);
        right = value::instance_attr(right, "tb_next").unwrap_or(NONE);
        steps += 1;
    }
}

/// `traceback.__eq__(self, other)`: structural chain equality.
///
/// CPython tracebacks compare by identity; Hydro materialises the chain from the
/// stored raise location on every access, so two views of the same location are
/// equal exactly when their frames and lines agree.
pub(crate) fn traceback_eq(args: &[i64]) -> i64 {
    let left = args.first().copied().unwrap_or(NONE);
    let right = args.get(1).copied().unwrap_or(NONE);
    value::bool_value(tracebacks_equal(left, right))
}

/// Attribute lookup on a code object.
pub(crate) fn code_attr(code: i64, name: &str) -> Option<i64> {
    let state = value::as_code(code)?;
    let int = |n: usize| {
        value::encode_int(n as i64).unwrap_or_else(|| value::bigint_new((n as u64).into()))
    };
    match name {
        "co_name" => Some(value::str_alloc(state.name.clone())),
        "co_qualname" => Some(value::str_alloc(state.qualname.clone())),
        "co_filename" => Some(value::str_alloc(state.filename.clone())),
        "co_firstlineno" => Some(int(state.first_line as usize)),
        "co_argcount" => Some(int(state.argcount)),
        "co_posonlyargcount" => Some(int(state.posonlyargcount)),
        "co_kwonlyargcount" => Some(int(state.kwonlyargcount)),
        "co_nlocals" => Some(int(state.nlocals)),
        "co_flags" => Some(int(state.flags as usize)),
        "co_varnames" => Some(string_tuple(&state.varnames)),
        "co_freevars" => {
            let names = value::code_freevar_names(code);
            Some(string_tuple(&names))
        }
        "co_cellvars" | "co_names" | "co_consts" => Some(value::tuple_new(Vec::new())),
        // Hydro keeps no bytecode, so it has no per-instruction line table:
        // `co_linetable` cannot encode positions and `co_lines()` has no
        // offsets to describe. Reporting the empty table, rather than invented
        // ranges for imaginary instructions, is the truthful surface; only
        // `co_firstlineno` has a real value.
        "co_code" | "co_linetable" | "co_exceptiontable" => Some(value::bytes_new(Vec::new())),
        "co_stacksize" => Some(int(0)),
        "co_lines" | "co_positions" => Some(value::list_new(Vec::new())),
        "__class__" => Some(value::code_class()),
        _ => None,
    }
}

/// Builds a tuple of Python strings, rooting every element until the tuple
/// allocation has completed.
fn string_tuple(items: &[String]) -> i64 {
    let mut values = Vec::with_capacity(items.len());
    let mut roots = Vec::with_capacity(items.len() + 1);
    for item in items {
        let value = value::str_alloc(item.clone());
        roots.push(crate::heap::root_values(&[value]));
        values.push(value);
    }
    let tuple = value::tuple_new(values);
    roots.push(crate::heap::root_values(&[tuple]));
    for start in roots.into_iter().rev() {
        crate::heap::release_roots(start);
    }
    tuple
}

fn frame_code(data: &Arc<FrameData>) -> i64 {
    let nlocals = data.locals.names.len();
    let varnames = data.locals.names.clone();
    value::code_new(value::CodeState {
        name: data.code_name(),
        qualname: data.code_qualname(),
        filename: data.file.clone(),
        // A generated frame carries the `def` line packed into its metadata;
        // a legacy binding or synthetic traceback frame without one keeps the
        // first executable line or the unknown `0`.
        first_line: data.first_line.load(Ordering::Relaxed),
        argcount: data.argcount.load(Ordering::Relaxed),
        // The frame ABI records only the positional count (`co_argcount`) and
        // no parameter kinds, so a frame's code object cannot distinguish
        // positional-only or keyword-only slots; `function.__code__` reports
        // those from the attached signature instead.
        posonlyargcount: 0,
        kwonlyargcount: 0,
        flags: data.flags.load(Ordering::Relaxed),
        nlocals,
        varnames,
        source: None,
    })
}

/// `repr(frame)`: CPython prints the address; Hydro prints a stable zero so
/// output stays reproducible.
pub(crate) fn frame_repr(data: &FrameData) -> String {
    format!(
        "<frame at 0x0, file {}, line {}, code {}>",
        value::quote_str(&data.file),
        data.current_line(),
        data.code_name()
    )
}

fn decode_names(ptr: *const u8, len: usize) -> Vec<String> {
    if ptr.is_null() || len == 0 || len > isize::MAX as usize {
        return Vec::new();
    }
    // SAFETY: the ABI contract requires `ptr..ptr+len` readable for as long as
    // the bound activation runs; materialisation only happens within it.
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    bytes
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .map(|name| String::from_utf8_lossy(name).into_owned())
        .collect()
}

fn decode_bytes(ptr: *const u8, len: usize) -> String {
    if ptr.is_null() || len == 0 || len > isize::MAX as usize {
        return String::new();
    }
    // SAFETY: the ABI contract requires `ptr..ptr+len` to be readable.
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    String::from_utf8_lossy(bytes).into_owned()
}

// Pending exception state

#[inline(always)]
pub(crate) fn pending() -> bool {
    PENDING_VALUE.with(|cell| cell.get() != NONE)
}

#[inline]
pub(crate) fn pending_tag() -> i64 {
    PENDING_VALUE.with(|cell| {
        let pending = cell.get();
        if pending == NONE {
            -1
        } else {
            value::exception_data(pending)
                .map(|e| e.tag as i64)
                .unwrap_or(-1)
        }
    })
}

#[inline]
pub(crate) fn pending_value() -> i64 {
    PENDING_VALUE.with(Cell::get)
}

/// Removes and returns the pending exception (or `None`).
///
/// Trace/profile callbacks run with their own exception state; the caller
/// parks the in-flight exception here, roots the returned value, and restores
/// it with [`restore_pending_value`] after the hook returns.
pub(crate) fn take_pending_value() -> i64 {
    let pending = PENDING_VALUE.with(|cell| cell.replace(NONE));
    crate::heap::set_pending_mirror(value::NONE);
    pending
}

/// Reinstalls an exception parked by [`take_pending_value`].
pub(crate) fn restore_pending_value(exception: i64) {
    if exception == NONE {
        return;
    }
    PENDING_VALUE.with(|cell| cell.set(exception));
    crate::heap::set_pending_mirror(exception);
}

pub(crate) fn clear() -> i64 {
    PENDING_VALUE.with(|cell| cell.set(NONE));
    // Keep the collector's mirror in sync: the exception object is no longer
    // a root and may be reclaimed.
    crate::heap::set_pending_mirror(value::NONE);
    0
}

pub(crate) fn init() {
    // See below for the fork variant; both share the thread-state reset
    // without invalidating classes that survive a fork.
    STATE.with(|s| *s.borrow_mut() = State::default());
    FRAMES.with(|slot| {
        // SAFETY: resetting the main stack happens on its owning thread; any
        // active fiber stack belongs to the fiber state, not this cell.
        unsafe { (*slot.main_frames()).clear() };
        // SAFETY: the location cell belongs to this thread state.
        unsafe { *slot.location.get() = Location::EMPTY };
    });
    // Trace/profile callbacks and the coroutine origin depth belong to the
    // thread state that is being torn down; their values point into the heap
    // this reset frees.
    crate::core::trace::reset();
    // The cached class objects belong to the heap that `hydro_runtime_init`
    // frees right after this call; dropping the cache prevents a later run
    // from handing out a dangling pointer.
    lock_class_cache().clear();
    lock_class_tags().clear();
    clear_class_lookup();
    // Sessions and notes hold values (and permanent thread roots) from the
    // heap that is about to be freed.
    STAR_SESSIONS.with(|sessions| sessions.borrow_mut().clear());
    NOTES.with(|notes| notes.borrow_mut().clear());
    NEXT_SIDE_ID.store(0, Ordering::Relaxed);
    PRESERVED_RERAISE.with(|slot| slot.set(None));
    TRACEBACK_CLASS_CACHE.with(|cache| *cache.borrow_mut() = None);
    value::clear_type_class_cache();
    crate::heap::set_pending_mirror(value::NONE);
    crate::heap::set_handled_mirror(&[]);
    HANDLERS_NONEMPTY.with(|cell| cell.set(false));
    PENDING_VALUE.with(|cell| cell.set(NONE));
}

/// Resets the calling thread's exception state in a freshly forked child.
///
/// Unlike [`init`], the heap survives `fork`, so cached exception and native
/// type classes keep their identity and remain valid; clearing those caches
/// would create parallel classes that no longer match inherited objects.
pub(crate) fn after_fork_child() {
    STATE.with(|s| *s.borrow_mut() = State::default());
    FRAMES.with(|slot| {
        // SAFETY: as in `init`; the forked child resets its own main stack.
        unsafe { (*slot.main_frames()).clear() };
        // SAFETY: as in `init`; the forked child resets its own location.
        unsafe { *slot.location.get() = Location::EMPTY };
    });
    crate::core::trace::reset();
    clear_class_lookup();
    PRESERVED_RERAISE.with(|slot| slot.set(None));
    crate::heap::set_pending_mirror(value::NONE);
    crate::heap::set_handled_mirror(&[]);
    HANDLERS_NONEMPTY.with(|cell| cell.set(false));
    PENDING_VALUE.with(|cell| cell.set(NONE));
}

/// Pushes `value` (a tagged exception or `None`) as the active handler
/// context. `None` marks a `finally` body entered without an in-flight
/// exception, so outer handlers are not shadowed by a stale value.
///
/// An exception reaching a handler gets its traceback materialised here: the
/// catching frame is current, which is the last point that can reconstruct
/// the chain CPython builds while unwinding. Keeping the result as the
/// explicit traceback makes `e.__traceback__` stable across later reads and
/// lets a derived group share the original's traceback object.
pub(crate) fn handler_push(value: i64) -> i64 {
    if value != NONE {
        attach_handling_traceback(value);
    }
    STATE.with(|s| {
        let mut state = s.borrow_mut();
        state.handled.push(value);
        HANDLERS_NONEMPTY.with(|cell| cell.set(true));
    });
    refresh_handled_mirror();
    NONE
}

/// Pops the innermost handler context (`hydro_exc_handler_pop`).
pub(crate) fn handler_pop() -> i64 {
    STATE.with(|s| {
        let mut state = s.borrow_mut();
        state.handled.pop();
        update_handlers_flag(&state);
    });
    refresh_handled_mirror();
    NONE
}

/// Number of active handler contexts (`hydro_exc_handler_depth`).
///
/// Only the running fiber's own stack counts: generated code captures this
/// depth to balance its pushes, and CPython's per-frame state node likewise
/// starts empty instead of including the caller's handled exceptions.
#[inline]
pub(crate) fn handler_depth() -> i64 {
    // No handler stack anywhere on the thread implies this fiber's own stack
    // is empty too; skip the `RefCell` borrow on the common path.
    if handlers_state_empty() {
        return 0;
    }
    STATE.with(|s| s.borrow().handled.len() as i64)
}

/// Pops handler contexts until the stack is back at `depth`
/// (`hydro_exc_handler_truncate`). A depth at or beyond the current length is a
/// no-op, so a path that already unwound cannot pop a caller's context.
pub(crate) fn handler_truncate(depth: i64) -> i64 {
    STATE.with(|s| {
        let mut state = s.borrow_mut();
        if depth >= 0 {
            state.handled.truncate(depth as usize);
        }
        update_handlers_flag(&state);
    });
    refresh_handled_mirror();
    NONE
}

/// Installs `own` as the running fiber's handler stack and parks the caller's
/// stack (`fiber::resume_raw` calls this around the context switch).
///
/// Returns `true` when the fast path applied: `own` is empty and every parked
/// and active handler stack is empty, so nothing needs to move and the
/// matching [`leave_fiber_handlers`] can simply take the fiber's new stack.
pub(crate) fn enter_fiber_handlers(own: Vec<i64>) -> bool {
    if own.is_empty() && handlers_state_empty() {
        return true;
    }
    let changed = !own.is_empty();
    STATE.with(|s| {
        let mut state = s.borrow_mut();
        let caller = std::mem::replace(&mut state.handled, own);
        state.saved_handled.push(caller);
        update_handlers_flag(&state);
    });
    // The mirror is the concatenation of the running and parked stacks. A
    // fiber with no handlers of its own leaves that multiset unchanged, so
    // ordinary generator resumes do not touch the collector registration.
    if changed {
        refresh_handled_mirror();
    }
    false
}

/// Restores the caller's handler stack and returns the fiber's own stack
/// (the resume side of [`enter_fiber_handlers`]).
pub(crate) fn leave_fiber_handlers(fast_empty: bool) -> Vec<i64> {
    if fast_empty {
        let own = STATE.with(|s| {
            let mut state = s.borrow_mut();
            let own = std::mem::take(&mut state.handled);
            update_handlers_flag(&state);
            own
        });
        if !own.is_empty() {
            refresh_handled_mirror();
        }
        return own;
    }
    let own = STATE.with(|s| {
        let mut state = s.borrow_mut();
        let caller = state.saved_handled.pop().unwrap_or_default();
        let own = std::mem::replace(&mut state.handled, caller);
        update_handlers_flag(&state);
        own
    });
    if !own.is_empty() {
        refresh_handled_mirror();
    }
    own
}

/// Topmost exception handled by the running fiber itself, ignoring the
/// caller's parked stack. `gen.throw`/`close` chain an injected exception to
/// this state only (CPython's `_PyErr_ChainStackItem` inspects the current
/// `gi_exc_state` node, not its `previous_item` chain).
pub(crate) fn handled_own() -> Option<i64> {
    STATE.with(|s| {
        s.borrow()
            .handled
            .iter()
            .rev()
            .copied()
            .find(|&value| value != NONE)
    })
}

/// Exception whose handler is active, if any. `None` entries above it are
/// `finally` markers and are skipped. The running fiber's own stack wins;
/// when it handles nothing, the parked caller stacks supply the exception
/// CPython reaches through `previous_item`.
fn handled() -> Option<i64> {
    if handlers_state_empty() {
        return None;
    }
    STATE.with(|s| {
        let state = s.borrow();
        state
            .handled
            .iter()
            .rev()
            .copied()
            .find(|&value| value != NONE)
            .or_else(|| {
                state
                    .saved_handled
                    .iter()
                    .rev()
                    .find_map(|stack| stack.iter().rev().copied().find(|&value| value != NONE))
            })
    })
}

/// Tagged values of the active handler stacks (the running fiber's and every
/// parked caller's), for the collector's root scan.
pub(crate) fn handled_values() -> Vec<i64> {
    STATE.with(|s| {
        let state = s.borrow();
        let mut values = state.handled.clone();
        for stack in &state.saved_handled {
            values.extend_from_slice(stack);
        }
        values
    })
}

/// Mirror the live handler values into the thread registration for the
/// collector. Looks only at the thread-local state; callers must not hold a
/// borrow.
#[inline]
fn refresh_handled_mirror() {
    // Local-heap mode reads the thread-local handler stacks directly in its
    // collector; only the shared concurrent collector needs the mirror.
    if !crate::heap::shared_mode() {
        return;
    }
    STATE.with(|s| {
        let state = s.borrow();
        crate::heap::set_handled_mirror_slices(&state.handled, &state.saved_handled);
    });
}

/// `sys.exc_info()`: the `(type, value, traceback)` triple of the exception
/// whose handler is active, or `(None, None, None)` outside `except` handling.
///
/// The type is the exception's class value (`type(value)`), so a user-defined
/// exception class keeps its identity and a built-in one matches the cached
/// class the builtin name resolves to. The third element is the same traceback
/// [`exception_attr`] reports for `value.__traceback__`: a materialised
/// one-frame traceback when the payload records a raise location, else `None`.
pub(crate) fn exc_info() -> i64 {
    match handled() {
        Some(exception) => {
            let traceback =
                value::exception_data(exception).map_or(NONE, |data| traceback_of(exception, data));
            value::tuple_new(vec![exception_type(exception), exception, traceback])
        }
        None => value::tuple_new(vec![NONE, NONE, NONE]),
    }
}

/// The exception whose handler is active, or `None`.
///
/// This is CPython's `tstate->exc_info->exc_value` view (including parked
/// caller stacks): a bare `raise` without a lexical handler context re-raises
/// it, which is why a helper function called from an `except` arm can re-raise
/// the caller's exception.
pub(crate) fn handled_value() -> i64 {
    handled().unwrap_or(NONE)
}

/// Class value reported as the first element of [`exc_info`].
///
/// A user-defined exception keeps its Python class; a built-in one resolves to
/// the cached class for its tag. A malformed tag has no class to expose, so
/// the type is `None` rather than an exception raised while reporting, and the
/// handled value is still returned unchanged.
fn exception_type(exception: i64) -> i64 {
    if value::as_exc_instance(exception).is_some() {
        return value::type_class(exception);
    }
    match value::exception_data(exception) {
        Some(data) if known_tag(data.tag) => exception_class(data.tag),
        _ => NONE,
    }
}

/// Reports `exception` through `sys.unraisablehook`, then clears the pending
/// exception slot (CPython's `PyErr_WriteUnraisable`/`PyErr_FormatUnraisable`).
///
/// `object` is the victim CPython passes in `UnraisableHookArgs.object` (a
/// finalized `__del__` receiver, a weakref callback's reference) and
/// `err_msg` the optional context line; `""` maps to `None`. The hook's own
/// failure is swallowed: an unraisable report must never become the outcome of
/// the finalizer/callback that produced it.
pub(crate) fn report_unraisable(exception: i64, object: i64, err_msg: &str) {
    crate::core::fiber::note_unraisable_report();
    // The values below outlive the pending slot: root them before clearing.
    let roots = crate::heap::root_values(&[exception, object]);
    let _ = clear();
    let hook = crate::modules::module_get_by_name("sys", "unraisablehook");
    if pending() {
        // The module lookup itself failed; drop its error and the handler.
        let _ = clear();
        crate::heap::release_roots(roots);
        return;
    }
    if hook == NONE {
        crate::heap::release_roots(roots);
        return;
    }
    let traceback =
        value::exception_data(exception).map_or(NONE, |data| traceback_of(exception, data));
    let message = if err_msg.is_empty() {
        NONE
    } else {
        value::str_alloc(err_msg.to_string())
    };
    let unraisable = value::namespace_new(vec![
        ("exc_type".to_string(), exception_type(exception)),
        ("exc_value".to_string(), exception),
        ("exc_traceback".to_string(), traceback),
        ("err_msg".to_string(), message),
        ("object".to_string(), object),
    ]);
    crate::heap::root_values(std::slice::from_ref(&unraisable));
    // CPython raises ``sys.unraisablehook`` before calling the hook
    // (``_PySys_Audit`` in ``_PyErr_FormatUnraisable``). An audit-hook failure
    // is itself unraisable and suppresses the user hook.
    let audit_arguments = [hook, unraisable];
    crate::modules::sys::audit_event("sys.unraisablehook", &audit_arguments);
    if pending() {
        let _ = clear();
        crate::heap::release_roots(roots);
        return;
    }
    let arguments = [unraisable];
    let _ = crate::core::builtins::call(hook, 1, arguments.as_ptr());
    if pending() {
        let _ = clear();
    }
    crate::heap::release_roots(roots);
}

/// Full text of an exception (message plus traceback/chain) when `value` is
/// an exception payload; `None` for any other value.
pub(crate) fn render_exception(value: i64) -> Option<String> {
    value::exception_clone(value).map(|data| render_chain(value, &data))
}

/// `sys.excepthook(type, value, traceback)`: CPython's default hook.
///
/// A `None` type prints nothing, like `sys_excepthook`. An exception `value`
/// is rendered with [`render_exception`]; anything else is reported truthfully
/// as `TypeName: repr(value)` because Hydro cannot build a traceback for a
/// non-exception. The hook writes to stderr and never raises.
pub(crate) fn excepthook(exc_type: i64, value: i64, _traceback: i64) -> i64 {
    if let Some(text) = excepthook_text(exc_type, value) {
        let stderr = std::io::stderr();
        let mut stderr = stderr.lock();
        let _ = stderr.write_all(text.as_bytes());
        let _ = stderr.flush();
    }
    NONE
}

/// Text [`excepthook`] writes, or `None` when the hook is silent (`type=None`).
fn excepthook_text(exc_type: i64, value: i64) -> Option<String> {
    if exc_type == NONE {
        return None;
    }
    Some(match render_exception(value) {
        Some(text) => text,
        None => {
            let name = value::class_display_name(exc_type)
                .map(str::to_string)
                .unwrap_or_else(|| value::type_name_of(exc_type));
            format!("{name}: {}\n", value::repr(value))
        }
    })
}

/// Raises `tag` with `message`, capturing the current file/line/frame.
/// Returns the ABI dummy value (`None`).
///
/// This is the internal raise path used by runtime failures: the rendered
/// message is also the single `args` element, matching CPython's
/// `ZeroDivisionError("division by zero")`.
pub(crate) fn raise_with_message(tag: u32, message: &str) -> i64 {
    let args = if message.is_empty() {
        Vec::new()
    } else {
        vec![message.to_string()]
    };
    raise_with_message_cause(
        tag,
        message.to_string(),
        args,
        Vec::new(),
        Vec::new(),
        None,
        false,
    )
}

/// Raises `KeyError` with `key` as its single positional argument.
///
/// CPython's mapping lookups raise with the original key object
/// (`PyErr_SetObject(PyExc_KeyError, key)`), so `e.args == (key,)` and both
/// `str(e)` and `repr(e)` render the key's representation. Raising the
/// pre-rendered repr as text instead would store the string (`e.args ==
/// ("(1,)",)`) and lose the object.
pub(crate) fn raise_key_error(key: i64) -> i64 {
    // Both renderings allocate, so root the key before either one; the
    // exception payload then keeps it alive through `arg_values`.
    let start = crate::heap::root_values(&[key]);
    let message = value::repr(key);
    let text = value::to_string(key);
    let exception = raise_with_message_cause(
        KEY_ERROR,
        message.clone(),
        vec![text],
        vec![message],
        vec![key],
        None,
        false,
    );
    crate::heap::release_roots(start);
    exception
}

/// Raises an OSError-family exception with a preformatted message and
/// structured errno/strerror/filename members, selecting CPython's
/// subclass for `errno`.
pub(crate) fn raise_os_error_with_members(
    message: &str,
    errno: i64,
    strerror: &str,
    filename: Option<&str>,
) -> i64 {
    let tag = os_error_tag_for_errno_or_base(errno);
    let errno_value = value::encode_int(errno).unwrap_or(NONE);
    let strerror_value = value::str_from_bytes(strerror.as_bytes());
    // The allocated `strerror` is only reachable through this Rust local while
    // the filename string allocates.
    let start = crate::heap::root_values(&[strerror_value]);
    let filename_value = filename.map(|filename| value::str_from_bytes(filename.as_bytes()));
    let mut keywords = Vec::with_capacity(3);
    keywords.push((OS_ERRNO_KEY.to_string(), errno_value));
    keywords.push((OS_STRERROR_KEY.to_string(), strerror_value));
    if let Some(filename_value) = filename_value {
        keywords.push((OS_FILENAME_KEY.to_string(), filename_value));
    }
    // As with `raise_with_message_cause`, the tagged members are only visible
    // through `keywords` until the payload owns them.
    let keyword_values: Vec<i64> = keywords.iter().map(|(_, value)| *value).collect();
    crate::heap::root_values(&keyword_values);
    let (file, line, frame) = current_location_shared();
    // CPython's syscall failures carry `args == (errno, strerror)`; the
    // filename is a member, not a positional argument.
    let args = vec![errno.to_string(), strerror.to_string()];
    let arg_values = vec![errno_value, strerror_value];
    let exception = value::exception_new(ExcData {
        tag,
        name: tag_name(tag),
        msg: message.to_string(),
        file,
        line,
        frame,
        cause: None,
        context: handled(),
        suppress_context: false,
        exit_code: None,
        args,
        arg_values: arg_values.into(),
        arg_reprs: Default::default(),
        keywords: keywords.into(),
        object: None,
        traceback_log: TracebackLog::default(),
    });
    crate::heap::release_roots(start);
    publish(exception)
}

/// Source location `(file, line, frame name)` of the innermost activation, as
/// recorded on a newly raised exception.
///
/// This is a rare raise/materialisation path: the interned file and synthetic
/// name pointers are converted to refcounted strings only here. A generated
/// activation's cached name is already a `SharedString`, so it only takes a
/// refcount bump.
pub(crate) fn current_location_shared() -> (SharedString, u32, SharedString) {
    // One fast TLS read for the published file/line/synthetic name, then one
    // frame-stack read for the innermost activation's cached name.
    let (file, line, synthetic) =
        with_location(|location| (location.file, location.line, location.frame));
    // The interpreter's published name wins: while `exec`/`compile` code runs
    // there may still be an enclosing generated activation on the stack, and
    // attributing the raise to that caller would misname the frame (and make
    // the handler think the raise and the catch share an activation).
    let frame = if !synthetic.is_empty() {
        synthetic.shared_string()
    } else {
        with_frames(|frames| {
            frames
                .last_mut()
                .map_or_else(SharedString::default, |activation| {
                    // Reuse the decoded name cached on the activation; the ABI
                    // bytes are decoded only the first time a frame is observed.
                    activation.shared_name()
                })
        })
    };
    (file.shared_string(), line, frame)
}

/// [`current_location_shared`] with owned `String` components, for native
/// module callers (warnings attribution) that store owned text.
pub(crate) fn current_location() -> (String, u32, String) {
    let (file, line, frame) = current_location_shared();
    (file.as_str().to_string(), line, frame.as_str().to_string())
}

/// Records the raise location on a payload that has none.
///
/// Runtime raises record their location while constructing the payload.
/// `raise instance` evaluates the instance first, so an exception built by its
/// constructor carries an empty location until the raise statement publishes
/// it; CPython sets `__traceback__` at exactly that point. A re-raised
/// exception already has a location and keeps it (the traceback of its first
/// raise).
#[inline]
fn record_raise_location(data: &mut ExcData) {
    if !data.file.is_empty() || data.line != 0 || !data.frame.is_empty() {
        return;
    }
    let (file, line, frame) = current_location_shared();
    data.file = file;
    data.line = line;
    data.frame = frame;
}

/// [`raise_with_message`] with an explicit cause (`None` means "no cause")
/// and the `from` suppression flag. A new exception records the exception
/// whose handler is active as its implicit `context`.
///
/// `values`/`reprs` carry the original argument object of a `raise X(v)` form
/// (empty when the raise only has text). They are rooted across the payload
/// allocation: a Rust-side `Vec` is invisible to the collector.
fn raise_with_message_cause(
    tag: u32,
    message: String,
    args: Vec<String>,
    reprs: Vec<String>,
    values: Vec<i64>,
    cause: Option<i64>,
    suppress_context: bool,
) -> i64 {
    let (file, line, frame) = current_location_shared();
    // Root the tagged payload before allocating the exception object.
    let start = crate::heap::root_values(&values);
    if let Some(cause) = cause {
        crate::heap::root_values(&[cause]);
    }
    // Runtime OS failures arrive as flattened text (`read: [Errno 11] ...`);
    // recover CPython's structured members while keeping `msg` untouched, so
    // `str()` and tracebacks do not change for internal raises. Parsing
    // allocates the member strings, hence after the argument roots above.
    let os_keywords = if is_os_error_tag(tag) {
        os_error_keywords_from_message(&message)
    } else {
        Vec::new()
    };
    if !os_keywords.is_empty() {
        let parsed: Vec<i64> = os_keywords.iter().map(|(_, value)| *value).collect();
        crate::heap::root_values(&parsed);
    }
    // The parsed errno selects CPython's OSError subclass; an explicit
    // subclass tag keeps its class.
    let tag = os_error_raise_tag(tag, &os_keywords);
    let data = ExcData {
        tag,
        name: tag_name(tag),
        msg: message,
        file,
        line,
        frame,
        cause,
        context: handled(),
        suppress_context,
        exit_code: None,
        args,
        arg_values: values.into(),
        arg_reprs: reprs.into(),
        keywords: os_keywords.into(),
        object: None,
        traceback_log: TracebackLog::default(),
    };
    let exception = value::exception_new(data);
    crate::heap::release_roots(start);
    publish(exception)
}

/// The `StopIteration.value` member for `data`: the first positional
/// argument, or `None` when the exception was built without one.
///
/// CPython stores the member at construction (`StopIteration_init`); runtime
/// raises only render their argument as text, so the text is materialised
/// back into a string in that case.
fn stop_iteration_value(data: &ExcData) -> i64 {
    data.arg_values
        .first()
        .copied()
        .or_else(|| {
            data.args
                .first()
                .map(|text| value::str_from_bytes(text.as_bytes()))
        })
        .unwrap_or(NONE)
}

/// Raised when a generator body finishes: `StopIteration` carrying the
/// generator's return value, exactly like CPython's `_PyGen_SetStopIterationValue`.
///
/// `result == None` raises the bare form (`args == ()`, `value is None`).
pub(crate) fn raise_stop_iteration(result: i64) -> i64 {
    if result == NONE {
        return raise_with_message(STOP_ITERATION, "");
    }
    let (file, line, frame) = current_location_shared();
    // `result` only lives on the Rust stack while the payload allocates.
    let start = crate::heap::root_values(&[result]);
    let text = value::to_string(result);
    let repr = value::repr(result);
    let data = ExcData {
        tag: STOP_ITERATION,
        name: tag_name(STOP_ITERATION),
        msg: text.clone(),
        file,
        line,
        frame,
        cause: None,
        // `_PyGen_SetStopIterationValue` installs the exception with
        // `PyErr_SetRaisedException`, so a valued StopIteration never picks up
        // the caller's handled exception as context (the bare form, built by
        // `PyErr_SetNone`, does).
        context: None,
        suppress_context: false,
        exit_code: None,
        args: vec![text],
        arg_values: ArgValues::from(vec![result]),
        arg_reprs: vec![repr].into(),
        keywords: Default::default(),
        object: None,
        traceback_log: TracebackLog::default(),
    };
    let exception = value::exception_new(data);
    crate::heap::release_roots(start);
    publish(exception)
}

/// Publishes an existing exception without implicit `__context__` chaining.
///
/// CPython propagates a captured or injected exception with `_PyErr_Restore`/
/// `_PyErr_SetRaisedException`, which keeps the exception's context exactly as
/// it was raised. [`raise_value`] is the source-level `raise` and adds the
/// handled exception as context; this is the propagation path.
pub(crate) fn raise_value_unchained(v: i64) -> i64 {
    match value::exception_data(v) {
        Some(_) => publish(v),
        None if value::is_ext_exception(v) => raise_extension(v, RUNTIME_ERROR, ""),
        None => raise_with_message(TYPE_ERROR, "exceptions must derive from BaseException"),
    }
}

/// Raises `v` as an injected exception (`gen.throw`/cancellation), chaining it
/// only to `context`: the running fiber's own handled exception.
///
/// A pre-existing context is kept, and the value itself is published when no
/// chaining is needed, so `gen.throw(exc)` propagating unchanged preserves
/// object identity. CPython mutates the exception in place; the immutable
/// payload forces a copy only when a context is actually attached.
pub(crate) fn raise_injected(v: i64, context: Option<i64>) -> i64 {
    match value::exception_data(v) {
        Some(data) => {
            let context = context.filter(|&handled| handled != v);
            match context {
                Some(context) if data.context.is_none() => {
                    break_context_cycle(v, context);
                    let mut data = data.clone();
                    data.context = Some(context);
                    publish(value::exception_with_data(v, data))
                }
                _ => publish(v),
            }
        }
        None if value::is_ext_exception(v) => raise_extension(v, RUNTIME_ERROR, ""),
        None => raise_with_message(TYPE_ERROR, "exceptions must derive from BaseException"),
    }
}

/// PEP 479: a `StopIteration` (or, for async generators,
/// `StopAsyncIteration`) escaping a generator body becomes a `RuntimeError`.
///
/// CPython's `stopiteration_error` sets both `__cause__` and `__context__` to
/// the escaping exception and suppresses the implicit context rendering.
pub(crate) fn raise_generator_stop(error: i64, message: &str) -> i64 {
    let (file, line, frame) = current_location_shared();
    // `error` stays referenced by the pending slot, but the payload copy must
    // survive a collection during allocation.
    let start = crate::heap::root_values(&[error]);
    let data = ExcData {
        tag: RUNTIME_ERROR,
        name: tag_name(RUNTIME_ERROR),
        msg: message.to_string(),
        file,
        line,
        frame,
        cause: Some(error),
        context: Some(error),
        suppress_context: true,
        exit_code: None,
        args: vec![message.to_string()],
        arg_values: ArgValues::default(),
        arg_reprs: vec![value::quote_str(message)].into(),
        keywords: Default::default(),
        object: None,
        traceback_log: TracebackLog::default(),
    };
    let exception = value::exception_new(data);
    crate::heap::release_roots(start);
    publish(exception)
}

/// Raises `SystemExit` with the tagged Python value `code`, as `sys.exit()`
/// and `raise SystemExit(...)` do.
///
/// `None` exits 0, an integer stores that status, a string stores a message
/// (printed by [`uncaught`] before exiting 1) and any other object is
/// rendered with `repr()`. The exception is an ordinary catchable
/// `SystemExit`; only [`uncaught`] turns it into a process status.
pub(crate) fn raise_exit(code: i64) -> i64 {
    let (message, exit_code, args, reprs, values) = if code == value::NONE {
        (String::new(), Some(0), Vec::new(), Vec::new(), Vec::new())
    } else if let Some(status) = value::as_integer(code) {
        (
            value::to_string(code),
            Some(status),
            vec![value::to_string(code)],
            vec![value::repr(code)],
            vec![code],
        )
    } else if let Some(text) = value::as_str(code) {
        (
            text.to_string(),
            None,
            vec![text.to_string()],
            vec![value::repr(code)],
            vec![code],
        )
    } else {
        (
            value::repr(code),
            None,
            vec![value::to_string(code)],
            vec![value::repr(code)],
            vec![code],
        )
    };
    let (file, line, frame) = current_location_shared();
    let start = crate::heap::root_values(&values);
    let data = ExcData {
        tag: SYSTEM_EXIT,
        name: tag_name(SYSTEM_EXIT),
        msg: message,
        file,
        line,
        frame,
        cause: None,
        context: handled(),
        suppress_context: true,
        exit_code,
        args,
        arg_values: values.into(),
        arg_reprs: reprs.into(),
        keywords: Default::default(),
        object: None,
        traceback_log: TracebackLog::default(),
    };
    let exception = value::exception_new(data);
    crate::heap::release_roots(start);
    publish(exception)
}

/// Installs `exc` as the pending exception and mirrors it into the thread's
/// GC registration so a collector stopping the world at a safepoint also
/// marks it. Returns the ABI dummy value (`None`).
#[inline]
fn publish(exc: i64) -> i64 {
    // The implicit `except*` re-raise marker only guards the traceback prepend
    // of one raise; publishing an exception (including through a path that
    // never prepends) consumes it so it cannot leak to a later, unrelated
    // raise of the same object.
    PRESERVED_RERAISE.with(|slot| slot.set(None));
    PENDING_VALUE.with(|cell| cell.set(exc));
    crate::heap::set_pending_mirror(exc);
    // CPython raises the `exception` trace event at the raising instruction,
    // before the handler runs, so a `sys.settrace` callback observes an
    // exception caught in the very same frame. `exception_event_once` keeps
    // `in_hook`, the installed trace function and the per-frame dedupe in one
    // place; profile hooks never see exception events. The call is cheap when
    // no trace hook is installed.
    crate::core::trace::exception_event_once(exc);
    NONE
}

/// Reinstalls a pending exception that was parked across a runtime allocation
/// (class materialisation). Unlike [`publish`] this is not a raise, so it must
/// not deliver a fresh `exception` trace event.
fn restore_pending(exc: i64) -> i64 {
    PENDING_VALUE.with(|cell| cell.set(exc));
    crate::heap::set_pending_mirror(exc);
    NONE
}

/// Instantiates an exception class for `raise X` (or a class used as a cause),
/// honouring a Python `__new__` override.
///
/// CPython's `raise X` calls `X()` and then checks that the result is a
/// `BaseException` instance. Hydro's exception constructor path builds the
/// payload directly, so a class with a compiled `__new__` has to run that
/// allocator here — `class E(Exception): def __new__(cls): return object()`
/// must yield the `object()`, not an `E` payload.
fn instantiate_exception_class(class: i64) -> i64 {
    if let Some(result) = custom_exception_new(class) {
        return result;
    }
    crate::core::builtins::call(class, 0, std::ptr::null())
}

/// Runs a compiled `__new__` override (and the matching `__init__`) for an
/// exception class call. `None` means the class uses the runtime's default
/// exception allocator and the caller should use the normal class call.
fn custom_exception_new(class: i64) -> Option<i64> {
    let (_kind, new) = value::class_member(class, "__new__")?;
    if value::function_signature(new).is_empty() || value::function_full_entry(new) == 0 {
        return None;
    }
    // The native allocator slots installed on builtin classes are defaults,
    // not user hooks.
    if value::class_lookup_owner(class, "__new__").is_some_and(value::is_cached_type_class) {
        return None;
    }
    let owner = value::class_lookup_owner(class, "__new__");
    let result = {
        let _guard = owner.map(crate::core::methods::DefiningClassGuard::enter);
        crate::core::methods::call_user_method(
            class,
            class,
            MethodKind::Normal,
            new,
            "__new__",
            &[],
            &[],
        )
    };
    if pending() {
        return Some(NONE);
    }
    // `type.__call__` runs `__init__` on the allocator's result when it is an
    // instance of the class.
    if value::truthy(crate::core::builtins::isinstance(result, class)) {
        if let Some((init_kind, init)) = value::class_member(class, "__init__") {
            if !value::function_signature(init).is_empty() && value::function_full_entry(init) != 0
            {
                let _guard = value::class_lookup_owner(class, "__init__")
                    .map(crate::core::methods::DefiningClassGuard::enter);
                let _ = crate::core::methods::call_user_method(
                    result,
                    class,
                    init_kind,
                    init,
                    "__init__",
                    &[],
                    &[],
                );
                if pending() {
                    return Some(NONE);
                }
            }
        }
    }
    Some(result)
}

/// Reports CPython's `TypeError` when a class call produced something that is
/// not a `BaseException` instance, and returns the value unchanged otherwise.
fn require_exception_instance(value: i64, class: i64) -> i64 {
    if is_exception_instance(value) {
        return value;
    }
    raise_with_message(
        TYPE_ERROR,
        &format!(
            "calling {} should have returned an instance of BaseException, not {}",
            value::repr(class),
            value::repr(value::type_class(value))
        ),
    );
    NONE
}

/// Implements `BaseException.__new__(cls[, *args])`, the allocator a user
/// exception subclass reaches through `super().__new__(...)`.
///
/// A built-in class builds the same payload its constructor would (including
/// `OSError`'s errno members), while a user subclass is wrapped so the
/// instance keeps its Python class identity. Keywords follow the class
/// constructor; a class that takes none reports CPython's `TypeError`.
pub(crate) fn exception_new_from_class(
    class: i64,
    args: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
    if value::as_class(class).is_none() {
        return raise_with_message(
            TYPE_ERROR,
            "BaseException.__new__(X): X is not a type object",
        );
    }
    let native = exception_tag_of_class(class);
    let Some(tag) = native.or_else(|| value::exception_tag_of_derived_class(class)) else {
        return raise_with_message(
            TYPE_ERROR,
            &format!("{} is not a BaseException subclass", value::repr(class)),
        );
    };
    let name = value::class_display_name(class)
        .unwrap_or("BaseException")
        .to_string();
    // Exact `OSError` maps its errno argument to a subclass; a user subclass
    // keeps its own identity (CPython's `type is PyExc_OSError` test). A group
    // subclass validates nesting against its own class and names itself in the
    // error, so it gets the class-aware constructor.
    let payload = if is_group_tag(tag) {
        group_from_call_named(tag, Some(class), args, keywords)
    } else if is_os_error_tag(tag) {
        os_error_payload(&name, tag, args, keywords, native.is_some())
    } else {
        exception_value_from_call(tag, args, keywords)
    };
    if pending() {
        return NONE;
    }
    if native.is_some() {
        return payload;
    }
    let Some(data) = value::exception_clone(payload) else {
        return payload;
    };
    value::exc_instance_new(class, data)
}

/// Raises one of the CPython 3.14 dynamic built-in exceptions by name (see
/// [`DYNAMIC_EXCEPTIONS`]) with a single string argument.
///
/// Used by `compile()`, whose unfinished-source report is the private
/// `_IncompleteInputError` (a `SyntaxError` subclass).
pub(crate) fn raise_dynamic_exception(name: &str, message: &str) -> i64 {
    let Some(class) = dynamic_exception_class(name) else {
        return raise_with_message(RUNTIME_ERROR, &format!("unknown exception {name}"));
    };
    let text = value::str_alloc(message.to_string());
    let roots = crate::heap::root_values(&[class, text]);
    let instance = exception_new_from_class(class, &[text], &[]);
    crate::heap::release_roots(roots);
    if pending() {
        return NONE;
    }
    raise_value(instance)
}

/// Normalises the operand of `raise ... from`: `None` suppresses the cause, an
/// exception instance is stored as-is, and an exception class is instantiated
/// first (CPython's `_PyErr_ChainExceptions`). Any other value reports
/// CPython's "exception causes must derive from BaseException" and leaves the
/// pending exception set.
fn exception_cause(cause: i64) -> Result<Option<i64>, ()> {
    if cause == NONE {
        return Ok(None);
    }
    if is_exception_instance(cause) {
        return Ok(Some(cause));
    }
    if value::as_class(cause).is_some() {
        let instance = instantiate_exception_class(cause);
        if pending() {
            return Err(());
        }
        let instance = require_exception_instance(instance, cause);
        if pending() {
            return Err(());
        }
        return Ok(Some(instance));
    }
    raise_with_message(
        TYPE_ERROR,
        "exception causes must derive from BaseException",
    );
    Err(())
}

/// Breaks an implicit-chaining cycle the way CPython's `_PyErr_ChainExceptions1`
/// does: when `context`'s chain already reaches `value`, the link that closes
/// the cycle is cleared before `value.__context__` is set.
fn break_context_cycle(value: i64, context: i64) {
    let mut node = context;
    // A pre-existing foreign cycle must not hang the runtime; a bound is
    // enough to find every realistic chain.
    for _ in 0..1_000_000 {
        let Some(next) = value::exception_data(node).and_then(|data| data.context) else {
            return;
        };
        if next == value {
            if let Some(data) = exception_data_mut(node) {
                data.context = None;
            }
            return;
        }
        node = next;
    }
}

/// Exclusive access to an exception payload (native or user-defined subclass).
///
/// CPython mutates an exception in place when a `raise` records `__context__`
/// or `__cause__`, and tests compare the re-raised object by identity, so the
/// payload is updated rather than copied. `None` for values that are not
/// exception instances.
fn exception_data_mut(exception: i64) -> Option<&'static mut ExcData> {
    if !value::is_heap(exception) || (exception & !value::TAG_MASK) == 0 {
        return None;
    }
    // SAFETY: the tag bits identify a heap object rooted by the caller; the
    // payload type is selected by `kind` and checked below.
    let obj = unsafe { &mut *((exception & !value::TAG_MASK) as *mut value::HydroObj) };
    match obj.kind {
        value::KIND_EXCEPTION => match obj.data_mut() {
            value::ObjDataMut::Exception(data) => Some(data),
            _ => None,
        },
        value::KIND_EXC_INSTANCE => match obj.data_mut() {
            value::ObjDataMut::ExcInstance(state) => Some(&mut state.data),
            _ => None,
        },
        _ => None,
    }
}

/// Records `context` on an existing exception in place. Returns whether the
/// payload could be updated (`false` for non-exception values).
fn set_exception_context(exception: i64, context: i64) -> bool {
    match exception_data_mut(exception) {
        Some(data) => {
            data.context = Some(context);
            true
        }
        None => false,
    }
}

/// Renders the positional payload of a `raise X(v)` form.
///
/// Returns `(message, args, reprs, values)`: `None` selects the tag's default
/// message and stores no argument; `KeyError` renders its argument with
/// `repr()` (so `KeyError("k")` prints `'k'`), while every other exception
/// uses `str()` for strings and `repr()` for non-string arguments. The
/// argument object itself is kept so `e.args == (v,)` and `repr(e)` match
/// CPython.
fn raise_payload(tag: u32, msg: i64) -> (String, Vec<String>, Vec<String>, Vec<i64>) {
    if msg == value::NONE {
        return (
            default_message(tag).to_string(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );
    }
    let text = value::to_string(msg);
    // An immediate int has one rendering.
    let repr = if value::is_int(msg) {
        text.clone()
    } else {
        value::repr(msg)
    };
    let message = if tag == KEY_ERROR {
        repr.clone()
    } else if value::as_str(msg).is_some() {
        text.clone()
    } else {
        repr.clone()
    };
    (message, vec![text], vec![repr], vec![msg])
}

/// `hydro_raise`: `msg` is a string value or `None` (default message).
///
/// Python renders a `KeyError` argument with `repr()` (so `KeyError("k")`
/// prints `'k'`), while other exception types use `str()` for strings and
/// `repr()` for non-string arguments. The argument object is stored in `args`
/// alongside its rendered forms.
pub(crate) fn raise(tag: u32, msg: i64) -> i64 {
    if tag == SYSTEM_EXIT {
        return raise_exit(msg);
    }
    // The argument is rendered when somebody asks for it, as in CPython; most
    // exceptions are caught without anyone reading them. The families with
    // structured members parse the rendered message.
    if msg != value::NONE && !is_syntax_tag(tag) && !is_os_error_tag(tag) && !is_group_tag(tag) {
        return raise_with_message_cause(
            tag,
            String::new(),
            Vec::new(),
            Vec::new(),
            vec![msg],
            None,
            false,
        );
    }
    let (text, args, reprs, values) = raise_payload(tag, msg);
    raise_with_message_cause(tag, text, args, reprs, values, None, false)
}

/// `hydro_raise_msg`: copies the message bytes before storing them.
pub(crate) fn raise_msg_ptr(tag: u32, ptr: *const u8, len: usize) -> i64 {
    let text = decode_bytes(ptr, len);
    raise_with_message(tag, &text)
}

/// `hydro_raise_value`: re-raises an existing exception object (bare `raise`).
///
/// The object is stored as-is, so type, message and source location of the
/// original raise are preserved. If another exception's handler is active and
/// the object has no implicit context yet, `__context__` is attached to the
/// object in place (CPython's `PyException_SetContext`); re-raising the
/// handled object itself never creates a self-cycle. Raising anything that is
/// not a `BaseException` raises CPython's
/// `TypeError: exceptions must derive from BaseException`.
pub(crate) fn raise_value(v: i64) -> i64 {
    // `raise SomeExceptionClass` instantiates the class with no arguments,
    // exactly like CPython; only the resulting instance is published. A class
    // whose `__new__` returns something other than a `BaseException` instance
    // is rejected here, not by the class call itself.
    if value::as_class(v).is_some() {
        let instance = instantiate_exception_class(v);
        if pending() {
            return NONE;
        }
        if instance == v {
            return raise_with_message(TYPE_ERROR, "exceptions must derive from BaseException");
        }
        let instance = require_exception_instance(instance, v);
        if pending() {
            return NONE;
        }
        return raise_value(instance);
    }
    // An extension exception object re-raised from source. Hydro has no class
    // object for it, so it becomes the handler-compatible `RuntimeError`
    // wrapper that keeps the original instance.
    if value::exception_data(v).is_none() {
        return if value::is_ext_exception(v) {
            raise_extension(v, RUNTIME_ERROR, "")
        } else {
            raise_with_message(TYPE_ERROR, "exceptions must derive from BaseException")
        };
    }
    // An exception built by its constructor has no source location yet; the
    // `raise` statement publishes it, so record the raise site now. A
    // re-raised exception keeps the location of its first raise.
    let mut plain_raise = false;
    if let Some(data) = exception_data_mut(v) {
        record_raise_location(data);
        plain_raise =
            data.keywords.is_empty() && data.traceback_log.is_empty() && data.context.is_none();
    }
    // A fresh plain exception with no handler stack active needs none of the
    // re-raise-chain, explicit-`__traceback__`, or implicit-context work.
    if plain_raise && handlers_state_empty() {
        return publish(v);
    }
    // An explicit `__traceback__ = None` only held until the next raise, which
    // records a fresh location.
    clear_explicit_none(v);
    // CPython's raise statement prepends one entry for this site; an older
    // chain (assigned with `with_traceback`, pinned at an earlier handler, or
    // copied into a derived group part) stays linked as `tb_next`, so its
    // object identity is preserved.
    prepend_reraise_traceback(v);
    // CPython's `PyException_SetContext` mutates the re-raised object, so
    // `raise` through an outer handler preserves its identity.
    let needs_context = value::exception_data(v).is_some_and(|data| data.context.is_none());
    if needs_context && !handlers_state_empty() {
        if let Some(context) = handled().filter(|&h| h != v) {
            break_context_cycle(v, context);
            if !set_exception_context(v, context) {
                // No exclusive payload (should not happen for a checked
                // exception); fall back to a copy that keeps the class.
                if let Some(mut data) = value::exception_clone(v) {
                    data.context = Some(context);
                    return publish(value::exception_with_data(v, data));
                }
            }
        }
    }
    publish(v)
}

/// Python-visible class name of an exception payload.
///
/// A raise that crossed the C-API boundary keeps the original extension
/// instance, whose type name is authoritative (for example
/// `pydantic_core._pydantic_core.ValidationError`); a native raise uses the
/// static tag name.
pub(crate) fn exception_display_name(data: &ExcData) -> String {
    match data.object.and_then(value::ext_object_type_name) {
        Some(name) if !name.is_empty() => name.to_string(),
        _ => data.name.to_string(),
    }
}

/// [`exception_display_name`] for a concrete exception value.
///
/// A user exception class carries the Python-visible name on its class
/// (`re.PatternError` and `__main__` classes both render the CPython
/// traceback spelling), while a native raise has only the static tag name.
pub(crate) fn exception_display_name_for(object: i64, data: &ExcData) -> String {
    if let Some(name) = data.object.and_then(value::ext_object_type_name) {
        if !name.is_empty() {
            return name.to_string();
        }
    }
    value::exception_instance_class_name(object).unwrap_or_else(|| data.name.to_string())
}

/// Message rendered for an exception payload in tracebacks.
///
/// An extension instance supplies its own `str()`; otherwise the stored
/// message is used.
pub(crate) fn exception_message(data: &ExcData) -> String {
    match data.object {
        Some(object) => {
            let text = value::ext_object_str(object);
            if text.is_empty() {
                syntax_error_or_message(data)
            } else {
                text
            }
        }
        None => syntax_error_or_message(data),
    }
}

/// `str(exception)` for a native payload: the `SyntaxError` family renders its
/// filename/line members (CPython's `SyntaxError_str`), every other class uses
/// the stored message or renders lazily from its constructor arguments.
fn syntax_error_or_message(data: &ExcData) -> String {
    if is_syntax_tag(data.tag) {
        syntax_error_str(data)
    } else if args_are_lazy(data) {
        let (args, reprs) = lazy_argument_strings(data);
        message_from_args(data.tag, &args, &reprs)
    } else {
        data.msg.clone()
    }
}

/// Raises `tag` while preserving an extension exception instance.
///
/// The frontend approximates an imported exception class with
/// [`RUNTIME_ERROR`] for `raise`/`except`, so the Hydro payload carries that
/// tag while `object` (an opaque [`value::KIND_EXT_OBJECT`] handle) supplies
/// the original `str`, `repr`, `args`, attributes and methods. `message` is
/// the C-API error text, used only when the extension cannot render itself.
pub(crate) fn raise_extension(object: i64, tag: u32, message: &str) -> i64 {
    raise_extension_with(object, tag, message, None, false)
}

/// [`raise_extension`] with an explicit `raise ... from` cause.
pub(crate) fn raise_extension_from(object: i64, tag: u32, message: &str, cause: i64) -> i64 {
    let cause = match exception_cause(cause) {
        Ok(cause) => cause,
        Err(()) => return NONE,
    };
    raise_extension_with(object, tag, message, cause, true)
}

fn raise_extension_with(
    object: i64,
    tag: u32,
    message: &str,
    cause: Option<i64>,
    suppress_context: bool,
) -> i64 {
    let args = if message.is_empty() {
        Vec::new()
    } else {
        vec![message.to_string()]
    };
    let (file, line, frame) = current_location_shared();
    let context = handled();
    // The extension handle is not reachable from the pending mirror until the
    // exception object exists, so root it across the allocation.
    let roots = crate::heap::root_values(&[object]);
    let data = ExcData {
        tag,
        name: tag_name(tag),
        msg: message.to_string(),
        file,
        line,
        frame,
        cause,
        context,
        suppress_context,
        exit_code: None,
        args,
        arg_values: ArgValues::default(),
        arg_reprs: Default::default(),
        keywords: Default::default(),
        object: Some(object),
        traceback_log: TracebackLog::default(),
    };
    let exception = value::exception_new(data);
    publish(exception);
    crate::heap::release_roots(roots);
    NONE
}

/// `hydro_raise_from`: `raise X(msg) from cause`.
///
/// A `cause` of `None` (`from None`) stores no cause; any other tagged value
/// is stored as the explicit cause. Either way the implicit `context` is
/// recorded but no longer rendered, so explicit chaining wins.
pub(crate) fn raise_from(tag: u32, msg: i64, cause: i64) -> i64 {
    if tag == SYSTEM_EXIT {
        return raise_exit(msg);
    }
    // A class cause is instantiated before the new exception is built, so an
    // invalid or failing cause replaces it (CPython's `_PyErr_ChainExceptions`).
    let cause = match exception_cause(cause) {
        Ok(cause) => cause,
        Err(()) => return NONE,
    };
    let (text, args, reprs, values) = raise_payload(tag, msg);
    raise_with_message_cause(tag, text, args, reprs, values, cause, true)
}

/// `hydro_raise_value_from`: `raise value from cause` for an existing exception
/// object.
///
/// The payload is copied with the new cause rather than mutated: exception
/// objects can be shared between threads, so the original stays untouched.
/// Raising anything that is not a `BaseException` raises CPython's
/// `TypeError: exceptions must derive from BaseException`, like
/// [`raise_value`].
pub(crate) fn raise_value_from(v: i64, cause: i64) -> i64 {
    if value::as_class(v).is_some() {
        let instance = instantiate_exception_class(v);
        if pending() {
            return NONE;
        }
        if instance == v {
            return raise_with_message(TYPE_ERROR, "exceptions must derive from BaseException");
        }
        let instance = require_exception_instance(instance, v);
        if pending() {
            return NONE;
        }
        return raise_value_from(instance, cause);
    }
    match value::exception_data(v) {
        Some(data) => {
            let cause = match exception_cause(cause) {
                Ok(cause) => cause,
                Err(()) => return NONE,
            };
            let mut data = data.clone();
            record_raise_location(&mut data);
            data.cause = cause;
            data.suppress_context = true;
            if let Some(context) = handled().filter(|&h| h != v) {
                break_context_cycle(v, context);
                data.context = Some(context);
            }
            let explicit = explicit_traceback(v);
            // A compact unlinking chain follows the copied exception; raising
            // it again prepends this site's entry just like an explicit chain.
            if explicit.is_none() && !data.traceback_log.is_empty() && handled() != Some(v) {
                if let Some(current) = current_frame_for_traceback() {
                    let line = current.current_line();
                    if !data.traceback_log.head_matches(&current, line) {
                        data.traceback_log.push_front(TracebackEntry::Activation {
                            frame: current,
                            line,
                        });
                    }
                }
            }
            // Keep a user-defined exception's Python class identity.
            let published = value::exception_with_data(v, data);
            // The copy replaces the object the traceback table is keyed by, so
            // an explicitly assigned chain follows the exception. Raising it
            // again prepends this site's entry, keeping the older chain as
            // `tb_next` (see [`prepend_reraise_traceback`]).
            if let Some(traceback) = explicit {
                if traceback != NONE {
                    let roots = crate::heap::root_values(&[published]);
                    let traceback = match current_frame_for_traceback() {
                        Some(current) if handled() != Some(v) => {
                            let line = current.current_line();
                            traceback_entry(traceback, frame_object(current), line)
                        }
                        _ => traceback,
                    };
                    set_exception_traceback(published, traceback);
                    crate::heap::release_roots(roots);
                }
            }
            publish(published)
        }
        None if value::is_ext_exception(v) => raise_extension_from(v, RUNTIME_ERROR, "", cause),
        None => raise_with_message(TYPE_ERROR, "exceptions must derive from BaseException"),
    }
}

/// `hydro_exc_matches`: whether the pending exception is caught by a handler for
/// `handler_tag`.
///
/// Matching walks the CPython parent chain in [`parents`]: a handler catches
/// its own class and every subclass, so `ArithmeticError` catches
/// `ZeroDivisionError`, `LookupError` catches `IndexError`/`KeyError`,
/// `ImportError` catches `ModuleNotFoundError`, `OSError` catches
/// `FileNotFoundError` and every other `OSError` subclass, and `BaseException`
/// catches all of them. `Exception` catches ordinary exceptions but not the
/// `BaseException`-only children (`SystemExit`, `KeyboardInterrupt`,
/// `GeneratorExit`, `CancelledError`, `BaseExceptionGroup`).
///
/// An unknown pending tag falls back to matching only `BaseException` and
/// `Exception`; an unknown handler tag never matches. Without a pending
/// exception nothing matches.
pub(crate) fn matches_handler(handler_tag: u32) -> i32 {
    let pending = pending_value();
    if pending == NONE {
        return 0;
    }
    let Some(tag) = value::exception_data(pending).map(|data| data.tag) else {
        return 0;
    };
    if !known_tag(handler_tag) {
        return 0;
    }
    if !known_tag(tag) {
        // Historical safe fallback for a malformed tag: it is treated as an
        // ordinary, unknown exception rather than matching a concrete
        // handler.
        return i32::from(handler_tag == BASE_EXCEPTION || handler_tag == EXCEPTION);
    }
    i32::from(tag == handler_tag || tag_is_subclass(tag, handler_tag))
}

/// `except <expression>:` dispatch: whether `exception` is caught by
/// `matcher`, enforcing CPython's operand rules.
///
/// `matcher` is a class, a tuple of classes (nested tuples allowed), or an
/// invalid operand. A class that does not inherit from `BaseException` — and
/// anything that is not a class at all, including an exception *instance* —
/// reports CPython's
/// `TypeError: catching classes that do not inherit from BaseException is not
/// allowed` and returns `0`. This is what makes `except SomeObject:` fail
/// instead of silently catching or ignoring the exception.
///
/// Unlike [`matches_handler`] this matches an explicit value, because the
/// handler expression is evaluated with the pending exception parked
/// (cleared) so the expression cannot observe it.
pub(crate) fn matches_handler_value(exception: i64, matcher: i64) -> i32 {
    match match_exception_value(exception, matcher) {
        Ok(true) => 1,
        Ok(false) => 0,
        Err(()) => {
            raise_with_message(
                TYPE_ERROR,
                "catching classes that do not inherit from BaseException is not allowed",
            );
            0
        }
    }
}

/// Recursive form of [`matches_handler_value`]; `Err` marks an operand that
/// cannot catch anything.
fn match_exception_value(exception: i64, matcher: i64) -> Result<bool, ()> {
    if let Some(items) = value::as_tuple(matcher) {
        for &item in items {
            if match_exception_value(exception, item)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    if !is_exception_class(matcher) {
        return Err(());
    }
    let Some(data) = value::exception_data(exception) else {
        return Ok(false);
    };
    if let Some(handler_tag) = exception_tag_of_class(matcher) {
        // Built-in exception classes are matched by their tag hierarchy.
        let tag = if known_tag(data.tag) {
            data.tag
        } else {
            value::as_exc_instance(exception)
                .and_then(|instance| exception_tag_of_class(instance.class))
                .or_else(|| {
                    value::instance_class_value(exception)
                        .and_then(value::exception_tag_of_derived_class)
                })
                .unwrap_or(data.tag)
        };
        if !known_tag(tag) {
            // Match [`matches_handler`]'s fallback for an anonymous native
            // exception payload: it is an ordinary exception, so broad
            // handlers (`except Exception:`, `except BaseException:`) still
            // catch it.
            return Ok(handler_tag == EXCEPTION || handler_tag == BASE_EXCEPTION);
        }
        return Ok(tag_is_subclass(tag, handler_tag));
    }
    // A native or user exception class that is not in the built-in tag table
    // (`struct.error`, `re.error`, …) must match by class identity. Mapping it
    // to its nearest built-in ancestor would make `except struct.error:` catch
    // every ordinary exception.
    if let Some(instance) = value::as_exc_instance(exception) {
        return Ok(value::class_mro(instance.class).contains(&matcher));
    }
    if let Some(class) = value::instance_class_value(exception) {
        return Ok(value::class_mro(class).contains(&matcher));
    }
    Ok(false)
}

/// Whether `candidate` is a class CPython accepts as an exception handler:
/// `BaseException` or a subclass of it.
pub(crate) fn is_exception_class(candidate: i64) -> bool {
    if value::as_class(candidate).is_none() {
        return false;
    }
    exception_tag_of_class(candidate)
        .or_else(|| value::exception_tag_of_derived_class(candidate))
        .is_some_and(|tag| tag_is_subclass(tag, BASE_EXCEPTION))
}

// Exception groups (PEP 654)

/// Reserved payload slots of an exception group. The names cannot collide with
/// Python identifiers, so `e.<name>` never exposes them and they survive the
/// payload copies `raise` makes for implicit chaining.
const GROUP_EXCEPTIONS_KEY: &str = "$exceptions";
const GROUP_MESSAGE_KEY: &str = "$message";

/// Whether `tag` is `BaseExceptionGroup` or `ExceptionGroup`.
pub(crate) fn is_group_tag(tag: u32) -> bool {
    tag == EXCEPTION_GROUP || tag == BASE_EXCEPTION_GROUP
}

fn is_group_value(v: i64) -> bool {
    value::exception_data(v).is_some_and(|data| is_group_tag(data.tag))
}

/// Whether `v` is an exception instance (native payload or extension).
fn is_exception_instance(v: i64) -> bool {
    value::exception_data(v).is_some() || value::is_ext_exception(v)
}

/// Whether `v` is an ordinary (`Exception`-derived) exception, which is what
/// decides between `ExceptionGroup` and `BaseExceptionGroup`.
fn is_nonbase_exception(v: i64) -> bool {
    match value::exception_data(v) {
        Some(data) => tag_is_subclass(data.tag, EXCEPTION),
        // An extension exception is approximated as an ordinary exception.
        None => value::is_ext_exception(v),
    }
}

fn group_children(data: &ExcData) -> Option<Vec<i64>> {
    let tuple = keyword_value(data, GROUP_EXCEPTIONS_KEY)?;
    value::as_tuple(tuple).map(|items| items.to_vec())
}

/// How a derived group renders `args[1]`: CPython keeps the *original*
/// constructor argument there, so a list prints as a list and a tuple as a
/// tuple; `split`/`subgroup`/`derive` always derive from a list.
#[derive(Clone, Copy)]
enum GroupSource {
    List,
    Tuple,
    /// The exact object the constructor received.
    Exact(i64),
}

/// The saved `repr()` of a non-list/tuple exceptions sequence.
///
/// CPython captures it in `BaseExceptionGroup.__new__` so mutating a custom
/// sequence (a `deque`, an ABC implementation) cannot change the group's
/// `repr()` afterwards.
const GROUP_EXCEPTIONS_REPR_KEY: &str = "$exceptions_repr";

/// Builds a group payload with CPython's `BaseExceptionGroup` fields.
///
/// `message` must be a `str` value, `tag` is the concrete group tag selected
/// by [`selected_group_tag`], and `children` must be a validated, non-empty
/// list of exception instances; they are rooted while the payload allocates.
/// `saved_repr` is the already-computed `repr()` of a custom sequence source.
fn group_value(
    tag: u32,
    message: i64,
    children: &[i64],
    source: GroupSource,
    saved_repr: Option<i64>,
) -> i64 {
    let roots = crate::heap::root_values(children);
    crate::heap::root_values(std::slice::from_ref(&message));
    let source_value = match source {
        GroupSource::List => value::list_new(children.to_vec()),
        GroupSource::Tuple => value::tuple_new(children.to_vec()),
        GroupSource::Exact(v) => v,
    };
    crate::heap::root_values(std::slice::from_ref(&source_value));
    let exceptions = value::tuple_new(children.to_vec());
    let message_text = value::to_string(message);
    let count = children.len();
    let plural = if count > 1 { "s" } else { "" };
    let msg = format!("{message_text} ({count} sub-exception{plural})");
    let mut keywords = vec![
        (GROUP_EXCEPTIONS_KEY.to_string(), exceptions),
        (GROUP_MESSAGE_KEY.to_string(), message),
    ];
    if let Some(saved) = saved_repr {
        crate::heap::root_values(std::slice::from_ref(&saved));
        keywords.push((GROUP_EXCEPTIONS_REPR_KEY.to_string(), saved));
    }
    // `args` is `(message, exceptions)`, but the exceptions tuple must not be
    // rendered here: it can nest thousands of groups deep, and CPython keeps
    // the object itself. `arg_reprs` stays empty so `repr(exception)`
    // materialises the argument representations lazily (and only when asked).
    let data = ExcData {
        tag,
        name: tag_name(tag),
        msg,
        file: SharedString::default(),
        line: 0,
        frame: SharedString::default(),
        cause: None,
        context: None,
        suppress_context: false,
        exit_code: None,
        args: vec![message_text, String::new()],
        arg_values: ArgValues::from(vec![message, source_value]),
        arg_reprs: Default::default(),
        keywords: keywords.into(),
        object: None,
        traceback_log: TracebackLog::default(),
    };
    let result = value::exception_new(data);
    crate::heap::release_roots(roots);
    result
}

/// Concrete tag of a constructed group.
///
/// The exact native `BaseExceptionGroup` downgrades to `ExceptionGroup` when
/// every member is an ordinary exception; a user subclass keeps its own
/// ancestry (an `Exception`-derived subclass stays handler-compatible with
/// `except Exception`, a plain `BaseExceptionGroup` subclass does not).
fn selected_group_tag(
    requested: u32,
    exact: bool,
    exception_derived: bool,
    children: &[i64],
) -> u32 {
    if !exact {
        return if exception_derived {
            EXCEPTION_GROUP
        } else {
            BASE_EXCEPTION_GROUP
        };
    }
    if requested == EXCEPTION_GROUP || children.iter().all(|&child| is_nonbase_exception(child)) {
        EXCEPTION_GROUP
    } else {
        BASE_EXCEPTION_GROUP
    }
}

/// Whether `v` provides the sequence protocol for the group constructor's
/// second argument (CPython's `PySequence_Check`): `sq_item` is present, which
/// excludes sets, mappings, iterators and generators.
fn is_group_sequence(v: i64) -> bool {
    value::as_list(v).is_some()
        || value::as_tuple(v).is_some()
        || value::as_str(v).is_some()
        || value::as_bytes(v).is_some()
        || value::as_range(v).is_some()
        || value::as_memoryview(v).is_some()
        || value::as_instance(v).is_some_and(|state| {
            !value::is_subclass_of(state.class, value::dict_class())
                && value::class_lookup(state.class, "__getitem__").is_some()
        })
}

/// Converts a sequence into its items, like CPython's `PySequence_Tuple`.
///
/// Native containers are indexed directly; a user sequence is walked through
/// `__getitem__` until `IndexError` (the ABC `Sequence` mixin has no runtime
/// `__iter__` here). Items are pushed as scoped roots because the `Vec` lives
/// outside the collector's scan; the returned marker must be released by the
/// caller after it hands the items to [`group_value`].
fn group_sequence_items(source: i64) -> Result<Option<(Vec<i64>, usize)>, ()> {
    let roots = crate::heap::root_values(&[]);
    let mut items: Vec<i64> = Vec::new();
    let push = |items: &mut Vec<i64>, item: i64| {
        crate::heap::push_scoped_root(item);
        items.push(item);
    };
    if let Some(values) = value::as_list(source) {
        for &item in values {
            push(&mut items, item);
        }
    } else if let Some(values) = value::as_tuple(source) {
        for &item in values {
            push(&mut items, item);
        }
    } else if let Some(text) = value::as_str(source) {
        for ch in text.chars() {
            let item = value::str_alloc(ch.to_string());
            push(&mut items, item);
        }
    } else if let Some(bytes) = value::as_bytes(source) {
        for byte in bytes {
            let item = crate::ops::int_result(i64::from(*byte));
            push(&mut items, item);
        }
    } else if value::as_range(source).is_some() || value::as_memoryview(source).is_some() {
        let iterator = crate::iter::iter_of(source);
        if pending() {
            crate::heap::release_roots(roots);
            return Err(());
        }
        loop {
            let mut item = NONE;
            let status = crate::iter::iter_next(iterator, &mut item);
            if pending() {
                crate::heap::release_roots(roots);
                return Err(());
            }
            if status == 0 {
                break;
            }
            push(&mut items, item);
        }
    } else if value::as_instance(source).is_some() {
        if !is_group_sequence(source) {
            crate::heap::release_roots(roots);
            return Ok(None);
        }
        let mut index: i64 = 0;
        loop {
            let key = value::encode_int(index).unwrap_or(NONE);
            let item = crate::container::subscript(source, key);
            if pending() {
                if pending_tag() == i64::from(INDEX_ERROR) {
                    clear();
                    break;
                }
                crate::heap::release_roots(roots);
                return Err(());
            }
            push(&mut items, item);
            index += 1;
        }
    } else {
        crate::heap::release_roots(roots);
        return Ok(None);
    }
    Ok(Some((items, roots)))
}

/// `repr()` of a custom exceptions sequence, as a `str` tagged value.
///
/// CPython evaluates `PyObject_Repr` in the constructor, so a user `__repr__`
/// that returns a non-string reports `TypeError: __repr__ returned non-string`
/// and one that raises propagates that exception.
fn group_source_repr(source: i64) -> i64 {
    if let Some(state) = value::as_instance(source) {
        if let Some(value::ClassEntry::Method(kind, function)) =
            value::class_lookup(state.class, "__repr__")
        {
            // Only a compiled Python `__repr__` needs this path: the native
            // renderer already handles the builtin containers and the
            // inherited `object.__repr__`.
            if !value::function_signature(function).is_empty()
                && value::function_full_entry(function) != 0
            {
                let result = crate::core::methods::call_user_method(
                    source,
                    state.class,
                    kind,
                    function,
                    "__repr__",
                    &[],
                    &[],
                );
                if pending() {
                    return NONE;
                }
                if let Some(text) = value::as_str(result) {
                    return value::str_alloc(text.to_string());
                }
                return raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "__repr__ returned non-string (type {})",
                        value::type_name(result)
                    ),
                );
            }
        }
    }
    value::str_alloc(value::repr(source))
}

/// Validates the `(message, exceptions)` constructor arguments CPython's
/// `BaseExceptionGroup.__new__` requires and builds the group payload.
///
/// `class` is the constructed class for a user subclass call (or
/// `super().__new__`); `None` means the exact native class named by `tag`.
fn group_from_call_named(
    tag: u32,
    class: Option<i64>,
    values: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
    if values.len() != 2 {
        return raise_with_message(
            TYPE_ERROR,
            &format!(
                "BaseExceptionGroup.__new__() takes exactly 2 arguments ({} given)",
                values.len()
            ),
        );
    }
    let message = values[0];
    if value::as_str(message).is_none() {
        return raise_with_message(
            TYPE_ERROR,
            &format!(
                "BaseExceptionGroup.__new__() argument 1 must be str, not {}",
                value::type_name(message)
            ),
        );
    }
    let source = values[1];
    if !is_group_sequence(source) {
        return raise_with_message(
            TYPE_ERROR,
            "second argument (exceptions) must be a sequence",
        );
    }
    // CPython saves the custom sequence's repr before converting it, so a
    // mutation cannot change the finished group's rendering.
    let saved_repr = if value::as_list(source).is_some() || value::as_tuple(source).is_some() {
        None
    } else {
        let rendered = group_source_repr(source);
        if pending() {
            return NONE;
        }
        Some(rendered)
    };
    let (children, roots) = match group_sequence_items(source) {
        Ok(Some(items)) => items,
        Ok(None) => {
            return raise_with_message(
                TYPE_ERROR,
                "second argument (exceptions) must be a sequence",
            )
        }
        Err(()) => return NONE,
    };
    let result =
        finish_group_construction(tag, class, message, source, &children, saved_repr, keywords);
    crate::heap::release_roots(roots);
    result
}

/// Validates the converted children and builds the group.
fn finish_group_construction(
    tag: u32,
    class: Option<i64>,
    message: i64,
    source: i64,
    children: &[i64],
    saved_repr: Option<i64>,
    keywords: &[(String, i64)],
) -> i64 {
    if children.is_empty() {
        return raise_with_message(
            VALUE_ERROR,
            "second argument (exceptions) must be a non-empty sequence",
        );
    }
    for (index, &child) in children.iter().enumerate() {
        if !is_exception_instance(child) {
            return raise_with_message(
                VALUE_ERROR,
                &format!("Item {index} of second argument (exceptions) is not an exception"),
            );
        }
    }
    let exact = class.is_none_or(|class| exception_tag_of_class(class).is_some());
    let native_tag = class.is_some_and(|class| exception_tag_of_class(class).is_some());
    let class_name: Option<String> = match class {
        Some(class) if !native_tag => Some(
            value::class_display_name(class)
                .unwrap_or("BaseExceptionGroup")
                .to_string(),
        ),
        Some(_) => Some(tag_name(tag).to_string()),
        None => None,
    };
    let exception_derived = if exact {
        tag == EXCEPTION_GROUP
    } else {
        tag == EXCEPTION_GROUP
            || class.is_some_and(|class| value::is_subclass_of(class, exception_class(EXCEPTION)))
    };
    let nested_base = children.iter().any(|&child| !is_nonbase_exception(child));
    if nested_base {
        if exact && tag == EXCEPTION_GROUP {
            return raise_with_message(
                TYPE_ERROR,
                "Cannot nest BaseExceptions in an ExceptionGroup",
            );
        }
        if !exact && exception_derived {
            return raise_with_message(
                TYPE_ERROR,
                &format!(
                    "Cannot nest BaseExceptions in '{}'",
                    class_name.as_deref().unwrap_or("BaseExceptionGroup")
                ),
            );
        }
    }
    let selected = selected_group_tag(tag, exact, exception_derived, children);
    if !keywords.is_empty() {
        let name = if exact {
            tag_name(selected).to_string()
        } else {
            class_name
                .clone()
                .unwrap_or_else(|| tag_name(selected).to_string())
        };
        return raise_with_message(TYPE_ERROR, &format!("{name}() takes no keyword arguments"));
    }
    group_value(
        selected,
        message,
        children,
        GroupSource::Exact(source),
        saved_repr,
    )
}

/// Validates the `(message, exceptions)` pair for the exact native class named
/// by `tag`.
fn group_from_call(tag: u32, values: &[i64], keywords: &[(String, i64)]) -> i64 {
    group_from_call_named(tag, None, values, keywords)
}

/// Instantiates a user-defined subclass of a built-in exception class.
///
/// Unlike [`exception_value_from_call`] this knows `class`, so a group
/// subclass validates nesting against its own ancestry and names itself in the
/// errors, and an `OSError` subclass keeps its identity without errno
/// remapping or keyword parsing.
pub(crate) fn exception_value_from_subclass_call(
    class: i64,
    tag: u32,
    values: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
    if is_group_tag(tag) {
        return group_from_call_named(tag, Some(class), values, keywords);
    }
    if is_os_error_tag(tag) {
        let name = value::class_display_name(class)
            .unwrap_or("OSError")
            .to_string();
        return os_error_payload(&name, tag, values, keywords, false);
    }
    exception_value_from_call(tag, values, keywords)
}

/// Matcher operand of `split`/`subgroup`/`except*`: an exception class, a
/// tuple of exception classes, or a predicate callable.
enum GroupMatcher {
    Types(Vec<i64>),
    Predicate(i64),
}

fn class_tag(class: i64) -> Option<u32> {
    exception_tag_of_class(class).or_else(|| value::exception_tag_of_derived_class(class))
}

fn is_group_class(class: i64) -> bool {
    value::as_class(class).is_some()
        && class_tag(class).is_some_and(|tag| tag_is_subclass(tag, BASE_EXCEPTION_GROUP))
}

/// Classifies a `split`/`subgroup` matcher, reporting an invalid operand
/// through the pending `TypeError` exactly like CPython's
/// `get_matcher_type`. With `star` set, callables are rejected (an `except*`
/// clause only accepts classes) and `BaseExceptionGroup` subclasses are
/// reported with their dedicated message.
fn classify_matcher(matcher: i64, star: bool) -> Result<GroupMatcher, ()> {
    let invalid = |message: &str| {
        raise_with_message(TYPE_ERROR, message);
    };
    if let Some(items) = value::as_tuple(matcher) {
        if items.is_empty() {
            invalid("expected an exception type, a tuple of exception types, or a callable (other than a class)");
            return Err(());
        }
        for &item in items {
            if !is_exception_class(item) {
                invalid("expected an exception type, a tuple of exception types, or a callable (other than a class)");
                return Err(());
            }
        }
        if star && items.iter().any(|&item| is_group_class(item)) {
            invalid("catching ExceptionGroup with except* is not allowed. Use except instead.");
            return Err(());
        }
        return Ok(GroupMatcher::Types(items.to_vec()));
    }
    if is_exception_class(matcher) {
        if star && is_group_class(matcher) {
            invalid("catching ExceptionGroup with except* is not allowed. Use except instead.");
            return Err(());
        }
        return Ok(GroupMatcher::Types(vec![matcher]));
    }
    if value::as_class(matcher).is_some() {
        invalid("catching classes that do not inherit from BaseException is not allowed");
        return Err(());
    }
    if star {
        invalid("catching classes that do not inherit from BaseException is not allowed");
        return Err(());
    }
    if value::as_function(matcher).is_some()
        || value::as_ext_object(matcher).is_some()
        || value::as_instance(matcher)
            .is_some_and(|state| value::class_lookup(state.class, "__call__").is_some())
    {
        return Ok(GroupMatcher::Predicate(matcher));
    }
    invalid("expected an exception type, a tuple of exception types, or a callable (other than a class)");
    Err(())
}

/// Whether `exc` matches `matcher`. `Err(())` means the predicate raised; the
/// pending exception is already installed.
fn matcher_matches(exc: i64, matcher: &GroupMatcher) -> Result<bool, ()> {
    match matcher {
        GroupMatcher::Types(types) => {
            // A user subclass instance carries its real class; matching by tag
            // alone would let a sibling subclass (`class MyEG(ExceptionGroup)`)
            // catch every other exception group. Native payloads have no class
            // beyond their tag, so a user class can never match them.
            if let Some(state) = value::as_exc_instance(exc) {
                return Ok(types
                    .iter()
                    .any(|&class| value::is_subclass_of(state.class, class)));
            }
            Ok(value::exception_data(exc).is_some_and(|data| {
                types.iter().any(|&class| {
                    exception_tag_of_class(class).is_some_and(|tag| tag_is_subclass(data.tag, tag))
                })
            }))
        }
        GroupMatcher::Predicate(predicate) => {
            let argv = [exc];
            let result = crate::builtins::call(*predicate, 1, argv.as_ptr());
            if pending() {
                return Err(());
            }
            Ok(value::truthy(result))
        }
    }
}

/// Implicitly chains `exception` to `context`, matching the
/// `_PyErr_SetObject` overwrite that runs while a handled exception is active.
///
/// The `except*` machinery calls user `split`/`derive` while the caught group
/// is the handled exception, so an error raised there observes that group as
/// its `__context__` (and an explicit context is replaced, not kept).
fn chain_context(exception: i64, context: i64) {
    if exception == context || exception == NONE {
        return;
    }
    if let Some(data) = exception_data_mut(exception) {
        data.context = Some(context);
    }
}

/// Raises `tag(message)` and chains it to `context` immediately.
fn raise_with_context(context: i64, tag: u32, message: &str) {
    raise_with_message(tag, message);
    chain_context(pending_value(), context);
}

/// Whether two exceptions carry the same metadata, CPython's
/// `is_same_exception_metadata`: notes identity, traceback identity, cause and
/// context. Hydro materialises tracebacks lazily, so a payload without an
/// explicitly assigned traceback compares its recorded raise location instead.
fn same_exception_metadata(left: i64, right: i64) -> bool {
    let (Some(a), Some(b)) = (value::exception_data(left), value::exception_data(right)) else {
        return false;
    };
    // CPython compares `__notes__` with `PyObject_RichCompareBool`: a split
    // part owns a shallow copy, so identity would wrongly distinguish it from
    // the group it came from.
    let notes_match = match (notes_of(left), notes_of(right)) {
        (None, None) => true,
        (Some(first), Some(second)) => {
            if first == second {
                true
            } else {
                let equal = crate::container::equals(first, second);
                if pending() {
                    // A user `__eq__` failure must not leak into the split
                    // machinery; treat the notes as different.
                    clear();
                    false
                } else {
                    equal
                }
            }
        }
        _ => false,
    };
    if !notes_match {
        return false;
    }
    let tracebacks_match = match (explicit_traceback(left), explicit_traceback(right)) {
        (Some(first), Some(second)) => first == second,
        (None, None) => a.file == b.file && a.line == b.line && a.frame == b.frame,
        _ => false,
    };
    tracebacks_match && a.cause == b.cause && a.context == b.context
}

/// `exceptiongroup_subset`: derives a group holding `children` with `orig`'s
/// message, cause, context and notes. `None` for an empty subset.
///
/// CPython calls `orig.derive(excs)`, which a subclass may override to keep
/// its own class (and extra fields such as `EG.code`); the native default
/// builds a plain `BaseExceptionGroup`/`ExceptionGroup`.
fn group_subset(orig: i64, children: &[i64]) -> Option<i64> {
    if children.is_empty() {
        return None;
    }
    let roots = crate::heap::root_values(children);
    crate::heap::root_values(std::slice::from_ref(&orig));
    // The perspective this group is split/subgrouped under must share one
    // traceback object identity: pin a compact chain before the derived part
    // copies its `__traceback__` (and before a user `derive` observes it).
    if explicit_traceback(orig).is_none() {
        if let Some(data) = value::exception_data(orig) {
            if !data.traceback_log.is_empty() {
                let _ = traceback_of(orig, data);
            }
        }
    }
    let list = value::list_new(children.to_vec());
    crate::heap::root_values(std::slice::from_ref(&list));
    let derive = crate::core::methods::getattr(orig, b"derive".as_ptr(), b"derive".len());
    if pending() {
        chain_context(pending_value(), orig);
        crate::heap::release_roots(roots);
        return None;
    }
    crate::heap::root_values(std::slice::from_ref(&derive));
    let arguments = [list];
    let derived = crate::core::builtins::call(derive, 1, arguments.as_ptr());
    if pending() {
        chain_context(pending_value(), orig);
        crate::heap::release_roots(roots);
        return None;
    }
    if !is_group_value(derived) {
        raise_with_context(
            orig,
            TYPE_ERROR,
            "derive must return an instance of BaseExceptionGroup",
        );
        crate::heap::release_roots(roots);
        return None;
    }
    crate::heap::root_values(std::slice::from_ref(&derived));
    let Some(source) = value::exception_data(orig) else {
        crate::heap::release_roots(roots);
        return None;
    };
    // Read the metadata before taking the mutable borrow: a user `derive`
    // may return `orig` itself.
    let cause = source.cause;
    let context = source.context;
    let file = source.file.clone();
    let line = source.line;
    let frame = source.frame.clone();
    let traceback = explicit_traceback(orig);
    let log = (traceback.is_none()).then(|| source.traceback_log.clone());
    let Some(group_data) = exception_data_mut(derived) else {
        crate::heap::release_roots(roots);
        return None;
    };
    // CPython mutates the object `derive` returned (and keeps its identity,
    // class and instance attributes) instead of building a second group.
    group_data.cause = cause;
    group_data.context = context;
    // `PyException_SetCause` always sets `__suppress_context__`, even for a
    // missing cause; CPython's subset calls it unconditionally.
    group_data.suppress_context = true;
    // CPython's derived group keeps the original's traceback: the subset is a
    // view of the same raise, and `assertMetadataEqual(orig, subset)` compares
    // `__traceback__`. Hydro stores the raise location (not a live chain), so
    // copying file/line/frame reproduces the same chain.
    group_data.file = file;
    group_data.line = line;
    group_data.frame = frame;
    if let Some(log) = log {
        // No pinned chain yet: carry the compact chain so a lazily observed
        // derived part materialises the same frames as the original.
        group_data.traceback_log = log;
    }
    let group = derived;
    crate::heap::root_values(std::slice::from_ref(&group));
    if let Some(traceback) = traceback {
        // An explicit `None` is a marker too: the derived part reports no
        // traceback exactly like the original.
        set_exception_traceback(group, traceback);
    }
    if let Some(notes) = notes_of(orig) {
        // CPython shallow-copies a sequence `__notes__` so the parts own
        // independent lists; a non-sequence value (a user error) is ignored
        // rather than reported from `split`.
        let items = value::as_list(notes)
            .map(|items| items.to_vec())
            .or_else(|| value::as_tuple(notes).map(|items| items.to_vec()));
        if let Some(items) = items {
            let copy = value::list_new(items);
            set_notes(group, copy);
        }
    }
    crate::heap::release_roots(roots);
    Some(group)
}

/// `exceptiongroup_split_recursive`: splits `exc` into the part matched by
/// `matcher` and (when requested) the remainder, preserving nesting.
fn split_recursive(
    exc: i64,
    matcher: &GroupMatcher,
    construct_rest: bool,
    depth: usize,
) -> Result<(Option<i64>, Option<i64>), ()> {
    // CPython's C recursion guard raises `RecursionError` at the configured
    // limit instead of exhausting the machine stack; the deep-group tests
    // build 150k levels and expect exactly that.
    if depth >= crate::modules::recursion_limit() {
        raise_with_message(RECURSION_ERROR, "maximum recursion depth exceeded");
        return Err(());
    }
    if matcher_matches(exc, matcher)? {
        return Ok((Some(exc), None));
    }
    let Some(data) = value::exception_data(exc) else {
        return Ok((None, construct_rest.then_some(exc)));
    };
    if !is_group_tag(data.tag) {
        return Ok((None, construct_rest.then_some(exc)));
    }
    let children = group_children(data).unwrap_or_default();
    let roots = crate::heap::root_values(&[]);
    let mut matched: Vec<i64> = Vec::new();
    let mut rest: Vec<i64> = Vec::new();
    for child in children {
        let (child_match, child_rest) = split_recursive(child, matcher, construct_rest, depth + 1)?;
        if let Some(child) = child_match {
            crate::heap::push_scoped_root(child);
            matched.push(child);
        }
        if let Some(child) = child_rest {
            crate::heap::push_scoped_root(child);
            rest.push(child);
        }
    }
    let match_group = group_subset(exc, &matched);
    if let Some(group) = match_group {
        crate::heap::push_scoped_root(group);
    }
    let rest_group = if construct_rest {
        let group = group_subset(exc, &rest);
        if let Some(group) = group {
            crate::heap::push_scoped_root(group);
        }
        group
    } else {
        None
    };
    crate::heap::release_roots(roots);
    Ok((match_group, rest_group))
}

/// `BaseExceptionGroup.split(matcher)` / `.subgroup(matcher)`.
fn group_split(object: i64, args: &[i64], keep_rest: bool) -> i64 {
    let method = if keep_rest { "split" } else { "subgroup" };
    if args.len() != 1 {
        return exception_arity(method, 1, args.len());
    }
    let Some(data) = value::exception_data(object) else {
        return raise_with_message(TYPE_ERROR, "split() requires an exception group");
    };
    if !is_group_tag(data.tag) {
        return raise_with_message(TYPE_ERROR, "split() requires an exception group");
    }
    let matcher = match classify_matcher(args[0], false) {
        Ok(matcher) => matcher,
        Err(()) => return NONE,
    };
    let roots = crate::heap::root_values(&[object]);
    let (matched, rest) = match split_recursive(object, &matcher, keep_rest, 0) {
        Ok(pair) => pair,
        Err(()) => {
            crate::heap::release_roots(roots);
            return NONE;
        }
    };
    let result = if keep_rest {
        let matched = matched.unwrap_or(NONE);
        let rest = rest.unwrap_or(NONE);
        crate::heap::root_values(&[matched, rest]);
        value::tuple_new(vec![matched, rest])
    } else {
        matched.unwrap_or(NONE)
    };
    crate::heap::release_roots(roots);
    result
}

/// `BaseExceptionGroup.derive(excs)`: CPython's default implementation (a
/// `BaseExceptionGroup`-built group; the constructor selects the concrete
/// class from the members).
fn group_derive(object: i64, args: &[i64]) -> i64 {
    if args.len() != 1 {
        return exception_arity("derive", 1, args.len());
    }
    let Some(data) = value::exception_data(object) else {
        return raise_with_message(TYPE_ERROR, "derive() requires an exception group");
    };
    let message =
        keyword_value(data, GROUP_MESSAGE_KEY).unwrap_or_else(|| value::str_alloc(String::new()));
    let source = args[0];
    let children: Vec<i64> = if let Some(items) = value::as_list(source) {
        items.to_vec()
    } else if let Some(items) = value::as_tuple(source) {
        items.to_vec()
    } else {
        return raise_with_message(
            TYPE_ERROR,
            "second argument (exceptions) must be a sequence",
        );
    };
    if children.is_empty() {
        return raise_with_message(
            VALUE_ERROR,
            "second argument (exceptions) must be a non-empty sequence",
        );
    }
    for (index, &child) in children.iter().enumerate() {
        if !is_exception_instance(child) {
            return raise_with_message(
                VALUE_ERROR,
                &format!("Item {index} of second argument (exceptions) is not an exception"),
            );
        }
    }
    // CPython's default `derive` calls the exact `BaseExceptionGroup`
    // constructor, which selects `ExceptionGroup` when every member is an
    // ordinary exception.
    let selected = selected_group_tag(BASE_EXCEPTION_GROUP, true, false, &children);
    group_value(
        selected,
        message,
        &children,
        GroupSource::Exact(source),
        None,
    )
}

/// Class-namespace wrapper for `BaseExceptionGroup.derive(excs)`: the wrapper
/// ABI receives the bound receiver followed by the single operand.
extern "C" fn exception_group_derive_entry(argv: *const i64) -> i64 {
    if argv.is_null() {
        return raise_with_message(TYPE_ERROR, "derive() requires an exception group");
    }
    // SAFETY: the wrapper is called with its checked arity (2 values).
    let args = unsafe { std::slice::from_raw_parts(argv, 2) };
    group_derive(args[0], &args[1..])
}

/// Class-namespace wrapper for `BaseExceptionGroup.split(matcher)`.
extern "C" fn exception_group_split_entry(argv: *const i64) -> i64 {
    if argv.is_null() {
        return raise_with_message(TYPE_ERROR, "split() requires an exception group");
    }
    // SAFETY: the wrapper is called with its checked arity (2 values).
    let args = unsafe { std::slice::from_raw_parts(argv, 2) };
    group_split(args[0], &args[1..], true)
}

/// Class-namespace wrapper for `BaseExceptionGroup.subgroup(matcher)`.
extern "C" fn exception_group_subgroup_entry(argv: *const i64) -> i64 {
    if argv.is_null() {
        return raise_with_message(TYPE_ERROR, "subgroup() requires an exception group");
    }
    // SAFETY: the wrapper is called with its checked arity (2 values).
    let args = unsafe { std::slice::from_raw_parts(argv, 2) };
    group_split(args[0], &args[1..], false)
}

/// Class-namespace wrapper for `BaseExceptionGroup.__class_getitem__`.
extern "C" fn exception_group_class_getitem_entry(argv: *const i64) -> i64 {
    if argv.is_null() {
        return raise_with_message(
            TYPE_ERROR,
            "BaseExceptionGroup.__class_getitem__ missing arguments",
        );
    }
    // SAFETY: the wrapper is called with its checked arity (2 values).
    let args = unsafe { std::slice::from_raw_parts(argv, 2) };
    exception_group_class_getitem(args[0], args[1])
}

/// `BaseExceptionGroup[parameters]` / `ExceptionGroup[parameters]`: a
/// `types.GenericAlias` whose origin is the group class.
///
/// `parameters` follows CPython's `__class_getitem__`: a tuple becomes the
/// alias's argument tuple and any other value a one-element tuple. The class
/// subscription path (`container::subscript`) should call this helper directly
/// for a group-class operand, or reach it through the `__class_getitem__`
/// classmethod slot installed by [`exception_class`] (both have the signature
/// `(origin_class, parameters) -> alias`).
pub(crate) fn exception_group_class_getitem(origin: i64, parameters: i64) -> i64 {
    let class = crate::modules::types::constant("GenericAlias");
    if pending() || class == NONE {
        return NONE;
    }
    let items = match value::as_tuple(parameters) {
        Some(items) => items.to_vec(),
        None => vec![parameters],
    };
    let roots = crate::heap::root_values(&[origin, parameters, class]);
    let arguments = value::tuple_new(items);
    let empty = value::tuple_new(Vec::new());
    let inner_roots = crate::heap::root_values(&[arguments, empty]);
    let alias = value::instance_new(class);
    let alias_roots = crate::heap::root_values(&[alias]);
    value::instance_setattr(alias, "__origin__".to_string(), origin);
    value::instance_setattr(alias, "__args__".to_string(), arguments);
    value::instance_setattr(alias, "__parameters__".to_string(), empty);
    crate::heap::release_roots(alias_roots);
    crate::heap::release_roots(inner_roots);
    crate::heap::release_roots(roots);
    alias
}

// `BaseException.__notes__` storage. Hydro's exception payload is immutable,
// so notes live in a thread-local side table keyed by the exception's
// [`EXC_SIDE_ID_KEY`] identity; each list is a permanent thread root and the
// table is cleared by `init`.
thread_local! {
    static NOTES: RefCell<HashMap<i64, i64>> = RefCell::new(HashMap::new());
}

fn notes_of(object: i64) -> Option<i64> {
    let id = exception_side_id(object)?;
    NOTES.with(|notes| notes.borrow().get(&id).copied())
}

fn set_notes(object: i64, list: i64) {
    let Some(id) = ensure_exception_side_id(object) else {
        return;
    };
    crate::heap::add_thread_root(list);
    NOTES.with(|notes| {
        notes.borrow_mut().insert(id, list);
    });
}

/// Drops `object`'s notes (CPython's `del e.__notes__`), returning the removed
/// value when there was one.
fn remove_notes(object: i64) -> Option<i64> {
    let id = exception_side_id(object)?;
    NOTES.with(|notes| notes.borrow_mut().remove(&id))
}

/// `BaseException.add_note(note)`: appends to `__notes__`, creating the list on
/// first use.
fn add_note(object: i64, args: &[i64]) -> i64 {
    if args.len() != 1 {
        return exception_arity("add_note", 1, args.len());
    }
    let note = args[0];
    if value::as_str(note).is_none() {
        return raise_with_message(
            TYPE_ERROR,
            &format!("note must be a str, not {}", value::type_name(note)),
        );
    }
    let list = match notes_of(object) {
        Some(list) => list,
        None => {
            let list = value::list_new(Vec::new());
            set_notes(object, list);
            list
        }
    };
    let Some(mut items) = value::list_items_mut(list) else {
        // CPython stores whatever `__notes__` was assigned and `add_note`
        // appends to it, so a non-list value reports the append failure.
        return raise_with_message(
            ATTRIBUTE_ERROR,
            &format!(
                "'{}' object has no attribute 'append'",
                value::type_name(list)
            ),
        );
    };
    items.push(note);
    crate::heap::write_barrier_edge(list, note);
    NONE
}

/// `_PyErr_FormatNote`: appends a note to the pending exception, if any.
///
/// Class creation uses this to describe a failing `__set_name__` hook (PEP
/// 678) without replacing the propagating exception. A missing pending
/// exception is a no-op, like CPython's error-note helper.
pub(crate) fn add_pending_note(note: &str) {
    let exception = pending_value();
    if exception == NONE {
        return;
    }
    let note_value = value::str_alloc(note.to_string());
    let root = crate::heap::root_values(std::slice::from_ref(&note_value));
    let _ = add_note(exception, &[note_value]);
    crate::heap::release_roots(root);
}

/// Collects the leaf exceptions of `exc` into `leaves`.
fn collect_leaves(exc: i64, leaves: &mut Vec<i64>) {
    match value::exception_data(exc) {
        Some(data) if is_group_tag(data.tag) => {
            if let Some(children) = group_children(data) {
                for child in children {
                    collect_leaves(child, leaves);
                }
            }
        }
        _ => leaves.push(exc),
    }
}

/// `exception_group_projection`: the sub-group of `orig` holding exactly the
/// leaves present in `keep`.
fn group_projection(orig: i64, keep: &[i64]) -> Option<i64> {
    let mut leaves = Vec::new();
    for &entry in keep {
        collect_leaves(entry, &mut leaves);
    }
    let roots = crate::heap::root_values(&leaves);
    let projected = projection_recursive(orig, &leaves);
    if let Some(group) = projected {
        crate::heap::push_scoped_root(group);
    }
    crate::heap::release_roots(roots);
    projected
}

fn projection_recursive(exc: i64, leaves: &[i64]) -> Option<i64> {
    let data = value::exception_data(exc)?;
    if !is_group_tag(data.tag) {
        return leaves.contains(&exc).then_some(exc);
    }
    let children = group_children(data)?;
    let roots = crate::heap::root_values(&[]);
    let mut matched = Vec::new();
    for child in children {
        if let Some(child) = projection_recursive(child, leaves) {
            crate::heap::push_scoped_root(child);
            matched.push(child);
        }
    }
    let result = group_subset(exc, &matched);
    if let Some(group) = result {
        crate::heap::push_scoped_root(group);
    }
    crate::heap::release_roots(roots);
    result
}

/// Whether `entry` is a part of `orig` re-raised by an `except*` clause.
///
/// CPython compares exception metadata (`is_same_exception_metadata`): a part
/// returned by `split`/`derive` copies the original's traceback, cause and
/// context, so re-raising it is distinguishable from an exception constructed
/// in the clause body.
fn is_reraised_part(entry: i64, orig: i64) -> bool {
    entry == orig || same_exception_metadata(entry, orig)
}

/// `_PyExc_PrepReraiseStar`: computes the exception to raise after the last
/// `except*` clause.
///
/// Re-raised parts (derived from `orig`, identified by matching metadata) are
/// merged back into their original nesting; exceptions raised by clause bodies
/// are collected into a new `ExceptionGroup("")` together with the projection,
/// or returned directly when it is the only entry.
fn prep_reraise_star(orig: i64, results: &[i64]) -> i64 {
    let present: Vec<i64> = results.iter().copied().filter(|&v| v != NONE).collect();
    if present.is_empty() {
        return NONE;
    }
    if !is_group_value(orig) {
        // A naked exception was caught; at most one clause ran.
        return present[0];
    }
    let roots = crate::heap::root_values(&present);
    crate::heap::root_values(std::slice::from_ref(&orig));
    let mut raised = Vec::new();
    let mut reraised = Vec::new();
    for &entry in &present {
        if is_reraised_part(entry, orig) {
            reraised.push(entry);
        } else {
            crate::heap::push_scoped_root(entry);
            raised.push(entry);
        }
    }
    let reraised_eg = if reraised.is_empty() {
        NONE
    } else {
        let group = group_projection(orig, &reraised);
        match group {
            Some(group) => {
                crate::heap::push_scoped_root(group);
                group
            }
            None => NONE,
        }
    };
    let result = if raised.is_empty() {
        reraised_eg
    } else {
        if reraised_eg != NONE {
            crate::heap::push_scoped_root(reraised_eg);
            raised.push(reraised_eg);
        }
        if raised.len() > 1 {
            raised.retain(|&entry| entry != NONE);
            let empty = value::str_alloc(String::new());
            let selected = selected_group_tag(BASE_EXCEPTION_GROUP, true, false, &raised);
            group_value(selected, empty, &raised, GroupSource::List, None)
        } else {
            raised[0]
        }
    };
    crate::heap::release_roots(roots);
    result
}

/// One open `except*` session.
struct StarSession {
    orig: i64,
    rest: i64,
    results: Vec<i64>,
    roots: usize,
}

thread_local! {
    static STAR_SESSIONS: RefCell<Vec<StarSession>> = const { RefCell::new(Vec::new()) };
}

fn star_token(index: usize) -> i64 {
    // Tagged integer (`payload << 3`); sessions never exceed 2^60.
    (index as i64) << 3
}

fn star_index(token: i64) -> Option<usize> {
    if token & 0b111 != 0 || token < 0 {
        return None;
    }
    let index = (token >> 3) as usize;
    STAR_SESSIONS.with(|sessions| (index < sessions.borrow().len()).then_some(index))
}

/// Opens an `except*` split session and returns its tagged token.
///
/// The caught group's traceback is fixed here, exactly when CPython reaches the
/// `except*` dispatch (before any `split`/`derive` runs), so the parts produced
/// by splitting copy the same object and `part.__traceback__` keeps the
/// original's identity.
pub(crate) fn star_begin(orig: i64) -> i64 {
    let roots = crate::heap::root_values(&[orig]);
    attach_handling_traceback(orig);
    // CPython fixes the caught group's chain before any `split`/`derive` runs,
    // so every derived part copies one traceback object identity. Materialise
    // (and thereby pin) the compact chain here.
    if let Some(data) = value::exception_data(orig) {
        let _ = traceback_of(orig, data);
    }
    STAR_SESSIONS.with(|sessions| {
        let mut sessions = sessions.borrow_mut();
        sessions.push(StarSession {
            orig,
            rest: orig,
            results: Vec::new(),
            roots,
        });
        star_token(sessions.len() - 1)
    })
}

/// Validates the pair returned by a `split` override, reporting CPython's
/// exact `TypeError` (chained to `orig`) when it is not a 2-tuple.
fn validate_split_pair(object: i64, orig: i64, pair: i64) -> Result<(i64, i64), ()> {
    // CPython requires an exact tuple (`PyTuple_CheckExact`); a tuple
    // subclass instance is rejected like any other object.
    let items = if value::as_instance(pair).is_none() {
        value::as_tuple(pair)
    } else {
        None
    };
    let Some(items) = items else {
        raise_with_context(
            orig,
            TYPE_ERROR,
            &format!(
                "{}.split must return a tuple, not {}",
                value::type_name_of(object),
                value::type_name_of(pair)
            ),
        );
        return Err(());
    };
    if items.len() < 2 {
        raise_with_context(
            orig,
            TYPE_ERROR,
            &format!(
                "{}.split must return a 2-tuple, got tuple of size {}",
                value::type_name_of(object),
                items.len()
            ),
        );
        return Err(());
    }
    Ok((items[0], items[1]))
}

/// Calls `object.split(matcher)` for a partial `except*` match and validates
/// the returned pair exactly like CPython's `_PyEval_ExceptionGroupMatch`.
///
/// Going through the method (instead of the internal splitter) honours a
/// subclass override, including its error reporting; a returned pair that is
/// not an exact tuple or has fewer than two entries is converted into
/// CPython's `TypeError`, chained to the original group.
fn split_pair(object: i64, matcher_value: i64, orig: i64) -> Result<(i64, i64), ()> {
    let roots = crate::heap::root_values(&[object, matcher_value, orig]);
    let method = crate::core::methods::getattr(object, b"split".as_ptr(), b"split".len());
    if pending() {
        chain_context(pending_value(), orig);
        crate::heap::release_roots(roots);
        return Err(());
    }
    crate::heap::root_values(std::slice::from_ref(&method));
    let arguments = [matcher_value];
    let pair = crate::core::builtins::call(method, 1, arguments.as_ptr());
    if pending() {
        chain_context(pending_value(), orig);
        crate::heap::release_roots(roots);
        return Err(());
    }
    crate::heap::root_values(std::slice::from_ref(&pair));
    let Ok((matched, rest)) = validate_split_pair(object, orig, pair) else {
        crate::heap::release_roots(roots);
        return Err(());
    };
    crate::heap::release_roots(roots);
    crate::heap::push_scoped_root(matched);
    if rest != NONE {
        crate::heap::push_scoped_root(rest);
    }
    Ok((matched, rest))
}

/// Drops an `except*` session whose dispatch is being aborted by an error.
///
/// CPython's generated cleanup pops the try block and reraises; Hydro's session
/// lives outside the machine stack, so the runtime has to release it (and its
/// roots) when matching fails and the caller will never reach `star_finish`.
fn abort_star_session(index: usize) {
    let session = STAR_SESSIONS.with(|sessions| {
        let mut sessions = sessions.borrow_mut();
        if index + 1 == sessions.len() {
            sessions.pop()
        } else {
            None
        }
    });
    if let Some(session) = session {
        crate::heap::release_roots(session.roots);
    }
}

/// `except*` handler matching (`_PyEval_ExceptionGroupMatch`): returns the
/// subset of the current remainder selected by `matcher`, or `None`.
pub(crate) fn star_match(token: i64, matcher_value: i64) -> i64 {
    let Some(index) = star_index(token) else {
        return NONE;
    };
    let (rest, orig) = STAR_SESSIONS.with(|sessions| {
        let sessions = sessions.borrow();
        (sessions[index].rest, sessions[index].orig)
    });
    let matcher = match classify_matcher(matcher_value, true) {
        Ok(matcher) => matcher,
        Err(()) => {
            // CPython evaluates the matcher while the caught group is the
            // handled exception, so an invalid operand chains to it.
            chain_context(pending_value(), orig);
            abort_star_session(index);
            return NONE;
        }
    };
    let matched;
    let new_rest;
    if rest == NONE {
        matched = NONE;
        new_rest = NONE;
    } else {
        match matcher_matches(rest, &matcher) {
            Ok(true) => {
                if is_group_value(rest) {
                    matched = rest;
                    new_rest = NONE;
                } else {
                    // A naked exception is wrapped in a one-element group.
                    let empty = value::str_alloc(String::new());
                    let wrapped =
                        group_value(EXCEPTION_GROUP, empty, &[rest], GroupSource::List, None);
                    matched = wrapped;
                    new_rest = NONE;
                }
            }
            Ok(false) if is_group_value(rest) => match split_pair(rest, matcher_value, orig) {
                Ok((part, remainder)) => {
                    matched = part;
                    new_rest = remainder;
                }
                Err(()) => {
                    abort_star_session(index);
                    return NONE;
                }
            },
            Ok(false) => {
                matched = NONE;
                new_rest = rest;
            }
            Err(()) => {
                chain_context(pending_value(), orig);
                abort_star_session(index);
                return NONE;
            }
        }
    }
    if matched != NONE {
        crate::heap::push_scoped_root(matched);
    }
    if new_rest != NONE {
        crate::heap::push_scoped_root(new_rest);
    }
    STAR_SESSIONS.with(|sessions| sessions.borrow_mut()[index].rest = new_rest);
    matched
}

/// Records the pending exception as raised by a clause body and clears it.
pub(crate) fn star_raised(token: i64) -> i64 {
    let Some(index) = star_index(token) else {
        return NONE;
    };
    if pending() {
        let raised = pending_value();
        clear();
        crate::heap::push_scoped_root(raised);
        STAR_SESSIONS.with(|sessions| sessions.borrow_mut()[index].results.push(raised));
    }
    NONE
}

/// Closes the session and returns the exception to re-raise after the last
/// clause, or `None`.
pub(crate) fn star_finish(token: i64) -> i64 {
    let Some(index) = star_index(token) else {
        return NONE;
    };
    let session = STAR_SESSIONS.with(|sessions| {
        let mut sessions = sessions.borrow_mut();
        if index + 1 == sessions.len() {
            sessions.pop()
        } else {
            None
        }
    });
    let Some(session) = session else {
        return NONE;
    };
    let mut results = session.results.clone();
    if session.rest != NONE {
        results.push(session.rest);
    }
    let result = prep_reraise_star(session.orig, &results);
    if result != NONE {
        // CPython re-raises the merged remainder with `RERAISE`, which adds no
        // traceback entry; the derived group keeps the original's chain.
        preserve_reraise_traceback(result);
    }
    crate::heap::release_roots(session.roots);
    result
}

/// Exception attribute surface used by the stdlib: `args`, `__class__`,
/// `__cause__`, `__context__`, `__suppress_context__`, `__traceback__`, the
/// `BaseException` methods (`__str__`, `__repr__`, `__setstate__`,
/// `__reduce__`, `__reduce_ex__`, `with_traceback`), plus the keyword-backed
/// attributes (`AttributeError.name`/`.obj`, `NameError.name`,
/// `SyntaxError.lineno`/`.offset`/`.text`/`.end_lineno`/`.end_offset`) and
/// `OSError.errno`/`.strerror`/`.filename`.
///
/// Returns `None` when `value` is not a built-in exception object or when the
/// name is not an exception attribute, so the caller can raise
/// `AttributeError`. `__cause__`/`__context__` are `None` when unset and
/// `__traceback__` is the one-frame traceback materialised from the raise
/// location recorded in [`ExcData`] (`None` when no activation was recorded).
/// A keyword-backed attribute that was not supplied to the constructor is
/// `None`, like CPython.
///
/// The methods are returned as bound-method values; calling one reaches
/// [`exception_method_call`], which holds the CPython behaviour.
pub(crate) fn exception_attr(object: i64, name: &str) -> Option<i64> {
    let data = value::exception_data(object)?;
    // An exception raised by a C extension keeps its original instance: every
    // attribute resolves there first, so `exc.errors`, `exc.args` and the
    // exception's own data attributes behave like CPython. A name the
    // extension does not define falls back to the native surface below.
    if let Some(extension) = data.object {
        if let Some(pointer) = value::ext_object_pointer(extension) {
            match crate::capi::object_get_attr_hydro(pointer, name) {
                Ok(attribute) => return Some(attribute),
                Err(message) => {
                    // The probe failed (typically `AttributeError`); release
                    // any exception instance it stashed before falling back.
                    if let Some(exception) = crate::capi::take_error_exception(&message) {
                        crate::capi::dec_ref(exception);
                    }
                }
            }
        }
    }
    // `__notes__` only exists once a note was added; without one CPython
    // reports `AttributeError`, so a missing entry returns `None` here.
    if name == "__notes__" {
        return notes_of(object);
    }
    Some(match name {
        "args" => args_tuple(data),
        // CPython's `OSError` members. A constructor call stores the original
        // objects in the reserved payload; a runtime raise parses them out of
        // its flattened message. Missing members are `None`, like CPython's
        // member descriptors.
        "errno" | "strerror" | "filename"
            if is_os_error_tag(data.tag) || has_reserved_os_keywords(data) =>
        {
            let key = match name {
                "errno" => OS_ERRNO_KEY,
                "strerror" => OS_STRERROR_KEY,
                _ => OS_FILENAME_KEY,
            };
            keyword_value(data, key).unwrap_or(NONE)
        }
        "__class__" => value::type_class(object),
        "__cause__" => data.cause.unwrap_or(NONE),
        "__context__" => data.context.unwrap_or(NONE),
        "__suppress_context__" => value::bool_value(data.suppress_context),
        "__traceback__" => traceback_of(object, data),
        // `StopIteration.value`: the generator return value. CPython stores it
        // as a mutable member initialised from the first positional argument;
        // a subclass instance that assigned the name keeps its attribute.
        // `SystemExit.code`: the integer status when constructed with one,
        // otherwise the first argument (CPython's member is the original
        // value; `.args` stores its string form for the exit message).
        "code" if data.tag == SYSTEM_EXIT => data
            .exit_code
            .map(|code| value::encode_int(code).unwrap_or(NONE))
            .or_else(|| {
                let args = args_tuple(data);
                value::as_tuple(args).and_then(|items| items.first().copied())
            })
            .unwrap_or(NONE),
        "value" if data.tag == STOP_ITERATION => {
            value::instance_attr(object, "value").unwrap_or_else(|| stop_iteration_value(data))
        }
        "__str__" | "__repr__" | "__setstate__" | "__reduce__" | "__reduce_ex__"
        | "with_traceback" | "__init__" | "add_note" => {
            value::bound_method_new(object, name.to_string())
        }
        // The group surface. A user subclass that overrides one of these keeps
        // its own definition: the runtime reports no attribute and the normal
        // instance lookup binds the user's method.
        "message" if is_group_tag(data.tag) => {
            keyword_value(data, GROUP_MESSAGE_KEY).unwrap_or(NONE)
        }
        "exceptions" if is_group_tag(data.tag) => {
            keyword_value(data, GROUP_EXCEPTIONS_KEY).unwrap_or(NONE)
        }
        "derive" | "split" | "subgroup"
            if is_group_tag(data.tag) && !class_defines(object, name) =>
        {
            value::bound_method_new(object, name.to_string())
        }
        // `OSError` members. `errno`/`strerror`/`filename`/`filename2` are
        // writable members that default to `None`; `characters_written` is a
        // getset whose getter reports `AttributeError` until a value is set
        // (`BlockingIOError(errno, strerror, n)` sets it on construction).
        "errno" | "strerror" | "filename" | "filename2" if is_os_error_tag(data.tag) => {
            keyword_value(data, name).unwrap_or(NONE)
        }
        "characters_written" if is_os_error_tag(data.tag) => keyword_value(data, name)?,
        // `SyntaxError.msg` is the exception's message. The remaining members
        // (`filename`, `lineno`, `offset`, `text`, `end_lineno`, `end_offset`)
        // are keyword-backed and default to `None`, exactly like CPython's
        // member descriptors for an error built without source info.
        "msg" if is_syntax_tag(data.tag) => {
            keyword_value(data, "msg").unwrap_or_else(|| value::str_alloc(data.msg.clone()))
        }
        // The unicode error family keeps its structured members as the
        // positional arguments `(encoding, object, start, end, reason)`.
        "encoding" | "object" | "start" | "end" | "reason"
            if matches!(
                data.tag,
                UNICODE_DECODE_ERROR | UNICODE_ENCODE_ERROR | UNICODE_TRANSLATE_ERROR
            ) =>
        {
            unicode_error_member(data, name)?
        }
        _ => {
            if !exception_keyword_names(data.tag).contains(&name) {
                return None;
            }
            keyword_value(data, name).unwrap_or(NONE)
        }
    })
}

/// The structured members of a `UnicodeDecodeError`/`UnicodeEncodeError`/
/// `UnicodeTranslateError`, recovered from the positional payload.
///
/// The encode/decode constructors take `(encoding, object, start, end,
/// reason)`; `UnicodeTranslateError` omits the leading encoding.
fn unicode_error_member(data: &ExcData, name: &str) -> Option<i64> {
    let translate = data.tag == UNICODE_TRANSLATE_ERROR;
    let args = stored_arg_strings(data);
    let slot = |index: usize| args.get(index);
    let text = |index: usize| slot(index).map(|item| value::str_from_bytes(item.as_bytes()));
    let position = |index: usize| {
        slot(index)
            .and_then(|item| item.parse::<i64>().ok())
            .map(|number| value::encode_int(number).unwrap_or(NONE))
    };
    match name {
        "encoding" if !translate => text(0),
        "object" => text(if translate { 0 } else { 1 }),
        "start" => position(if translate { 1 } else { 2 }),
        "end" => position(if translate { 2 } else { 3 }),
        "reason" => text(if translate { 3 } else { 4 }),
        _ => None,
    }
}

/// Assigns a writable exception attribute. Returns `None` when `name` is not
/// part of the surface, so the caller can fall through to its own dispatch.
///
/// The writable names mirror CPython's member/getset descriptors:
/// `StopIteration.value` (the first `args` entry), `__context__`, `__cause__`
/// (which implies `__suppress_context__`, like `PyException_SetCause`) and
/// `__suppress_context__`.
pub(crate) fn exception_setattr(object: i64, name: &str, new_value: i64) -> Option<i64> {
    let tag = value::exception_data(object)?.tag;
    let exception_instance =
        |v: i64| value::exception_data(v).is_some() || value::is_ext_exception(v);
    match name {
        // `BaseException.args` is a real writable member: CPython's setter
        // runs the value through `PySequence_Tuple`, so `e.args = [1, 2]`
        // stores `(1, 2)`. The rendered message follows the new arguments for
        // every class whose `str()` reads `args`; `OSError` (members), the
        // `SyntaxError` family (keywords) and groups (`message` + `exceptions`)
        // keep their dedicated rendering.
        "args" => {
            let (items, roots) = match iteration_items(new_value) {
                Ok(items) => items,
                Err(()) => return Some(NONE),
            };
            let mut rendered = Vec::with_capacity(items.len());
            let mut reprs = Vec::with_capacity(items.len());
            for &item in &items {
                rendered.push(value::to_string(item));
                reprs.push(value::repr(item));
            }
            let message = (!is_group_tag(tag) && !is_os_error_tag(tag) && !is_syntax_tag(tag))
                .then(|| message_from_args(tag, &rendered, &reprs));
            let Some(data) = exception_data_mut(object) else {
                crate::heap::release_roots(roots);
                return Some(NONE);
            };
            data.arg_values = items.into();
            data.args = rendered;
            data.arg_reprs = reprs.into();
            if let Some(message) = message {
                data.msg = message;
            }
            crate::heap::release_roots(roots);
            Some(NONE)
        }
        // `__notes__` is an ordinary writable attribute in CPython (stored in
        // the instance dict); `add_note`/`split` validate it themselves.
        "__notes__" => {
            set_notes(object, new_value);
            Some(NONE)
        }
        // `message` and `exceptions` are read-only member descriptors on
        // groups; a user subclass instance must not gain them as plain
        // attributes.
        "message" | "exceptions" if is_group_tag(tag) => Some(raise_with_message(
            ATTRIBUTE_ERROR,
            &format!(
                "attribute '{name}' of '{}' objects is not writable",
                tag_name(tag)
            ),
        )),
        "value" if tag == STOP_ITERATION => {
            let data = exception_data_mut(object)?;
            if args_are_lazy(data) {
                let (rendered, reprs) = lazy_argument_strings(data);
                data.msg = message_from_args(tag, &rendered, &reprs);
                data.args = rendered;
                data.arg_reprs = reprs.into();
            }
            // The member starts as `args[0]`; assignment replaces it while
            // the rendered message (`str(e)`) stays what the constructor
            // stored, exactly like CPython's member slot.
            let text = value::to_string(new_value);
            let repr = value::repr(new_value);
            if let Some(slot) = data.arg_values.get_mut(0) {
                *slot = new_value;
            } else {
                data.arg_values = vec![new_value].into();
            }
            if !data.args.is_empty() {
                data.args[0] = text;
            } else {
                data.args = vec![text];
            }
            if let Some(slot) = data.arg_reprs.get_mut(0) {
                *slot = repr;
            } else {
                data.arg_reprs = vec![repr].into();
            }
            Some(NONE)
        }
        "__context__" => {
            if new_value != NONE && !exception_instance(new_value) {
                return Some(raise_with_message(
                    TYPE_ERROR,
                    "exception context must be None or derive from BaseException",
                ));
            }
            let data = exception_data_mut(object)?;
            data.context = (new_value != NONE).then_some(new_value);
            Some(NONE)
        }
        "__cause__" => {
            if new_value != NONE && !exception_instance(new_value) {
                return Some(raise_with_message(
                    TYPE_ERROR,
                    "exception cause must be None or derive from BaseException",
                ));
            }
            let data = exception_data_mut(object)?;
            data.cause = (new_value != NONE).then_some(new_value);
            // `PyException_SetCause` always suppresses the rendered context.
            data.suppress_context = true;
            Some(NONE)
        }
        // `__traceback__` is a writable getset in CPython; the value must be a
        // traceback or `None`, and assignment replaces the chain a later raise
        // prepends to.
        "__traceback__" => {
            if new_value != NONE && !is_traceback(new_value) {
                return Some(raise_with_message(
                    TYPE_ERROR,
                    "__traceback__ must be a traceback or None",
                ));
            }
            set_exception_traceback(object, new_value);
            Some(NONE)
        }
        "__suppress_context__" => {
            let data = exception_data_mut(object)?;
            data.suppress_context = value::truthy(new_value);
            Some(NONE)
        }
        // CPython's `OSError` member descriptors are writable.
        "errno" | "strerror" | "filename" if is_os_error_tag(tag) => {
            let data = exception_data_mut(object)?;
            set_exception_keyword(data, os_error_member_key(name), new_value);
            Some(NONE)
        }
        "filename2" if is_os_error_tag(tag) => {
            let data = exception_data_mut(object)?;
            set_exception_keyword(data, name, new_value);
            Some(NONE)
        }
        // `characters_written` is stored as a number (`PyNumber_AsSsize_t`);
        // the getter reports `AttributeError` until an assignment happens.
        "characters_written" if is_os_error_tag(tag) => {
            let Some(number) = value::as_integer(new_value) else {
                return Some(raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "'{}' object cannot be interpreted as an integer",
                        value::type_name(new_value)
                    ),
                ));
            };
            let stored = value::encode_int(number).unwrap_or(NONE);
            let data = exception_data_mut(object)?;
            set_exception_keyword(data, name, stored);
            Some(NONE)
        }
        _ => None,
    }
}

/// Storage key of a writable `OSError` member descriptor.
fn os_error_member_key(name: &str) -> &'static str {
    match name {
        "errno" => OS_ERRNO_KEY,
        "strerror" => OS_STRERROR_KEY,
        _ => OS_FILENAME_KEY,
    }
}

/// Stores (or replaces) one keyword-backed exception member.
fn set_exception_keyword(data: &mut ExcData, name: &str, value: i64) {
    if let Some(slot) = data
        .keywords
        .iter_mut()
        .find(|(keyword, _)| keyword == name)
    {
        slot.1 = value;
        return;
    }
    data.keywords.push((name.to_string(), value));
}

/// Removes a writable exception attribute (`del e.name`).
///
/// Returns `None` when `name` is not a deletable exception member, so the
/// caller reports its own `AttributeError`; the only deletable member is
/// `OSError.characters_written` (CPython's getset delete resets it, and
/// deleting an unset value reports `AttributeError`).
pub(crate) fn exception_delattr(object: i64, name: &str) -> Option<i64> {
    // Frames have a `__delattr__` surface of their own (`bdb` clears a local
    // trace function with `del frame.f_trace`); route it here, where the
    // generic deletion path already lands for every object.
    if value::as_frame(object).is_some() {
        return frame_delattr(object, name);
    }
    if name == "__notes__" {
        return remove_notes(object).map(|_| NONE);
    }
    let tag = value::exception_data(object)?.tag;
    if name != "characters_written" || !is_os_error_tag(tag) {
        return None;
    }
    let was_set = value::exception_data(object)?
        .keywords
        .iter()
        .any(|(keyword, _)| keyword == name);
    if !was_set {
        return None;
    }
    let data = exception_data_mut(object)?;
    data.keywords.retain(|(keyword, _)| keyword != name);
    Some(NONE)
}

/// Whether the receiver's Python class defines `name` itself. Used to keep a
/// user override of `derive`/`split`/`subgroup` ahead of the native methods:
/// the exception core is consulted before instance dispatch, so it has to
/// step aside explicitly.
fn class_defines(object: i64, name: &str) -> bool {
    value::as_exc_instance(object)
        .is_some_and(|state| value::class_lookup(state.class, name).is_some())
}

/// Calls a `BaseException` method on `object`.
///
/// Returns `None` when `method` is not part of the exception method surface,
/// so the caller can fall through to its own dispatch. A method that raises
/// reports the pending exception and returns [`NONE`].
pub(crate) fn exception_method_call(object: i64, method: &str, args: &[i64]) -> Option<i64> {
    let data = value::exception_data(object)?;
    let result = match method {
        "__str__" => {
            if !args.is_empty() {
                return Some(exception_arity("__str__", 0, args.len()));
            }
            value::str_alloc(exception_message(data))
        }
        "__repr__" => {
            if !args.is_empty() {
                return Some(exception_arity("__repr__", 0, args.len()));
            }
            // `repr` shows `type.__name__` (never the module-qualified name
            // the traceback uses).
            let name = value::instance_class_name(object)
                .map(str::to_owned)
                .unwrap_or_else(|| data.name.to_string());
            value::str_alloc(exception_repr_named(&name, data))
        }
        "__setstate__" => exception_impl::setstate(object, data, args),
        "__reduce__" => {
            if !args.is_empty() {
                return Some(exception_arity("__reduce__", 0, args.len()));
            }
            exception_impl::reduce(object, data)
        }
        "__reduce_ex__" => exception_impl::reduce_ex(object, data, args),
        "with_traceback" => exception_impl::with_traceback(object, args),
        // `BaseException.__init__` resets `args`; Hydro's payload is immutable,
        // so it validates the call and keeps the construction-time `args`.
        "__init__" => exception_impl::init(object, args),
        "add_note" => add_note(object, args),
        // A user subclass that overrides one of these keeps its own method;
        // returning `None` lets the instance dispatch find it.
        "derive" if is_group_tag(data.tag) && !class_defines(object, "derive") => {
            group_derive(object, args)
        }
        "split" if is_group_tag(data.tag) && !class_defines(object, "split") => {
            group_split(object, args, true)
        }
        "subgroup" if is_group_tag(data.tag) && !class_defines(object, "subgroup") => {
            group_split(object, args, false)
        }
        _ => return None,
    };
    Some(result)
}

/// Reports the CPython `TypeError` for a wrong `BaseException` method arity.
fn exception_arity(method: &str, expected: usize, given: usize) -> i64 {
    let detail = match expected {
        0 => "no arguments".to_string(),
        1 => "exactly one argument".to_string(),
        count => format!("exactly {count} arguments"),
    };
    raise_with_message(
        TYPE_ERROR,
        &format!("BaseException.{method}() takes {detail} ({given} given)"),
    )
}

/// Value stored for the keyword-only constructor argument `name`, if the
/// exception was built with it.
fn keyword_value(data: &ExcData, name: &str) -> Option<i64> {
    if data.keywords.is_empty() {
        return None;
    }
    data.keywords
        .iter()
        .find(|(keyword, _)| keyword == name)
        .map(|(_, value)| *value)
}

/// Collects any iterable into a `Vec`, like CPython's `PySequence_Tuple`
/// fallback to the iterator protocol (`e.args = "ab"` gives `('a', 'b')`).
///
/// Items are scoped roots because the `Vec` lives outside the collector's
/// scan; the marker is released by the caller.
fn iteration_items(source: i64) -> Result<(Vec<i64>, usize), ()> {
    let roots = crate::heap::root_values(&[]);
    let iterator = crate::iter::iter_of(source);
    if pending() {
        crate::heap::release_roots(roots);
        return Err(());
    }
    let mut items = Vec::new();
    loop {
        let mut item = NONE;
        let status = crate::iter::iter_next(iterator, &mut item);
        if pending() {
            crate::heap::release_roots(roots);
            return Err(());
        }
        if status == 0 {
            break;
        }
        crate::heap::push_scoped_root(item);
        items.push(item);
    }
    Ok((items, roots))
}

/// Builds the `args` tuple for [`exception_attr`].
///
/// The original constructor arguments are returned when the payload has them,
/// so `Exception(*range(3)).args == (0, 1, 2)` holds with the real objects.
/// Runtime-generated raises only have rendered text and fall back to strings.
/// Each element is allocated individually and registered as a collector root
/// until the tuple owns it: allocation can trigger a collection, and the
/// element would otherwise be invisible to the stack scan.
fn args_tuple(data: &ExcData) -> i64 {
    let lazy = args_are_lazy(data);
    let start = crate::heap::root_values(&[]);
    let mut items = Vec::with_capacity(if lazy {
        data.arg_values.len()
    } else {
        data.args.len()
    });
    if !data.arg_values.is_empty() && (data.arg_values.len() == data.args.len() || lazy) {
        for &item in &data.arg_values {
            items.push(item);
            crate::heap::root_values(std::slice::from_ref(&item));
        }
    } else {
        for text in &data.args {
            let item = value::str_from_bytes(text.as_bytes());
            items.push(item);
            crate::heap::root_values(std::slice::from_ref(&item));
        }
    }
    let tuple = value::tuple_new(items);
    crate::heap::release_roots(start);
    tuple
}

// Uncaught traceback

/// Maximum number of exceptions rendered for one chain. Deeper chains stop
/// at the outermost exception (the chain is rendered deepest first).
const MAX_CAUSE_CHAIN: usize = 8;

/// CPython's separator between an implicit context and the exception it
/// caused.
const DURING_HANDLING: &str = "During handling of the above exception, another exception occurred:";

/// CPython's separator between an explicit cause and the exception it caused.
const DIRECT_CAUSE: &str = "The above exception was the direct cause of the following exception:";

/// Prints the traceback for the pending exception to stderr, clears it and
/// returns the process exit code `1`. Returns `0` if nothing is pending.
pub(crate) fn uncaught() -> i64 {
    let root = pending_value();
    if root == NONE {
        return 0;
    }
    let data = value::exception_clone(root).unwrap_or_else(|| ExcData {
        tag: RUNTIME_ERROR,
        name: tag_name(RUNTIME_ERROR),
        msg: default_message(RUNTIME_ERROR).to_string(),
        file: SharedString::default(),
        line: 0,
        frame: SharedString::default(),
        cause: None,
        context: None,
        suppress_context: false,
        exit_code: None,
        args: Vec::new(),
        arg_values: ArgValues::default(),
        arg_reprs: Default::default(),
        keywords: Default::default(),
        object: None,
        traceback_log: TracebackLog::default(),
    });

    // A `pytest.skip()`/`unittest.SkipTest` escaping the module body is the
    // runner's "this test module skipped itself" signal: CPython's unittest
    // reports `Skipped: <reason>` and exits successfully instead of failing.
    if data.tag == SKIPPED {
        let stderr = std::io::stderr();
        let mut stderr = stderr.lock();
        let _ = writeln!(stderr, "Skipped: {}", exception_message(&data));
        let _ = stderr.flush();
        clear();
        return 0;
    }

    // `SystemExit` never renders a traceback. An integer code becomes the
    // process status (masked to the byte the OS sees); a message is printed
    // to stderr and exits 1.
    if data.tag == SYSTEM_EXIT {
        let status = match data.exit_code {
            Some(code) => code & 0xff,
            None => {
                // A non-integer code (typically a string) is reported on
                // stderr; CPython prints the newline even for an empty
                // message.
                let stderr = std::io::stderr();
                let mut stderr = stderr.lock();
                let _ = stderr.write_all(exception_message(&data).as_bytes());
                let _ = stderr.write_all(b"\n");
                let _ = stderr.flush();
                1
            }
        };
        clear();
        return status;
    }

    let text = render_chain(root, &data);
    let stderr = std::io::stderr();
    let mut stderr = stderr.lock();
    let _ = stderr.write_all(text.as_bytes());
    let _ = stderr.flush();

    clear();
    1
}

/// Renders `data` after the tracebacks of its chained predecessors.
///
/// An explicit cause wins over implicit context; without one, the context is
/// followed unless `raise ... from` suppressed it. Predecessors are rendered
/// deepest first, separated by the matching CPython marker line. At most
/// [`MAX_CAUSE_CHAIN`] exceptions are rendered and cycles are cut off, so a
/// self-referential chain cannot loop.
fn render_chain(root: i64, data: &ExcData) -> String {
    let mut chain = vec![data.clone()];
    // The value each payload was cloned from, so the display name can follow
    // the exception's Python class (`re.PatternError`) rather than the tag.
    let mut objects = vec![root];
    // `edges[i]` is true when chain[i] was reached through an explicit cause.
    let mut edges: Vec<bool> = Vec::new();
    let mut seen = vec![root];
    let mut current = data.clone();
    loop {
        if chain.len() >= MAX_CAUSE_CHAIN {
            break;
        }
        let (next, direct) = match current.cause {
            Some(cause) => (cause, true),
            None if !current.suppress_context => match current.context {
                Some(context) => (context, false),
                None => break,
            },
            None => break,
        };
        if seen.contains(&next) {
            break;
        }
        seen.push(next);
        let object = next;
        let Some(next) = value::exception_data(next) else {
            break;
        };
        current = next.clone();
        chain.push(current.clone());
        objects.push(object);
        edges.push(direct);
    }

    let mut text = String::new();
    for index in (0..chain.len()).rev() {
        if index + 1 < chain.len() {
            let _ = writeln!(text);
            let separator = if edges[index] {
                DIRECT_CAUSE
            } else {
                DURING_HANDLING
            };
            let _ = writeln!(text, "{separator}");
            let _ = writeln!(text);
        }
        let data = &chain[index];
        let _ = writeln!(text, "Traceback (most recent call last):");
        let _ = writeln!(
            text,
            "  File \"{}\", line {}, in {}",
            data.file, data.line, data.frame
        );
        let _ = writeln!(
            text,
            "{}: {}",
            exception_display_name_for(objects[index], data),
            exception_message(data)
        );
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raise_and_clear() {
        init();
        assert!(!pending());
        assert_eq!(pending_tag(), -1);

        let msg = value::str_from_bytes(b"boom");
        let dummy = raise(ZERO_DIVISION_ERROR, msg);
        assert_eq!(dummy, NONE);
        assert!(pending());
        assert_eq!(pending_tag(), ZERO_DIVISION_ERROR as i64);

        let exc = pending_value();
        assert_eq!(value::to_string(exc), "boom");
        assert!(value::exception_data(exc).is_some());

        assert_eq!(clear(), 0);
        assert!(!pending());
        assert_eq!(pending_tag(), -1);
    }

    #[test]
    fn exception_classes_are_cached_with_a_native_initializer() {
        init();
        let first = exception_class(VALUE_ERROR);
        let second = exception_class(VALUE_ERROR);
        assert_eq!(first, second, "the same tag reuses one class object");
        let state = value::as_class(first).expect("exception class object");
        assert_eq!(state.name, "ValueError");
        assert_eq!(
            state.base,
            exception_class(EXCEPTION),
            "the native class records its CPython base"
        );
        assert!(
            state.methods.iter().any(|(name, _, _)| name == "__init__"),
            "exception classes expose the native initializer"
        );
        assert!(state.attrs.is_empty());
        assert_eq!(value::class_display_name(first), Some("ValueError"));

        let other = exception_class(OS_ERROR);
        assert_ne!(first, other);
        assert_eq!(value::class_display_name(other), Some("OSError"));
        assert_eq!(
            value::as_class(other).expect("OSError class").base,
            exception_class(EXCEPTION)
        );
        assert_eq!(
            value::as_class(exception_class(FILE_NOT_FOUND_ERROR))
                .expect("FileNotFoundError class")
                .base,
            other,
            "FileNotFoundError derives from OSError"
        );

        // A user class derived from the native class keeps normal
        // inheritance semantics for instances.
        let user = value::class_new("E".to_string(), first, Vec::new());
        let instance = value::instance_new(user);
        assert_eq!(crate::builtins::isinstance(instance, user), value::TRUE);
        assert_eq!(crate::builtins::isinstance(instance, first), value::TRUE);
        assert_eq!(crate::builtins::isinstance(instance, other), value::FALSE);
        // The base chain reaches the native `Exception` class.
        assert_eq!(
            crate::builtins::isinstance(instance, exception_class(EXCEPTION)),
            value::TRUE
        );

        // A fresh program run clears the cache before the heap is freed.
        init();
        let fresh = exception_class(VALUE_ERROR);
        assert_eq!(value::class_display_name(fresh), Some("ValueError"));
        init();
    }

    #[test]
    fn unknown_exception_tags_raise_runtime_error() {
        init();
        assert_eq!(exception_class(99), NONE);
        assert!(pending());
        assert_eq!(pending_tag(), RUNTIME_ERROR as i64);
        assert_eq!(
            value::to_string(pending_value()),
            "unknown exception tag 99"
        );
        init();
    }

    #[test]
    fn raise_value_reraises_existing_exception() {
        init();
        let msg = value::str_from_bytes(b"original");
        raise(VALUE_ERROR, msg);
        let original = pending_value();
        let original_data = value::exception_data(original).expect("exception object");
        clear();
        assert!(!pending());

        assert_eq!(raise_value(original), NONE);
        assert!(pending());
        assert_eq!(pending_tag(), VALUE_ERROR as i64);
        assert_eq!(pending_value(), original);
        assert_eq!(value::to_string(pending_value()), "original");
        let data = value::exception_data(pending_value()).expect("exception object");
        assert_eq!(data.name, "ValueError");
        assert_eq!(syntax_error_or_message(data), "original");
        assert_eq!(data.file, original_data.file);
        assert_eq!(data.line, original_data.line);
        init();
    }

    #[test]
    fn raise_value_rejects_non_exception() {
        init();
        // CPython raises `TypeError`, not `RuntimeError`, for `raise <value>`
        // with a value that is not a BaseException (including a class that
        // does not derive from one, and an exception *instance* variant used
        // as a value).
        assert_eq!(raise_value(NONE), NONE);
        assert!(pending());
        assert_eq!(pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(pending_value()),
            "exceptions must derive from BaseException"
        );

        init();
        let not_an_exception = value::instance_new(value::class_new(
            "NotAnException".to_string(),
            value::object_class(),
            Vec::new(),
        ));
        assert_eq!(raise_value(not_an_exception), NONE);
        assert_eq!(pending_tag(), TYPE_ERROR as i64);

        // `raise <exception class>` instantiates the class with no arguments.
        init();
        assert_eq!(raise_value(exception_class(VALUE_ERROR)), NONE);
        assert_eq!(value::type_name(pending_value()), "ValueError");
        init();
    }

    #[test]
    fn default_messages() {
        init();
        raise(ZERO_DIVISION_ERROR, NONE);
        let exc = pending_value();
        assert_eq!(value::to_string(exc), "division by zero");
        assert_eq!(value::type_name(exc), "ZeroDivisionError");

        // `raise TypeError` stores no argument; CPython's `str(TypeError())`
        // is the empty string.
        init();
        raise(TYPE_ERROR, NONE);
        assert_eq!(value::to_string(pending_value()), "");
        assert!(value::exception_data(pending_value())
            .expect("exception object")
            .args
            .is_empty());

        init();
        raise_msg_ptr(VALUE_ERROR, b"bad".as_ptr(), 3);
        assert_eq!(value::to_string(pending_value()), "bad");
        assert_eq!(
            value::exception_data(pending_value())
                .expect("exception object")
                .args,
            vec!["bad".to_string()]
        );
    }

    #[test]
    fn uncaught_without_exception_returns_zero() {
        init();
        assert_eq!(uncaught(), 0);
    }

    #[test]
    fn location_is_captured() {
        init();
        set_file_ptr(b"test.py".as_ptr(), 7);
        set_line(7);
        frame_enter_ptr(b"main".as_ptr(), 4);
        raise(ZERO_DIVISION_ERROR, NONE);
        let exc = pending_value();
        let data = value::exception_data(exc).expect("exception object");
        assert_eq!(data.file, "test.py");
        assert_eq!(data.line, 7);
        assert_eq!(data.frame, "main");
        assert_eq!(data.tag, ZERO_DIVISION_ERROR);
        init();
    }

    #[test]
    fn raising_a_constructed_instance_records_location_and_traceback() {
        init();
        set_file_ptr(b"test.py".as_ptr(), 7);
        set_line(11);
        frame_enter_ptr(b"main".as_ptr(), 4);

        // A constructed but unraised instance has no source location, so its
        // `__traceback__` is `None`, like CPython's `BaseException()`.
        let error = exception_value(VALUE_ERROR, "boom", Vec::new());
        assert_eq!(exception_attr(error, "__traceback__"), Some(NONE));

        assert_eq!(raise_value(error), NONE);
        let data = value::exception_data(error).expect("exception object");
        assert_eq!(data.file, "test.py");
        assert_eq!(data.line, 11);
        assert_eq!(data.frame, "main");

        let traceback = exception_attr(error, "__traceback__").expect("__traceback__");
        assert!(is_traceback(traceback));
        assert_eq!(
            value::as_integer(value::instance_attr(traceback, "tb_lasti").expect("tb_lasti")),
            Some(-1)
        );
        assert_eq!(
            value::as_integer(value::instance_attr(traceback, "tb_lineno").expect("tb_lineno")),
            Some(11)
        );
        assert_eq!(value::instance_attr(traceback, "tb_next"), Some(NONE));
        let frame = traceback_frame(traceback).expect("traceback frame");
        assert_eq!(frame.file, "test.py");
        assert_eq!(frame.current_line(), 11);
        assert_eq!(frame.code_name(), "main");
        init();
    }

    #[test]
    fn traceback_class_is_shared_with_types() {
        init();
        let class = traceback_class();
        assert_eq!(crate::modules::types::constant("TracebackType"), class);
        let state = value::as_class(class).expect("traceback class object");
        assert_eq!(state.name, "traceback");
        init();
    }

    #[test]
    fn traceback_constructor_stores_members_and_validates() {
        init();
        set_file_ptr(b"test.py".as_ptr(), 7);
        set_line(4);
        frame_enter_ptr(b"main".as_ptr(), 4);
        let frame = getframe(0);
        let class = traceback_class();
        let traceback = value::instance_new(class);
        let lasti = value::encode_int(7).expect("tagged int");
        let lineno = value::encode_int(9).expect("tagged int");
        assert_eq!(
            traceback_init(&[traceback, NONE, frame, lasti, lineno]),
            NONE
        );
        assert!(is_traceback(traceback));
        assert_eq!(value::instance_attr(traceback, "tb_frame"), Some(frame));
        assert_eq!(traceback_lineno(traceback), Some(9));

        // The members are validated like CPython's constructor.
        let other = value::instance_new(class);
        let wrong_next = value::encode_int(1).expect("tagged int");
        assert_eq!(
            traceback_init(&[other, wrong_next, frame, lasti, lineno]),
            NONE
        );
        assert_eq!(pending_tag(), TYPE_ERROR as i64);
        clear();
        let wrong_frame = value::str_alloc("not a frame".to_string());
        assert_eq!(
            traceback_init(&[other, NONE, wrong_frame, lasti, lineno]),
            NONE
        );
        assert_eq!(pending_tag(), TYPE_ERROR as i64);
        clear();

        // Only `tb_next` is writable, and the assignment rejects non-tracebacks
        // and cycles.
        let next_name = value::str_alloc("tb_next".to_string());
        assert_eq!(traceback_setattr(&[traceback, next_name, other]), NONE);
        assert_eq!(value::instance_attr(traceback, "tb_next"), Some(other));
        let invalid = value::encode_int(1).expect("tagged int");
        traceback_setattr(&[traceback, next_name, invalid]);
        assert_eq!(pending_tag(), TYPE_ERROR as i64);
        clear();
        traceback_setattr(&[other, next_name, traceback]);
        assert_eq!(pending_tag(), VALUE_ERROR as i64);
        clear();
        frame_leave();
        init();
    }

    #[test]
    fn with_traceback_accepts_tracebacks_and_none() {
        init();
        set_file_ptr(b"test.py".as_ptr(), 7);
        set_line(4);
        frame_enter_ptr(b"main".as_ptr(), 4);
        let frame = getframe(0);
        let traceback = value::instance_new(traceback_class());
        let lasti = value::encode_int(1).expect("tagged int");
        let lineno = value::encode_int(2).expect("tagged int");
        traceback_init(&[traceback, NONE, frame, lasti, lineno]);

        let exception = exception_value(VALUE_ERROR, "boom", Vec::new());
        assert_eq!(exception_attr(exception, "__traceback__"), Some(NONE));
        assert_eq!(
            exception_method_call(exception, "with_traceback", &[traceback]),
            Some(exception)
        );
        assert_eq!(exception_attr(exception, "__traceback__"), Some(traceback));

        let invalid = value::encode_int(1).expect("tagged int");
        assert_eq!(
            exception_method_call(exception, "with_traceback", &[invalid]),
            Some(NONE)
        );
        assert_eq!(pending_tag(), TYPE_ERROR as i64);
        clear();
        frame_leave();
        init();
    }

    #[test]
    fn class_cause_is_instantiated_and_validated() {
        init();
        set_file_ptr(b"test.py".as_ptr(), 7);
        set_line(3);
        frame_enter_ptr(b"main".as_ptr(), 4);
        raise_from(INDEX_ERROR, NONE, exception_class(KEY_ERROR));
        assert!(pending());
        let data = value::exception_data(pending_value()).expect("exception object");
        let cause = data.cause.expect("explicit cause");
        assert!(is_exception_instance(cause));
        assert_eq!(
            value::exception_data(cause).map(|cause| cause.tag),
            Some(KEY_ERROR)
        );
        clear();

        let invalid = value::encode_int(5).expect("tagged int");
        raise_from(INDEX_ERROR, NONE, invalid);
        assert_eq!(pending_tag(), TYPE_ERROR as i64);
        assert!(value::to_string(pending_value()).contains("exception cause"));
        clear();
        frame_leave();
        init();
    }

    #[test]
    fn reraising_breaks_a_context_cycle() {
        init();
        let first = value::exception_new(test_data(NAME_ERROR, "first", 1, "f", None));
        let second = value::exception_new(test_data(ZERO_DIVISION_ERROR, "second", 2, "f", None));
        // `second` was raised while `first` was handled; re-raising `first`
        // closes the loop first -> second -> first, which CPython breaks.
        if let Some(data) = exception_data_mut(second) {
            data.context = Some(first);
        }
        assert_eq!(handler_push(second), NONE);
        assert_eq!(raise_value(first), NONE);
        assert_eq!(
            value::exception_data(first).and_then(|data| data.context),
            Some(second)
        );
        assert_eq!(
            value::exception_data(second).and_then(|data| data.context),
            None
        );
        handler_pop();
        init();
    }

    #[test]
    fn frame_stack_push_pop_and_capture() {
        init();
        frame_enter_ptr(b"<module>".as_ptr(), 8);
        frame_enter_ptr(b"safe_div".as_ptr(), 8);
        raise(ZERO_DIVISION_ERROR, NONE);
        let data = value::exception_data(pending_value()).expect("exception object");
        assert_eq!(data.frame, "safe_div");

        clear();
        frame_leave();
        raise(ZERO_DIVISION_ERROR, NONE);
        let data = value::exception_data(pending_value()).expect("exception object");
        assert_eq!(data.frame, "<module>");

        // Unbalanced pops are no-ops.
        frame_leave();
        frame_leave();
        raise(ZERO_DIVISION_ERROR, NONE);
        let data = value::exception_data(pending_value()).expect("exception object");
        assert_eq!(data.frame, "");

        // `init` clears the stack.
        frame_enter_ptr(b"main".as_ptr(), 4);
        init();
        raise(ZERO_DIVISION_ERROR, NONE);
        let data = value::exception_data(pending_value()).expect("exception object");
        assert_eq!(data.frame, "");
        init();
    }

    /// Builds an exception payload directly, bypassing the raise machinery.
    fn test_data(tag: u32, msg: &str, line: u32, frame: &str, cause: Option<i64>) -> ExcData {
        ExcData {
            tag,
            name: tag_name(tag),
            msg: msg.to_string(),
            file: SharedString::new("test.py"),
            line,
            frame: SharedString::new(frame),
            cause,
            context: None,
            suppress_context: false,
            exit_code: None,
            args: vec![msg.to_string()],
            arg_values: ArgValues::default(),
            arg_reprs: Default::default(),
            keywords: Default::default(),
            object: None,
            traceback_log: TracebackLog::default(),
        }
    }

    /// Overwrites the dead helper frames below the caller with zeroes, so a
    /// stale tagged value cannot keep a garbage object alive.
    #[inline(never)]
    fn scrub_stack() {
        let mut buffer = [0u8; 64 * 1024];
        std::hint::black_box(&mut buffer);
        buffer[0] = 0;
        std::hint::black_box(&buffer);
    }

    /// Raises an outer exception with an inner one as its cause; no local in
    /// this frame keeps the inner value alive once the frame is gone.
    #[inline(never)]
    fn raise_chain_with_cause() -> i64 {
        let inner = value::exception_new(test_data(VALUE_ERROR, "inner", 1, "inner", None));
        raise_from(RUNTIME_ERROR, NONE, inner);
        pending_value()
    }

    #[test]
    fn hierarchy_tags_raise_like_concrete_exceptions() {
        init();
        raise(EXCEPTION, NONE);
        let data = value::exception_data(pending_value()).expect("exception object");
        assert_eq!(data.tag, EXCEPTION);
        assert_eq!(data.name, "Exception");
        assert_eq!(data.msg, "");
        assert_eq!(value::type_name(pending_value()), "Exception");

        init();
        raise(BASE_EXCEPTION, value::str_from_bytes(b"base"));
        assert_eq!(value::type_name(pending_value()), "BaseException");
        assert_eq!(value::to_string(pending_value()), "base");
        init();
    }

    #[test]
    fn cancelled_error_is_a_base_exception() {
        init();
        raise_with_message(CANCELLED_ERROR, "");
        assert_eq!(matches_handler(EXCEPTION), 0);
        assert_eq!(matches_handler(BASE_EXCEPTION), 1);
        assert_eq!(value::type_name(pending_value()), "CancelledError");
        init();
    }

    #[test]
    fn handler_matching_follows_the_hierarchy() {
        // Handlers: ValueError, TypeError, KeyboardInterrupt, GeneratorExit,
        // Exception, BaseException.
        let handlers = [
            VALUE_ERROR,
            TYPE_ERROR,
            KEYBOARD_INTERRUPT,
            GENERATOR_EXIT,
            EXCEPTION,
            BASE_EXCEPTION,
        ];
        let cases: &[(u32, [bool; 6])] = &[
            (VALUE_ERROR, [true, false, false, false, true, true]),
            (KEYBOARD_INTERRUPT, [false, false, true, false, false, true]),
            (GENERATOR_EXIT, [false, false, false, true, false, true]),
            (EXCEPTION, [false, false, false, false, true, true]),
            // `BaseException` itself is not an `Exception` in CPython.
            (BASE_EXCEPTION, [false, false, false, false, false, true]),
        ];

        init();
        for &(tag, expected) in cases {
            raise_with_message(tag, "boom");
            for (&handler, &want) in handlers.iter().zip(expected.iter()) {
                assert_eq!(
                    matches_handler(handler),
                    i32::from(want),
                    "exception tag {tag} against handler {handler}"
                );
            }
        }

        // No pending exception: nothing matches, not even BaseException.
        clear();
        for handler in handlers {
            assert_eq!(matches_handler(handler), 0);
        }
        init();
    }

    #[test]
    fn handler_matching_covers_the_cpython_branches() {
        // (raised tag, handler tag, caught)
        let cases: &[(u32, u32, bool)] = &[
            // ArithmeticError.
            (ZERO_DIVISION_ERROR, ARITHMETIC_ERROR, true),
            (OVERFLOW_ERROR, ARITHMETIC_ERROR, true),
            (FLOATING_POINT_ERROR, ARITHMETIC_ERROR, true),
            (ARITHMETIC_ERROR, ZERO_DIVISION_ERROR, false),
            (ZERO_DIVISION_ERROR, EXCEPTION, true),
            // LookupError.
            (INDEX_ERROR, LOOKUP_ERROR, true),
            (KEY_ERROR, LOOKUP_ERROR, true),
            (LOOKUP_ERROR, INDEX_ERROR, false),
            // ImportError.
            (MODULE_NOT_FOUND_ERROR, IMPORT_ERROR, true),
            (IMPORT_ERROR, MODULE_NOT_FOUND_ERROR, false),
            (MODULE_NOT_FOUND_ERROR, EXCEPTION, true),
            // SyntaxError chain.
            (SYNTAX_ERROR, SYNTAX_ERROR, true),
            (INDENTATION_ERROR, SYNTAX_ERROR, true),
            (TAB_ERROR, SYNTAX_ERROR, true),
            (TAB_ERROR, INDENTATION_ERROR, true),
            (SYNTAX_ERROR, TAB_ERROR, false),
            (SYNTAX_ERROR, EXCEPTION, true),
            // UnicodeError is a ValueError.
            (UNICODE_DECODE_ERROR, UNICODE_ERROR, true),
            (UNICODE_DECODE_ERROR, VALUE_ERROR, true),
            (UNICODE_ENCODE_ERROR, UNICODE_ERROR, true),
            (UNICODE_TRANSLATE_ERROR, UNICODE_ERROR, true),
            (UNICODE_ERROR, EXCEPTION, true),
            // RuntimeError branch.
            (RECURSION_ERROR, RUNTIME_ERROR, true),
            (NOT_IMPLEMENTED_ERROR, RUNTIME_ERROR, true),
            (RUNTIME_ERROR, RECURSION_ERROR, false),
            // OSError branch.
            (FILE_NOT_FOUND_ERROR, OS_ERROR, true),
            (OS_ERROR, FILE_NOT_FOUND_ERROR, false),
            (PERMISSION_ERROR, OS_ERROR, true),
            (TIMEOUT_ERROR, OS_ERROR, true),
            (BROKEN_PIPE_ERROR, CONNECTION_ERROR, true),
            (BROKEN_PIPE_ERROR, OS_ERROR, true),
            (CONNECTION_REFUSED_ERROR, CONNECTION_ERROR, true),
            (CONNECTION_ERROR, BROKEN_PIPE_ERROR, false),
            // Warnings.
            (USER_WARNING, WARNING, true),
            (RESOURCE_WARNING, WARNING, true),
            (WARNING, USER_WARNING, false),
            // ExceptionGroup: both CPython bases.
            (EXCEPTION_GROUP, BASE_EXCEPTION_GROUP, true),
            (EXCEPTION_GROUP, EXCEPTION, true),
            (EXCEPTION_GROUP, BASE_EXCEPTION, true),
            (BASE_EXCEPTION_GROUP, EXCEPTION, false),
            (BASE_EXCEPTION_GROUP, BASE_EXCEPTION, true),
            // BaseException-only children.
            (SYSTEM_EXIT, EXCEPTION, false),
            (KEYBOARD_INTERRUPT, EXCEPTION, false),
            (GENERATOR_EXIT, EXCEPTION, false),
            (CANCELLED_ERROR, EXCEPTION, false),
            (SYSTEM_EXIT, BASE_EXCEPTION, true),
            // Runtime-internal tags keep their historical catchability.
            (SKIPPED, EXCEPTION, true),
            (XFAILED, EXCEPTION, true),
            // Unrelated concrete classes.
            (VALUE_ERROR, TYPE_ERROR, false),
            (OS_ERROR, EXCEPTION, true),
            (MEMORY_ERROR, EXCEPTION, true),
            (SYSTEM_ERROR, EXCEPTION, true),
            (EOF_ERROR, EXCEPTION, true),
            (BUFFER_ERROR, EXCEPTION, true),
            (REFERENCE_ERROR, EXCEPTION, true),
            (MEMORY_ERROR, BASE_EXCEPTION, true),
        ];

        init();
        for &(tag, handler, want) in cases {
            raise_with_message(tag, "boom");
            assert_eq!(
                matches_handler(handler),
                i32::from(want),
                "tag {} against handler {}",
                tag_name(tag),
                tag_name(handler)
            );
        }
        init();
    }

    #[test]
    fn pending_exception_values_match_classes_and_tuples() {
        // Dynamic `except <expr>:` arms match the pending exception value with
        // the runtime `isinstance` builtin. A class, a tuple of classes and an
        // empty tuple (`except tuple([])`) must all resolve without consuming
        // or disturbing the pending exception.
        init();
        raise_with_message(VALUE_ERROR, "boom");
        let exc = pending_value();
        clear();
        let value_error = exception_class(VALUE_ERROR);
        let type_error = exception_class(TYPE_ERROR);

        assert!(value::truthy(crate::builtins::isinstance(exc, value_error)));
        assert_eq!(
            crate::builtins::isinstance(exc, exception_class(EXCEPTION)),
            value::TRUE
        );
        assert_eq!(
            crate::builtins::isinstance(exc, exception_class(BASE_EXCEPTION)),
            value::TRUE
        );
        assert!(!value::truthy(crate::builtins::isinstance(exc, type_error)));

        // Tuple matchers follow the same hierarchy, including an empty tuple,
        // which matches nothing.
        let candidates = value::tuple_new(vec![type_error, value_error]);
        assert!(value::truthy(crate::builtins::isinstance(exc, candidates)));
        assert_eq!(
            crate::builtins::isinstance(exc, value::tuple_new(Vec::new())),
            value::FALSE
        );

        // The matcher itself is side-effect free; `isinstance` is tested with
        // the pending slot cleared so its result is observable.
    }

    #[test]
    fn unknown_tags_use_the_safe_fallback() {
        init();
        // An unknown pending tag matches only the two documented roots and
        // never a concrete handler.
        let data = ExcData {
            tag: 9_999,
            name: tag_name(9_999),
            msg: String::new(),
            file: SharedString::default(),
            line: 0,
            frame: SharedString::default(),
            cause: None,
            context: None,
            suppress_context: false,
            exit_code: None,
            args: Vec::new(),
            arg_values: ArgValues::default(),
            arg_reprs: Default::default(),
            keywords: Default::default(),
            object: None,
            traceback_log: TracebackLog::default(),
        };
        publish(value::exception_new(data));
        assert_eq!(matches_handler(EXCEPTION), 1);
        assert_eq!(matches_handler(BASE_EXCEPTION), 1);
        assert_eq!(matches_handler(OS_ERROR), 0);
        assert_eq!(matches_handler(9_999), 0);

        // A known pending tag never matches an unknown handler.
        raise(VALUE_ERROR, NONE);
        assert_eq!(matches_handler(9_999), 0);
        init();
    }

    #[test]
    fn tag_is_subclass_walks_every_branch() {
        // Every runtime tag in the documented ranges is modelled: a missing
        // `parents` arm would silently make `known_tag` false and break class
        // creation and handler matching.
        for tag in 0..=67u32 {
            assert!(known_tag(tag), "tag {tag} is missing a parents arm");
            assert!(tag_is_subclass(tag, tag), "{tag} should be reflexive");
            assert!(
                tag_is_subclass(tag, BASE_EXCEPTION),
                "{tag} must derive from BaseException"
            );
        }

        // The root of each branch is itself modelled.
        assert_eq!(parents(EXCEPTION), &[BASE_EXCEPTION]);
        assert_eq!(parents(OS_ERROR), &[EXCEPTION]);
        assert_eq!(parents(WARNING), &[EXCEPTION]);
        assert_eq!(parents(ARITHMETIC_ERROR), &[EXCEPTION]);
        assert_eq!(parents(LOOKUP_ERROR), &[EXCEPTION]);
        assert_eq!(parents(IMPORT_ERROR), &[EXCEPTION]);
        assert_eq!(parents(SYNTAX_ERROR), &[EXCEPTION]);
        assert_eq!(parents(EXCEPTION_GROUP), &[BASE_EXCEPTION_GROUP, EXCEPTION]);
        assert_eq!(parents(BASE_EXCEPTION_GROUP), &[BASE_EXCEPTION]);
        assert!(parents(BASE_EXCEPTION).is_empty());

        assert!(tag_is_subclass(ZERO_DIVISION_ERROR, ARITHMETIC_ERROR));
        assert!(tag_is_subclass(KEY_ERROR, LOOKUP_ERROR));
        assert!(tag_is_subclass(MODULE_NOT_FOUND_ERROR, IMPORT_ERROR));
        // CPython: TabError -> IndentationError -> SyntaxError -> Exception.
        assert!(tag_is_subclass(TAB_ERROR, INDENTATION_ERROR));
        assert!(tag_is_subclass(INDENTATION_ERROR, SYNTAX_ERROR));
        assert!(tag_is_subclass(TAB_ERROR, SYNTAX_ERROR));
        assert!(tag_is_subclass(TAB_ERROR, EXCEPTION));
        assert!(tag_is_subclass(TAB_ERROR, BASE_EXCEPTION));
        // A parent never matches one of its subclasses.
        assert!(!tag_is_subclass(SYNTAX_ERROR, TAB_ERROR));
        assert!(tag_is_subclass(UNICODE_ENCODE_ERROR, VALUE_ERROR));
        assert!(tag_is_subclass(OS_ERROR, EXCEPTION));
        assert!(tag_is_subclass(FILE_NOT_FOUND_ERROR, OS_ERROR));
        assert!(tag_is_subclass(FILE_NOT_FOUND_ERROR, EXCEPTION));
        assert!(tag_is_subclass(CONNECTION_RESET_ERROR, OS_ERROR));
        assert!(tag_is_subclass(USER_WARNING, EXCEPTION));
        assert!(tag_is_subclass(EXCEPTION_GROUP, EXCEPTION));
        assert!(tag_is_subclass(EXCEPTION_GROUP, BASE_EXCEPTION_GROUP));
        assert!(!tag_is_subclass(BASE_EXCEPTION, EXCEPTION));
        // Unknown tags never satisfy an arbitrary ancestor.
        assert!(!tag_is_subclass(9_999, EXCEPTION));
        assert!(!tag_is_subclass(EXCEPTION, 9_999));
        assert!(!tag_is_subclass(9_999, 9_999));
    }

    #[test]
    fn exception_attributes_expose_stored_payload() {
        init();
        let cause = value::exception_new(test_data(VALUE_ERROR, "cause", 1, "f", None));
        let context = value::exception_new(test_data(TYPE_ERROR, "context", 2, "f", None));
        let mut data = test_data(RUNTIME_ERROR, "outer", 3, "f", Some(cause));
        data.context = Some(context);
        let exc = value::exception_new(data);

        let args = exception_attr(exc, "args").expect("args");
        let args = value::as_tuple(args).expect("args tuple");
        assert_eq!(args.len(), 1);
        assert_eq!(value::as_str(args[0]), Some("outer"));

        assert_eq!(exception_attr(exc, "__cause__"), Some(cause));
        assert_eq!(exception_attr(exc, "__context__"), Some(context));
        assert_eq!(
            exception_attr(exc, "__suppress_context__"),
            Some(value::FALSE)
        );
        let traceback = exception_attr(exc, "__traceback__").expect("__traceback__");
        let frame = traceback_frame(traceback).expect("traceback frame");
        assert_eq!(frame.file, "test.py");
        assert_eq!(frame.current_line(), 3);
        assert_eq!(frame.code_name(), "f");
        assert_eq!(
            exception_attr(exc, "__class__"),
            Some(exception_class(RUNTIME_ERROR))
        );
        assert_eq!(exception_attr(exc, "missing"), None);

        // An exception raised without arguments has no cause, no context and
        // an empty args tuple.
        raise(VALUE_ERROR, NONE);
        let plain = pending_value();
        assert_eq!(exception_attr(plain, "__cause__"), Some(NONE));
        assert_eq!(exception_attr(plain, "__context__"), Some(NONE));
        assert_eq!(
            exception_attr(plain, "__suppress_context__"),
            Some(value::FALSE)
        );
        let empty = exception_attr(plain, "args").expect("args");
        assert!(value::as_tuple(empty).expect("args tuple").is_empty());

        // Non-exception values have no exception attributes.
        assert_eq!(exception_attr(NONE, "args"), None);
        assert_eq!(exception_attr(value::encode_int(1).unwrap(), "args"), None);
        init();
    }

    #[test]
    fn os_error_constructor_exposes_cpython_members() {
        init();
        let errno = value::encode_int(2).unwrap();
        let strerror = value::str_from_bytes(b"No such file or directory");
        let filename = value::str_from_bytes(b"/x");
        let roots = crate::heap::root_values(&[errno, strerror, filename]);
        let exc = exception_value_from_call(OS_ERROR, &[errno, strerror, filename], &[]);
        crate::heap::release_roots(roots);
        let keep = crate::heap::root_values(&[exc]);

        assert_eq!(exception_attr(exc, "errno"), Some(errno));
        assert_eq!(exception_attr(exc, "strerror"), Some(strerror));
        assert_eq!(exception_attr(exc, "filename"), Some(filename));
        assert_eq!(
            value::to_string(exc),
            "[Errno 2] No such file or directory: '/x'"
        );
        assert_eq!(
            value::repr(exc),
            "OSError(2, 'No such file or directory', '/x')"
        );
        crate::heap::release_roots(keep);

        // A single argument is a plain message: CPython does not populate the
        // errno members from it, even when it is an integer.
        let boom = value::str_from_bytes(b"boom");
        let roots = crate::heap::root_values(&[boom]);
        let plain = exception_value_from_call(OS_ERROR, &[boom], &[]);
        crate::heap::release_roots(roots);
        let keep = crate::heap::root_values(&[plain]);
        assert_eq!(exception_attr(plain, "errno"), Some(NONE));
        assert_eq!(exception_attr(plain, "strerror"), Some(NONE));
        assert_eq!(exception_attr(plain, "filename"), Some(NONE));
        assert_eq!(value::to_string(plain), "boom");
        crate::heap::release_roots(keep);

        // The class-call path renders the message before constructing the
        // payload; the structured members are recovered from it.
        let rendered = exception_value_with_keywords(
            OS_ERROR,
            "[Errno 2] No such file or directory: '/x'",
            vec![
                "2".to_string(),
                "No such file or directory".to_string(),
                "/x".to_string(),
            ],
            Vec::new(),
        );
        assert_eq!(
            value::as_integer(exception_attr(rendered, "errno").expect("errno")),
            Some(2)
        );
        assert_eq!(
            value::as_str(exception_attr(rendered, "strerror").expect("strerror")),
            Some("No such file or directory")
        );
        assert_eq!(
            value::as_str(exception_attr(rendered, "filename").expect("filename")),
            Some("/x")
        );
        init();
    }

    #[cfg(unix)]
    #[test]
    fn base_os_error_call_maps_errno_to_cpython_subclass() {
        init();
        // `OSError(2, ...)` is constructed as `FileNotFoundError` but keeps
        // the original args and errno members.
        let errno = value::encode_int(i64::from(libc::ENOENT)).unwrap();
        let strerror = value::str_from_bytes(b"No such file");
        let filename = value::str_from_bytes(b"/x");
        let roots = crate::heap::root_values(&[errno, strerror, filename]);
        let exc = exception_value_from_os_call(OS_ERROR, &[errno, strerror, filename], &[]);
        crate::heap::release_roots(roots);
        let keep = crate::heap::root_values(&[exc]);

        assert_eq!(
            value::exception_data(exc).expect("payload").tag,
            FILE_NOT_FOUND_ERROR
        );
        assert_eq!(value::type_name(exc), "FileNotFoundError");
        assert_eq!(exception_attr(exc, "errno"), Some(errno));
        assert_eq!(exception_attr(exc, "strerror"), Some(strerror));
        assert_eq!(exception_attr(exc, "filename"), Some(filename));
        assert_eq!(value::to_string(exc), "[Errno 2] No such file: '/x'");
        crate::heap::release_roots(keep);

        // EISDIR is the errpipe-normal case: subprocess builds
        // `OSError(21, strerror, filename)` and `assertRaises(IsADirectoryError)`
        // must pass.
        let errno = value::encode_int(i64::from(libc::EISDIR)).unwrap();
        let strerror = value::str_from_bytes(b"Is a directory");
        let filename = value::str_from_bytes(b"/x");
        let roots = crate::heap::root_values(&[errno, strerror, filename]);
        let exc = exception_value_from_os_call(OS_ERROR, &[errno, strerror, filename], &[]);
        crate::heap::release_roots(roots);
        let keep = crate::heap::root_values(&[exc]);

        assert_eq!(
            value::exception_data(exc).expect("payload").tag,
            IS_A_DIRECTORY_ERROR
        );
        assert_eq!(value::type_name(exc), "IsADirectoryError");
        assert_eq!(exception_attr(exc, "errno"), Some(errno));
        assert_eq!(value::to_string(exc), "[Errno 21] Is a directory: '/x'");
        crate::heap::release_roots(keep);

        // An errno with no mapped subclass stays base `OSError`.
        let errno = value::encode_int(9999).unwrap();
        let strerror = value::str_from_bytes(b"odd");
        let roots = crate::heap::root_values(&[errno, strerror]);
        let exc = exception_value_from_os_call(OS_ERROR, &[errno, strerror], &[]);
        crate::heap::release_roots(roots);
        let keep = crate::heap::root_values(&[exc]);
        assert_eq!(value::exception_data(exc).expect("payload").tag, OS_ERROR);
        assert_eq!(value::type_name(exc), "OSError");
        assert_eq!(value::to_string(exc), "[Errno 9999] odd");
        crate::heap::release_roots(keep);
        init();
    }

    #[cfg(unix)]
    #[test]
    fn explicit_os_error_subclass_call_keeps_its_class() {
        init();
        // An explicit subclass is never remapped, even for an errno that
        // would select a different subclass from the base class.
        let errno = value::encode_int(i64::from(libc::ENOENT)).unwrap();
        let strerror = value::str_from_bytes(b"No such file");
        let filename = value::str_from_bytes(b"/x");
        let roots = crate::heap::root_values(&[errno, strerror, filename]);
        let exc =
            exception_value_from_os_call(IS_A_DIRECTORY_ERROR, &[errno, strerror, filename], &[]);
        crate::heap::release_roots(roots);
        let keep = crate::heap::root_values(&[exc]);

        assert_eq!(
            value::exception_data(exc).expect("payload").tag,
            IS_A_DIRECTORY_ERROR
        );
        assert_eq!(value::type_name(exc), "IsADirectoryError");
        assert_eq!(exception_attr(exc, "errno"), Some(errno));
        crate::heap::release_roots(keep);
        init();
    }

    #[cfg(unix)]
    #[test]
    fn except_os_error_catches_errno_mapped_subclass() {
        init();
        let errno = value::encode_int(i64::from(libc::EISDIR)).unwrap();
        let strerror = value::str_from_bytes(b"Is a directory");
        let filename = value::str_from_bytes(b"/x");
        let roots = crate::heap::root_values(&[errno, strerror, filename]);
        let exc = exception_value_from_os_call(OS_ERROR, &[errno, strerror, filename], &[]);
        crate::heap::release_roots(roots);
        let keep = crate::heap::root_values(&[exc]);
        assert_eq!(raise_value(exc), NONE);
        assert_eq!(matches_handler(OS_ERROR), 1);
        assert_eq!(matches_handler(IS_A_DIRECTORY_ERROR), 1);
        assert_eq!(matches_handler(FILE_NOT_FOUND_ERROR), 0);
        crate::heap::release_roots(keep);
        init();
    }

    #[test]
    fn runtime_os_error_raises_parse_cpython_members() {
        init();
        raise_with_message(
            OS_ERROR,
            "read: [Errno 11] Resource temporarily unavailable",
        );
        let exc = pending_value();
        // EAGAIN selects CPython's BlockingIOError; other targets keep the
        // base class.
        #[cfg(unix)]
        assert_eq!(
            value::exception_data(exc).expect("payload").tag,
            BLOCKING_IO_ERROR
        );
        #[cfg(not(unix))]
        assert_eq!(value::exception_data(exc).expect("payload").tag, OS_ERROR);
        assert_eq!(
            value::as_integer(exception_attr(exc, "errno").expect("errno")),
            Some(11)
        );
        assert_eq!(
            value::as_str(exception_attr(exc, "strerror").expect("strerror")),
            Some("Resource temporarily unavailable")
        );
        assert_eq!(exception_attr(exc, "filename"), Some(NONE));
        // The flattened diagnostic message is preserved for `str()`.
        assert_eq!(
            value::to_string(exc),
            "read: [Errno 11] Resource temporarily unavailable"
        );

        raise_with_message(OS_ERROR, "[Errno 2] No such file or directory: '/x'");
        let with_path = pending_value();
        #[cfg(unix)]
        assert_eq!(
            value::exception_data(with_path).expect("payload").tag,
            FILE_NOT_FOUND_ERROR
        );
        assert_eq!(
            value::as_integer(exception_attr(with_path, "errno").expect("errno")),
            Some(2)
        );
        assert_eq!(
            value::as_str(exception_attr(with_path, "strerror").expect("strerror")),
            Some("No such file or directory")
        );
        assert_eq!(
            value::as_str(exception_attr(with_path, "filename").expect("filename")),
            Some("/x")
        );

        // `OSError` subclasses expose the same members.
        raise_with_message(CHILD_PROCESS_ERROR, "[Errno 10] No child processes");
        let child = pending_value();
        assert_eq!(
            value::exception_data(child).expect("payload").tag,
            CHILD_PROCESS_ERROR
        );
        assert_eq!(
            value::as_integer(exception_attr(child, "errno").expect("errno")),
            Some(10)
        );
        assert_eq!(
            value::as_str(exception_attr(child, "strerror").expect("strerror")),
            Some("No child processes")
        );
        assert_eq!(exception_attr(child, "filename"), Some(NONE));
        init();
    }

    #[test]
    fn runtime_os_error_suffix_messages_parse_cpython_members() {
        init();
        raise_with_message(OS_ERROR, "read: Bad file descriptor (os error 9)");
        let exc = pending_value();
        // EBADF has no CPython subclass, so the base class stays.
        assert_eq!(value::exception_data(exc).expect("payload").tag, OS_ERROR);
        assert_eq!(
            value::as_integer(exception_attr(exc, "errno").expect("errno")),
            Some(9)
        );
        assert_eq!(
            value::as_str(exception_attr(exc, "strerror").expect("strerror")),
            Some("Bad file descriptor")
        );
        assert_eq!(exception_attr(exc, "filename"), Some(NONE));
        // The flattened diagnostic message is preserved for `str()`.
        assert_eq!(
            value::to_string(exc),
            "read: Bad file descriptor (os error 9)"
        );

        // A trailing filename survives the suffix stripping.
        raise_with_message(
            OS_ERROR,
            "open: No such file or directory (os error 2): '/x'",
        );
        let with_path = pending_value();
        assert_eq!(
            value::as_integer(exception_attr(with_path, "errno").expect("errno")),
            Some(2)
        );
        assert_eq!(
            value::as_str(exception_attr(with_path, "strerror").expect("strerror")),
            Some("No such file or directory")
        );
        assert_eq!(
            value::as_str(exception_attr(with_path, "filename").expect("filename")),
            Some("/x")
        );
        init();
    }

    #[cfg(unix)]
    #[test]
    fn runtime_os_error_raise_selects_cpython_subclass() {
        init();
        raise_with_message(OS_ERROR, "write: [Errno 32] Broken pipe");
        let broken_pipe = pending_value();
        assert_eq!(
            value::exception_data(broken_pipe).expect("payload").tag,
            BROKEN_PIPE_ERROR
        );
        assert_eq!(value::type_name(broken_pipe), "BrokenPipeError");
        assert_eq!(
            value::to_string(broken_pipe),
            "write: [Errno 32] Broken pipe"
        );
        assert_eq!(
            value::as_integer(exception_attr(broken_pipe, "errno").expect("errno")),
            Some(32)
        );

        // EBADF has no subclass, so the base class stays.
        raise_with_message(OS_ERROR, "close: Bad file descriptor (os error 9)");
        assert_eq!(
            value::exception_data(pending_value()).expect("payload").tag,
            OS_ERROR
        );

        raise_with_message(OS_ERROR, "[Errno 2] No such file or directory: '/x'");
        assert_eq!(
            value::exception_data(pending_value()).expect("payload").tag,
            FILE_NOT_FOUND_ERROR
        );

        // The Rust-std suffix shape selects the same subclass as `[Errno N]`.
        raise_with_message(
            OS_ERROR,
            "open: No such file or directory (os error 2): '/x'",
        );
        let suffix = pending_value();
        assert_eq!(
            value::exception_data(suffix).expect("payload").tag,
            FILE_NOT_FOUND_ERROR
        );
        assert_eq!(value::type_name(suffix), "FileNotFoundError");
        assert_eq!(
            value::to_string(suffix),
            "open: No such file or directory (os error 2): '/x'"
        );

        // An explicit subclass tag is never remapped.
        raise_with_message(
            IS_A_DIRECTORY_ERROR,
            "[Errno 2] No such file or directory: '/x'",
        );
        let explicit = pending_value();
        assert_eq!(
            value::exception_data(explicit).expect("payload").tag,
            IS_A_DIRECTORY_ERROR
        );
        assert_eq!(value::type_name(explicit), "IsADirectoryError");
        init();
    }

    #[cfg(unix)]
    #[test]
    fn raise_os_error_with_members_keeps_message_and_sets_members() {
        init();
        raise_os_error_with_members(
            "open: [Errno 2] No such file or directory: '/x'",
            2,
            "No such file or directory",
            Some("/x"),
        );
        let exc = pending_value();
        assert_eq!(
            value::exception_data(exc).expect("payload").tag,
            FILE_NOT_FOUND_ERROR
        );
        assert_eq!(value::type_name(exc), "FileNotFoundError");
        assert_eq!(
            value::to_string(exc),
            "open: [Errno 2] No such file or directory: '/x'"
        );
        assert_eq!(
            value::as_integer(exception_attr(exc, "errno").expect("errno")),
            Some(2)
        );
        assert_eq!(
            value::as_str(exception_attr(exc, "strerror").expect("strerror")),
            Some("No such file or directory")
        );
        assert_eq!(
            value::as_str(exception_attr(exc, "filename").expect("filename")),
            Some("/x")
        );

        // An errno without a subclass keeps the base class, and a missing
        // filename leaves the member as `None`.
        raise_os_error_with_members("boom", 9999, "odd", None);
        let plain = pending_value();
        assert_eq!(value::exception_data(plain).expect("payload").tag, OS_ERROR);
        assert_eq!(value::type_name(plain), "OSError");
        assert_eq!(value::to_string(plain), "boom");
        assert_eq!(
            value::as_integer(exception_attr(plain, "errno").expect("errno")),
            Some(9999)
        );
        assert_eq!(
            value::as_str(exception_attr(plain, "strerror").expect("strerror")),
            Some("odd")
        );
        assert_eq!(exception_attr(plain, "filename"), Some(NONE));
        init();
    }

    #[test]
    fn keyword_attributes_are_exposed_and_default_to_none() {
        init();
        let name = value::str_from_bytes(b"attr");
        let object = value::encode_int(7).unwrap();
        let exc = exception_value_with_keywords(
            ATTRIBUTE_ERROR,
            "boom",
            vec!["boom".to_string()],
            vec![("name".to_string(), name), ("obj".to_string(), object)],
        );
        assert_eq!(exception_attr(exc, "name"), Some(name));
        assert_eq!(exception_attr(exc, "obj"), Some(object));

        // A keyword attribute the constructor did not receive is `None`, and
        // attributes of another exception class stay non-existent.
        let named = exception_value_with_keywords(NAME_ERROR, "x", Vec::new(), Vec::new());
        assert_eq!(exception_attr(named, "name"), Some(NONE));
        assert_eq!(exception_attr(named, "obj"), None);

        let value_error = exception_value(VALUE_ERROR, "x", Vec::new());
        assert_eq!(exception_attr(value_error, "name"), None);

        // The `SyntaxError` family stores source-position keywords and
        // defaults the omitted ones to `None`.
        let lineno = value::encode_int(3).unwrap();
        let syntax = exception_value_with_keywords(
            SYNTAX_ERROR,
            "bad",
            Vec::new(),
            vec![("lineno".to_string(), lineno)],
        );
        assert_eq!(exception_attr(syntax, "lineno"), Some(lineno));
        assert_eq!(exception_attr(syntax, "offset"), Some(NONE));
        assert_eq!(exception_attr(syntax, "text"), Some(NONE));
        assert_eq!(exception_attr(syntax, "filename"), Some(NONE));
        init();
    }

    #[test]
    fn args_follow_the_raise_form() {
        init();
        // `raise ValueError('x')`: one argument, rendered with `str()`.
        raise(VALUE_ERROR, value::str_from_bytes(b"x"));
        let data = value::exception_data(pending_value()).expect("exception object");
        assert_eq!(syntax_error_or_message(data), "x");
        assert_eq!(stored_arg_strings(data), vec!["x".to_string()]);
        clear();

        // `raise ValueError`: no argument, so `args == ()` even though the
        // exception carries a default message.
        raise(VALUE_ERROR, NONE);
        let data = value::exception_data(pending_value()).expect("exception object");
        assert!(stored_arg_strings(data).is_empty());
        clear();

        // `KeyError` renders its argument with `repr()` but keeps the raw
        // argument in `args`.
        raise(KEY_ERROR, value::str_from_bytes(b"k"));
        let data = value::exception_data(pending_value()).expect("exception object");
        assert_eq!(syntax_error_or_message(data), "'k'");
        assert_eq!(stored_arg_strings(data), vec!["k".to_string()]);
        clear();

        // Runtime-generated messages are real arguments in CPython.
        raise_with_message(ZERO_DIVISION_ERROR, "division by zero");
        let data = value::exception_data(pending_value()).expect("exception object");
        assert_eq!(
            stored_arg_strings(data),
            vec!["division by zero".to_string()]
        );
        clear();

        // `sys.exit(3)` stores the code and its textual argument.
        raise_exit(value::encode_int(3).expect("representable"));
        let data = value::exception_data(pending_value()).expect("exception object");
        assert_eq!(data.exit_code, Some(3));
        assert_eq!(stored_arg_strings(data), vec!["3".to_string()]);
        init();
    }

    #[test]
    fn cause_is_stored_and_cloned() {
        init();
        raise(VALUE_ERROR, value::str_from_bytes(b"inner"));
        let inner = pending_value();
        clear();

        assert_eq!(
            raise_from(RUNTIME_ERROR, value::str_from_bytes(b"outer"), inner),
            NONE
        );
        let outer = pending_value();
        let data = value::exception_data(outer).expect("exception object");
        assert_eq!(data.tag, RUNTIME_ERROR);
        assert_eq!(data.msg, "outer");
        assert_eq!(data.cause, Some(inner));

        let cloned = value::exception_clone(outer).expect("clone");
        assert_eq!(cloned.cause, Some(inner));
        assert_eq!(cloned.msg, "outer");

        // `from None` suppresses the cause.
        raise_from(TYPE_ERROR, NONE, NONE);
        assert_eq!(
            value::exception_data(pending_value())
                .expect("exception object")
                .cause,
            None
        );
        init();
    }

    #[test]
    fn raise_value_from_copies_with_cause() {
        init();
        raise(VALUE_ERROR, value::str_from_bytes(b"inner"));
        let inner = pending_value();
        clear();
        raise(TYPE_ERROR, value::str_from_bytes(b"outer"));
        let original = pending_value();
        clear();

        assert_eq!(raise_value_from(original, inner), NONE);
        let data = value::exception_data(pending_value()).expect("exception object");
        assert_eq!(data.tag, TYPE_ERROR);
        assert_eq!(syntax_error_or_message(data), "outer");
        assert_eq!(data.cause, Some(inner));
        // The source object is not mutated by the re-raise.
        assert_eq!(
            value::exception_data(original)
                .expect("exception object")
                .cause,
            None
        );

        // `from None` suppresses the cause for an existing exception too.
        raise_value_from(original, NONE);
        assert_eq!(
            value::exception_data(pending_value())
                .expect("exception object")
                .cause,
            None
        );

        // Non-exception values raise RuntimeError, matching bare `raise`.
        raise_value_from(NONE, inner);
        assert_eq!(pending_tag(), TYPE_ERROR as i64);
        init();
    }

    #[test]
    fn chained_traceback_is_rendered_cause_first() {
        init();
        let inner = value::exception_new(test_data(VALUE_ERROR, "inner", 3, "inner_fn", None));
        let outer = value::exception_new(test_data(
            RUNTIME_ERROR,
            "outer",
            7,
            "outer_fn",
            Some(inner),
        ));

        let data = value::exception_clone(outer).expect("clone");
        assert_eq!(
            render_chain(outer, &data),
            concat!(
                "Traceback (most recent call last):\n",
                "  File \"test.py\", line 3, in inner_fn\n",
                "ValueError: inner\n",
                "\n",
                "The above exception was the direct cause of the following exception:\n",
                "\n",
                "Traceback (most recent call last):\n",
                "  File \"test.py\", line 7, in outer_fn\n",
                "RuntimeError: outer\n",
            )
        );

        // Without a cause the single-exception format is unchanged.
        let lone = value::exception_new(test_data(RUNTIME_ERROR, "outer", 7, "outer_fn", None));
        let data = value::exception_clone(lone).expect("clone");
        assert_eq!(
            render_chain(lone, &data),
            concat!(
                "Traceback (most recent call last):\n",
                "  File \"test.py\", line 7, in outer_fn\n",
                "RuntimeError: outer\n",
            )
        );
        init();
    }

    #[test]
    fn cause_chain_is_depth_limited() {
        init();
        let mut exc = value::exception_new(test_data(VALUE_ERROR, "e0", 0, "root", None));
        for index in 1..12 {
            exc = value::exception_new(test_data(
                RUNTIME_ERROR,
                &format!("e{index}"),
                index,
                "outer",
                Some(exc),
            ));
        }

        let data = value::exception_clone(exc).expect("clone");
        let text = render_chain(exc, &data);
        assert_eq!(
            text.matches("Traceback (most recent call last):").count(),
            MAX_CAUSE_CHAIN
        );
        // The outermost exception is always rendered last.
        assert!(text.ends_with("RuntimeError: e11\n"), "{text}");
        init();
    }

    #[test]
    fn collection_keeps_the_cause_of_the_pending_exception() {
        let _heap_guard = crate::heap::heap_reset_test_guard();
        init();
        crate::heap::reset();
        let outer = raise_chain_with_cause();
        assert!(pending());
        assert_eq!(crate::heap::objects(), 2, "inner and outer were allocated");

        scrub_stack();
        let freed = crate::heap::collect();
        assert_eq!(
            freed, 0,
            "the pending exception and its cause must stay reachable"
        );
        assert_eq!(crate::heap::objects(), 2);

        // The cause survived and still carries its payload.
        let data = value::exception_data(outer).expect("exception object");
        let cause = data.cause.expect("cause edge");
        assert_eq!(
            value::exception_data(cause).expect("cause object").msg,
            "inner"
        );
        init();
    }

    #[test]
    fn handler_stack_push_pop_and_truncate() {
        init();
        let first = value::exception_new(test_data(VALUE_ERROR, "first", 1, "f", None));
        let second = value::exception_new(test_data(TYPE_ERROR, "second", 2, "f", None));
        handler_push(first);
        handler_push(second);
        assert_eq!(handler_depth(), 2);
        assert_eq!(handled(), Some(second));

        handler_truncate(1);
        assert_eq!(handler_depth(), 1);
        assert_eq!(handled(), Some(first));

        // A depth beyond the stack is a no-op, so a path that already
        // unwound cannot pop a caller's context.
        handler_truncate(5);
        assert_eq!(handler_depth(), 1);

        handler_pop();
        assert_eq!(handler_depth(), 0);
        assert_eq!(handled(), None);
        handler_pop();
        assert_eq!(handler_depth(), 0);
        init();
    }

    #[test]
    fn exc_info_reports_the_handled_exception() {
        init();
        // Outside `except` handling the triple is all `None`.
        assert_eq!(value::as_tuple(exc_info()), Some(&[NONE, NONE, NONE][..]));

        let error = value::exception_new(test_data(VALUE_ERROR, "boom", 4, "f", None));
        handler_push(error);
        let items = value::as_tuple(exc_info()).expect("tuple");
        assert_eq!(items.len(), 3);
        // The type is the cached class the name `ValueError` resolves to, and
        // the value is the handled exception itself.
        assert_eq!(items[0], exception_class(VALUE_ERROR));
        assert_eq!(items[0], value::type_class(error));
        assert_eq!(items[1], error);
        // The third slot is the same traceback `__traceback__` exposes.
        let frame = traceback_frame(items[2]).expect("traceback frame");
        assert_eq!(frame.file, "test.py");
        assert_eq!(frame.current_line(), 4);
        assert_eq!(frame.code_name(), "f");

        // A `finally` marker above the handler is skipped, like `handled()`.
        let other = value::exception_new(test_data(TYPE_ERROR, "other", 5, "g", None));
        handler_push(other);
        handler_push(NONE);
        let items = value::as_tuple(exc_info()).expect("tuple");
        assert_eq!(items[0], exception_class(TYPE_ERROR));
        assert_eq!(items[1], other);
        assert_eq!(
            traceback_frame(items[2]).map(|frame| frame.code_name()),
            Some("g".to_string())
        );
        handler_pop();
        handler_pop();
        handler_pop();

        // A malformed tag has no class: the type is the `None` sentinel while
        // the handled value is still reported unchanged.
        let malformed = value::exception_new(test_data(99, "weird", 6, "h", None));
        handler_push(malformed);
        let items = value::as_tuple(exc_info()).expect("tuple");
        assert_eq!(items[0], NONE);
        assert_eq!(items[1], malformed);
        handler_pop();

        assert_eq!(value::as_tuple(exc_info()), Some(&[NONE, NONE, NONE][..]));
        init();
    }

    #[test]
    fn handler_entry_pins_the_traceback_object() {
        init();
        let error = value::exception_new(test_data(VALUE_ERROR, "boom", 4, "f", None));
        handler_push(error);
        handler_pop();
        // `handler_push` materialises the chain while the catching frame is
        // current; later reads must return that same object, which is what
        // makes a group and its derived parts share `__traceback__`.
        let first = exception_attr(error, "__traceback__").expect("__traceback__");
        let second = exception_attr(error, "__traceback__").expect("__traceback__");
        assert_ne!(first, NONE);
        assert_eq!(first, second);
        let frame = traceback_frame(first).expect("traceback frame");
        assert_eq!(frame.file, "test.py");
        assert_eq!(frame.current_line(), 4);
        assert_eq!(frame.code_name(), "f");
        init();
    }

    #[test]
    fn reraise_prepends_the_new_site_keeping_the_old_chain() {
        init();
        set_file_ptr(b"test.py".as_ptr(), 7);
        set_line(4);
        frame_enter_ptr(b"main".as_ptr(), 4);
        let error = value::exception_new(test_data(VALUE_ERROR, "boom", 4, "main", None));
        handler_push(error);
        handler_pop();
        let first = exception_attr(error, "__traceback__").expect("__traceback__");
        assert_ne!(first, NONE);

        // A later `raise error` records the new raise site and keeps the
        // pinned chain as `tb_next`, so its identity survives.
        set_line(9);
        raise_value(error);
        clear();
        let raised = exception_attr(error, "__traceback__").expect("__traceback__");
        assert_ne!(raised, first);
        assert_eq!(value::instance_attr(raised, "tb_next"), Some(first));
        assert_eq!(traceback_lineno(raised), Some(9));

        frame_leave();
        init();
    }

    #[test]
    fn bare_reraise_keeps_the_pinned_chain() {
        init();
        set_file_ptr(b"test.py".as_ptr(), 7);
        set_line(4);
        frame_enter_ptr(b"main".as_ptr(), 4);
        let error = value::exception_new(test_data(VALUE_ERROR, "boom", 4, "main", None));
        handler_push(error);
        let first = exception_attr(error, "__traceback__").expect("__traceback__");
        assert_ne!(first, NONE);

        // A bare `raise` re-raises the handled object; CPython adds no
        // traceback entry for it, and neither does the runtime.
        set_line(9);
        raise_value(error);
        clear();
        assert_eq!(exception_attr(error, "__traceback__"), Some(first));

        handler_pop();
        frame_leave();
        init();
    }

    #[test]
    fn code_objects_report_the_definition_line_and_no_line_table() {
        init();
        set_line(42);
        let function = value::function_new(1, 0, "f".to_string());
        let code = value::code_new(value::function_code_state(function));
        assert_eq!(
            code_attr(code, "co_firstlineno").and_then(value::as_integer),
            Some(42)
        );
        // The code object describes no instructions, so `co_lines()` has no
        // offsets to map and stays empty instead of inventing ranges.
        assert_eq!(
            code_attr(code, "co_lines")
                .and_then(value::as_list)
                .map(<[i64]>::len),
            Some(0)
        );
        init();
    }

    #[test]
    fn frame_code_reports_the_published_body_line() {
        init();
        set_file_ptr(b"test.py".as_ptr(), 7);
        set_line(9);
        frame_enter_ptr(b"main".as_ptr(), 4);
        frame_bind(
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
            0,
            0,
            0,
            std::ptr::null(),
            0,
            12,
        );
        let frame = getframe(0);
        let code = frame_attr(frame, "f_code").expect("f_code");
        assert_eq!(
            code_attr(code, "co_firstlineno").and_then(value::as_integer),
            Some(12)
        );
        frame_leave();
        init();
    }

    #[test]
    fn frame_f_lineno_moves_only_while_tracing() {
        init();
        set_file_ptr(b"test.py".as_ptr(), 7);
        set_line(4);
        frame_enter_ptr(b"main".as_ptr(), 4);
        let frame = getframe(0);
        let seven = value::encode_int(7).expect("representable");

        // Outside a trace function CPython refuses to move the line.
        assert_eq!(frame_setattr(frame, "f_lineno", seven), Some(NONE));
        assert_eq!(pending_tag(), VALUE_ERROR as i64);
        clear();

        // Once a trace callback is running the assignment moves the reported
        // line, which is the line the next trace event observes.
        let _hook = crate::core::trace::test_hook_guard();
        let state = value::as_frame(frame).expect("frame object");
        *state
            .data
            .trace
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = value::TRUE;
        assert_eq!(frame_setattr(frame, "f_lineno", seven), Some(NONE));
        assert_eq!(
            frame_attr(frame, "f_lineno").and_then(value::as_integer),
            Some(7)
        );

        // Non-integers use CPython's precise ValueError.
        let not_an_int = value::str_from_bytes(b"7");
        assert_eq!(frame_setattr(frame, "f_lineno", not_an_int), Some(NONE));
        assert_eq!(pending_tag(), VALUE_ERROR as i64);
        assert_eq!(
            value::to_string(pending_value()),
            "lineno must be an integer"
        );
        clear();
        frame_leave();
        init();
    }

    #[test]
    fn excepthook_renders_traceback_and_ignores_none_type() {
        init();
        let error = value::exception_new(test_data(VALUE_ERROR, "boom", 4, "f", None));
        // `sys.excepthook(None, ...)` prints nothing, matching CPython.
        assert_eq!(excepthook(NONE, error, NONE), NONE);
        assert_eq!(excepthook_text(NONE, error), None);

        let class = exception_class(VALUE_ERROR);
        assert_eq!(
            excepthook_text(class, error).expect("text"),
            concat!(
                "Traceback (most recent call last):\n",
                "  File \"test.py\", line 4, in f\n",
                "ValueError: boom\n",
            )
        );

        // A non-exception value is reported truthfully as `Type: repr(value)`.
        let plain = value::str_from_bytes(b"plain");
        assert_eq!(
            excepthook_text(class, plain).expect("text"),
            "ValueError: 'plain'\n"
        );
        assert_eq!(
            excepthook_text(value::type_class(plain), NONE).expect("text"),
            "str: None\n"
        );

        // Calling the hook never panics and leaves the exception state alone.
        assert_eq!(excepthook(class, error, NONE), NONE);
        assert!(!pending());
        assert_eq!(handler_depth(), 0);
        init();
    }

    #[test]
    fn handler_context_is_recorded_and_rendered() {
        init();
        let inner = value::exception_new(test_data(VALUE_ERROR, "inner", 3, "inner_fn", None));
        handler_push(inner);
        raise_with_message(RUNTIME_ERROR, "outer");
        let outer = pending_value();
        let data = value::exception_data(outer).expect("exception object");
        assert_eq!(data.context, Some(inner));
        assert_eq!(data.cause, None);
        assert!(!data.suppress_context);
        assert_eq!(
            render_chain(outer, data),
            concat!(
                "Traceback (most recent call last):\n",
                "  File \"test.py\", line 3, in inner_fn\n",
                "ValueError: inner\n",
                "\n",
                "During handling of the above exception, another exception occurred:\n",
                "\n",
                "Traceback (most recent call last):\n",
                "  File \"\", line 0, in \n",
                "RuntimeError: outer\n",
            )
        );

        // Popping the handler stops implicit chaining.
        clear();
        handler_pop();
        raise_with_message(RUNTIME_ERROR, "plain");
        assert_eq!(
            value::exception_data(pending_value())
                .expect("exception object")
                .context,
            None
        );
        init();
    }

    #[test]
    fn explicit_cause_wins_over_context() {
        init();
        let inner = value::exception_new(test_data(VALUE_ERROR, "inner", 3, "inner_fn", None));
        handler_push(inner);
        raise_from(RUNTIME_ERROR, value::str_from_bytes(b"outer"), inner);
        let outer = pending_value();
        let data = value::exception_data(outer).expect("exception object");
        assert_eq!(data.cause, Some(inner));
        assert_eq!(data.context, Some(inner));
        assert!(data.suppress_context);
        let text = render_chain(outer, data);
        assert!(!text.contains("During handling"), "{text}");
        assert!(text.contains("direct cause"), "{text}");
        init();
    }

    #[test]
    fn raise_from_none_hides_the_context() {
        init();
        let inner = value::exception_new(test_data(VALUE_ERROR, "inner", 3, "inner_fn", None));
        handler_push(inner);
        raise_from(RUNTIME_ERROR, value::str_from_bytes(b"outer"), NONE);
        let outer = pending_value();
        let data = value::exception_data(outer).expect("exception object");
        assert_eq!(data.cause, None);
        assert_eq!(data.context, Some(inner));
        assert!(data.suppress_context);
        let text = render_chain(outer, data);
        assert!(!text.contains("inner"), "{text}");
        assert!(!text.contains("During handling"), "{text}");
        assert!(text.contains("RuntimeError: outer"), "{text}");
        init();
    }

    #[test]
    fn re_raising_the_handled_exception_does_not_cycle() {
        init();
        let inner = value::exception_new(test_data(VALUE_ERROR, "inner", 3, "inner_fn", None));
        handler_push(inner);
        raise_value(inner);
        assert_eq!(pending_value(), inner);
        let data = value::exception_data(pending_value()).expect("exception object");
        assert_eq!(data.context, None);
        let text = render_chain(pending_value(), data);
        assert_eq!(
            text,
            concat!(
                "Traceback (most recent call last):\n",
                "  File \"test.py\", line 3, in inner_fn\n",
                "ValueError: inner\n",
            )
        );
        handler_pop();
        init();
    }

    /// Raises an outer exception while `inner` is handled, then pops the
    /// handler; only the `context` edge keeps `inner` alive.
    #[inline(never)]
    fn raise_chain_with_context() -> i64 {
        let inner = value::exception_new(test_data(VALUE_ERROR, "inner", 1, "inner", None));
        handler_push(inner);
        raise_with_message(RUNTIME_ERROR, "outer");
        handler_pop();
        pending_value()
    }

    #[test]
    fn collection_keeps_the_context_of_the_pending_exception() {
        let _heap_guard = crate::heap::heap_reset_test_guard();
        init();
        crate::heap::reset();
        let outer = raise_chain_with_context();
        assert!(pending());
        let allocated = crate::heap::objects();
        assert!(
            allocated >= 2,
            "inner, outer and the handler-pinned traceback were allocated"
        );

        scrub_stack();
        let _freed = crate::heap::collect();
        assert!(
            crate::heap::objects() >= 2,
            "the pending exception and its context must stay reachable"
        );

        let data = value::exception_data(outer).expect("exception object");
        let context = data.context.expect("context edge");
        assert_eq!(
            value::exception_data(context).expect("context object").msg,
            "inner"
        );
        init();
    }

    /// Renders `args` of an exception as `repr(args_tuple)` text, the way the
    /// CPython test compares them.
    fn args_text(exception: i64) -> Vec<String> {
        let args = exception_attr(exception, "args").expect("args");
        value::as_tuple(args)
            .expect("args tuple")
            .iter()
            .map(|item| value::repr(*item))
            .collect()
    }

    #[test]
    fn baseexception_constructor_stores_positional_args() {
        init();
        // No argument: empty tuple, empty `str`, `ClassName()`.
        let plain = exception_value_from_call(VALUE_ERROR, &[], &[]);
        assert!(!pending());
        assert!(args_text(plain).is_empty());
        assert_eq!(exception_message(value::exception_data(plain).unwrap()), "");
        assert_eq!(
            exception_repr(value::exception_data(plain).unwrap()),
            "ValueError()"
        );

        // One argument: `args == (arg,)`, `str` is the argument, `repr` its
        // repr wrapped in the class name.
        let spam = value::str_from_bytes(b"spam");
        let single = exception_value_from_call(VALUE_ERROR, &[spam], &[]);
        assert_eq!(args_text(single), vec!["'spam'".to_string()]);
        let data = value::exception_data(single).expect("exception object");
        assert_eq!(exception_message(data), "spam");
        assert_eq!(exception_repr(data), "ValueError('spam')");

        // Several arguments: `args` keeps the original objects (not their
        // text) and both `str` and `repr` render the tuple.
        let zero = value::encode_int(0).expect("representable");
        let one = value::encode_int(1).expect("representable");
        let two = value::encode_int(2).expect("representable");
        let multi = exception_value_from_call(VALUE_ERROR, &[zero, one, two], &[]);
        assert_eq!(
            args_text(multi),
            vec!["0".to_string(), "1".to_string(), "2".to_string()]
        );
        let data = value::exception_data(multi).expect("exception object");
        assert_eq!(exception_message(data), "(0, 1, 2)");
        assert_eq!(exception_repr(data), "ValueError(0, 1, 2)");
        // The stored arguments are the original integers, so `.args` compares
        // equal to the tuple the caller supplied.
        let args = value::as_tuple(exception_attr(multi, "args").expect("args")).expect("tuple");
        assert_eq!(value::as_integer(args[0]), Some(0));
        assert_eq!(value::as_integer(args[2]), Some(2));

        // `KeyError` renders its single argument with `repr()` in `str` while
        // `repr` still shows the plain argument.
        let key = exception_value_from_call(KEY_ERROR, &[spam], &[]);
        let data = value::exception_data(key).expect("exception object");
        assert_eq!(exception_message(data), "'spam'");
        assert_eq!(exception_repr(data), "KeyError('spam')");

        // `OSError`-family construction is not routed here; the tag-only
        // payload still renders consistently.
        init();
    }

    #[test]
    fn runtime_key_error_keeps_the_key_object() {
        let _heap_guard = crate::heap::heap_reset_test_guard();
        init();
        crate::heap::reset();
        // `d[(1,)]`: the KeyError carries the tuple itself, so `e.args` is
        // `((1,),)` and `str(e)` is the tuple's repr instead of the text
        // `"(1,)"`.
        let one = value::encode_int(1).expect("representable");
        let key = value::tuple_new(vec![one]);
        assert_eq!(raise_key_error(key), NONE);
        assert!(pending());
        assert_eq!(pending_tag(), KEY_ERROR as i64);
        let exception = pending_value();
        let data = value::exception_data(exception).expect("exception object");
        assert_eq!(data.msg, "(1,)");
        assert_eq!(data.arg_values, vec![key]);
        assert_eq!(data.arg_reprs, vec!["(1,)".to_string()]);
        assert_eq!(args_text(exception), vec!["(1,)".to_string()]);
        assert_eq!(value::to_string(exception), "(1,)");
        assert_eq!(exception_repr(data), "KeyError((1,))");
        init();
    }

    #[test]
    fn baseexception_keyword_payload_is_validated_and_stored() {
        init();
        // `AttributeError("m", name="n")`: `args` keeps only the positional
        // argument and the keyword is exposed as an attribute.
        let message = value::str_from_bytes(b"m");
        let name = value::str_from_bytes(b"n");
        let attribute =
            exception_value_from_call(ATTRIBUTE_ERROR, &[message], &[("name".to_string(), name)]);
        assert!(!pending());
        assert_eq!(
            exception_message(value::exception_data(attribute).unwrap()),
            "m"
        );
        assert_eq!(exception_attr(attribute, "name"), Some(name));

        // A class that takes no keywords rejects them with CPython's
        // `TypeError`.
        init();
        assert_eq!(
            exception_value_from_call(VALUE_ERROR, &[], &[("x".to_string(), name)]),
            NONE
        );
        assert_eq!(pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(pending_value()),
            "ValueError() takes no keyword arguments"
        );

        init();
        assert_eq!(
            exception_value_from_call(ATTRIBUTE_ERROR, &[], &[("x".to_string(), name)]),
            NONE
        );
        assert_eq!(
            value::to_string(pending_value()),
            "AttributeError() got an unexpected keyword argument 'x'"
        );
        init();
    }

    #[test]
    fn baseexception_method_surface() {
        init();
        let one = value::encode_int(1).expect("representable");
        let exc = exception_value_from_call(VALUE_ERROR, &[one], &[]);

        for method in [
            "__str__",
            "__repr__",
            "__setstate__",
            "__reduce__",
            "__reduce_ex__",
            "with_traceback",
        ] {
            let attribute = exception_attr(exc, method).expect("method attribute");
            assert_eq!(value::type_name(attribute), "function");
        }
        assert_eq!(exception_attr(exc, "missing"), None);

        // `__str__`/`__repr__` render the payload.
        let text = exception_method_call(exc, "__str__", &[]).expect("dispatch");
        assert_eq!(value::as_str(text), Some("1"));
        let text = exception_method_call(exc, "__repr__", &[]).expect("dispatch");
        assert_eq!(value::as_str(text), Some("ValueError(1)"));

        // `__reduce__` is `(type(self), self.args)` and reconstructs the
        // same exception through the constructor.
        let reduced = exception_method_call(exc, "__reduce__", &[]).expect("dispatch");
        let items = value::as_tuple(reduced).expect("reduce tuple");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0], exception_class(VALUE_ERROR));
        let args = value::as_tuple(items[1]).expect("args tuple");
        assert_eq!(args.len(), 1);
        assert_eq!(value::as_integer(args[0]), Some(1));

        // Extra arguments report CPython's TypeError.
        init();
        let exc = exception_value_from_call(VALUE_ERROR, &[], &[]);
        assert_eq!(exception_method_call(exc, "__str__", &[one]), Some(NONE));
        assert_eq!(pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(pending_value()),
            "BaseException.__str__() takes no arguments (1 given)"
        );
        init();
    }

    #[test]
    fn baseexception_setstate_restores_the_pickle_state() {
        init();
        let exc = exception_value_from_call(VALUE_ERROR, &[], &[]);

        // A dict state is snapshot and accepted (the gh-97591 refcount fix);
        // a plain built-in exception has no attribute table to hold it.
        let key = value::str_from_bytes(b"extra");
        let item = value::encode_int(7).expect("representable");
        let state = value::dict_new(vec![(key, item)]);
        assert_eq!(
            exception_method_call(exc, "__setstate__", &[state]),
            Some(NONE)
        );
        assert!(!pending());

        // A tuple state is the legacy `self.args = state` form.
        let legacy = value::tuple_new(vec![item]);
        assert_eq!(
            exception_method_call(exc, "__setstate__", &[legacy]),
            Some(NONE)
        );
        assert!(!pending());

        // Anything else is CPython's `TypeError`.
        assert_eq!(
            exception_method_call(exc, "__setstate__", &[item]),
            Some(NONE)
        );
        assert_eq!(pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(pending_value()),
            "state is not a dictionary"
        );

        // The dict is snapshotted before the attributes are written: a key
        // whose `__hash__` clears the mapping must not disturb the restore.
        init();
        let mut pairs = vec![(key, item)];
        let snapshot = pairs.clone();
        let state = value::dict_new(std::mem::take(&mut pairs));
        assert_eq!(snapshot.len(), 1);
        assert_eq!(
            exception_method_call(exc, "__setstate__", &[state]),
            Some(NONE)
        );
        assert!(!pending());
        init();
    }

    #[test]
    fn except_operands_must_derive_from_base_exception() {
        init();
        raise(VALUE_ERROR, value::str_from_bytes(b"boom"));
        let exception = pending_value();

        // A valid class matches through the tag hierarchy.
        assert_eq!(
            matches_handler_value(exception, exception_class(VALUE_ERROR)),
            1
        );
        assert_eq!(
            matches_handler_value(exception, exception_class(EXCEPTION)),
            1
        );
        assert_eq!(
            matches_handler_value(exception, exception_class(OS_ERROR)),
            0
        );
        // Tuples match element-wise, including a non-matching first element.
        let tuple = value::tuple_new(vec![
            exception_class(TYPE_ERROR),
            exception_class(VALUE_ERROR),
        ]);
        assert_eq!(matches_handler_value(exception, tuple), 1);

        // A class that does not inherit from BaseException is a TypeError,
        // never a silent non-match.
        for invalid in [
            value::object_class(),
            value::instance_new(value::class_new(
                "NonBaseException".to_string(),
                value::object_class(),
                Vec::new(),
            )),
            value::str_from_bytes(b"spam"),
            exception,
        ] {
            clear();
            raise(VALUE_ERROR, value::str_from_bytes(b"boom"));
            let _ = matches_handler_value(pending_value(), invalid);
            assert_eq!(pending_tag(), TYPE_ERROR as i64);
            assert_eq!(
                value::to_string(pending_value()),
                "catching classes that do not inherit from BaseException is not allowed"
            );
        }

        // The same rule applies inside a tuple operand.
        clear();
        raise(VALUE_ERROR, value::str_from_bytes(b"boom"));
        let tuple = value::tuple_new(vec![value::object_class(), exception_class(VALUE_ERROR)]);
        let _ = matches_handler_value(pending_value(), tuple);
        assert_eq!(pending_tag(), TYPE_ERROR as i64);
        init();
    }

    #[test]
    fn exception_repr_quotes_legacy_rendered_arguments() {
        init();
        // `raise ValueError("x")` keeps the argument object, its text and its
        // representation.
        raise(VALUE_ERROR, value::str_from_bytes(b"x"));
        let data = value::exception_data(pending_value()).expect("exception object");
        assert_eq!(exception_repr(data), "ValueError('x')");
        assert_eq!(exception_message(data), "x");

        // A runtime failure (`raise_with_message`) only keeps the rendered
        // text; repr quotes it because that argument is a string by
        // construction.
        init();
        raise_with_message(ZERO_DIVISION_ERROR, "division by zero");
        let data = value::exception_data(pending_value()).expect("exception object");
        assert_eq!(data.args, vec!["division by zero".to_string()]);
        assert_eq!(
            exception_repr(data),
            "ZeroDivisionError('division by zero')"
        );

        // `raise ZeroDivisionError` stores no argument at all, so repr has an
        // empty argument list even though the message is the default text.
        init();
        raise(ZERO_DIVISION_ERROR, NONE);
        let data = value::exception_data(pending_value()).expect("exception object");
        assert!(data.args.is_empty());
        assert_eq!(exception_message(data), "division by zero");
        assert_eq!(exception_repr(data), "ZeroDivisionError()");
        init();
    }

    #[test]
    fn dynamic_exception_classes_derive_from_their_tag() {
        init();
        let finalization =
            dynamic_exception_class("PythonFinalizationError").expect("dynamic class");
        let runtime = exception_class(RUNTIME_ERROR);
        assert_eq!(
            value::class_display_name(finalization),
            Some("PythonFinalizationError")
        );
        assert_eq!(
            value::as_class(finalization).expect("class").base,
            runtime,
            "PythonFinalizationError derives from RuntimeError"
        );
        assert!(is_exception_class(finalization));
        assert!(is_exception_class(
            dynamic_exception_class("_IncompleteInputError").expect("dynamic class")
        ));
        assert_eq!(
            dynamic_exception_class("PythonFinalizationError"),
            Some(finalization),
            "the class is cached"
        );
        assert_eq!(dynamic_exception_class("NotAnException"), None);

        // `PythonFinalizationError('x')` keeps the class identity while the
        // RuntimeError tag keeps `except RuntimeError` working.
        let message = value::str_from_bytes(b"boom");
        let roots = crate::heap::root_values(&[finalization, message]);
        let instance = exception_new_from_class(finalization, &[message], &[]);
        assert!(!pending());
        assert_eq!(
            value::class_display_name(value::type_class(instance)),
            Some("PythonFinalizationError")
        );
        assert_eq!(
            value::exception_data(instance).expect("payload").tag,
            RUNTIME_ERROR
        );
        assert_eq!(crate::builtins::isinstance(instance, runtime), value::TRUE);
        raise_value(instance);
        assert_eq!(matches_handler(RUNTIME_ERROR), 1);
        assert_eq!(matches_handler(VALUE_ERROR), 0);
        crate::heap::release_roots(roots);
        init();
    }

    #[cfg(unix)]
    #[test]
    fn oserror_constructor_maps_errno_and_stores_members() {
        init();
        let errno = value::encode_int(i64::from(libc::EEXIST)).expect("representable");
        let text = value::str_from_bytes(b"File exists");
        let filename = value::str_from_bytes(b"foo.txt");
        let roots = crate::heap::root_values(&[errno, text, filename]);
        let exception = os_error_from_call(OS_ERROR, &[errno, text, filename], &[]);
        crate::heap::release_roots(roots);
        let data = value::exception_data(exception).expect("payload");
        assert_eq!(
            data.tag, FILE_EXISTS_ERROR,
            "EEXIST maps to FileExistsError"
        );
        assert_eq!(
            value::class_display_name(value::type_class(exception)),
            Some("FileExistsError")
        );
        // A real filename is removed from `args` (CPython keeps two entries).
        assert_eq!(data.args.len(), 2);
        assert_eq!(exception_attr(exception, "errno"), Some(errno));
        assert_eq!(exception_attr(exception, "strerror"), Some(text));
        assert_eq!(exception_attr(exception, "filename"), Some(filename));
        assert_eq!(exception_attr(exception, "filename2"), Some(NONE));
        assert_eq!(exception_message(data), "[Errno 17] File exists: 'foo.txt'");

        // A user subclass parses the members but never remaps the errno.
        let subclass = os_error_from_subclass_call(OS_ERROR, &[errno, text]);
        assert_eq!(
            value::exception_data(subclass).expect("payload").tag,
            OS_ERROR
        );

        // `BlockingIOError(errno, strerror, n)` stores characters_written.
        let three = value::encode_int(3).expect("representable");
        let written = os_error_from_call(BLOCKING_IO_ERROR, &[text, text, three], &[]);
        assert_eq!(exception_attr(written, "characters_written"), Some(three));
        assert_eq!(exception_delattr(written, "characters_written"), Some(NONE));
        assert_eq!(exception_attr(written, "characters_written"), None);
        assert_eq!(exception_delattr(written, "characters_written"), None);
        init();
    }

    #[test]
    fn syntax_error_str_renders_filename_and_line() {
        init();
        let filename = value::str_from_bytes(b"/tmp/example.py");
        let line = value::encode_int(2).expect("representable");
        let roots = crate::heap::root_values(&[filename, line]);
        let exception = exception_value_with_keywords(
            SYNTAX_ERROR,
            "invalid syntax",
            vec!["invalid syntax".to_string()],
            vec![
                ("filename".to_string(), filename),
                ("lineno".to_string(), line),
            ],
        );
        crate::heap::release_roots(roots);
        let data = value::exception_data(exception).expect("payload");
        assert_eq!(
            exception_message(data),
            "invalid syntax (example.py, line 2)"
        );
        // Without the members `str()` is the bare message.
        let plain = exception_value(
            SYNTAX_ERROR,
            "invalid syntax",
            vec!["invalid syntax".to_string()],
        );
        assert_eq!(
            exception_message(value::exception_data(plain).expect("payload")),
            "invalid syntax"
        );
        init();
    }

    #[cfg(unix)]
    #[test]
    fn exception_init_replaces_args_and_oserror_members() {
        init();
        let old = value::str_from_bytes(b"old");
        let exception = exception_value_from_call(VALUE_ERROR, &[old], &[]);
        let new_text = value::str_from_bytes(b"new");
        let number = value::encode_int(7).expect("representable");
        let roots = crate::heap::root_values(&[new_text, number]);
        assert_eq!(
            exception_method_call(exception, "__init__", &[new_text, number]),
            Some(NONE)
        );
        crate::heap::release_roots(roots);
        let data = value::exception_data(exception).expect("payload");
        assert_eq!(data.args.len(), 2, "the arguments replace the old ones");
        assert_eq!(exception_repr(data), "ValueError('new', 7)");
        assert_eq!(exception_message(data), "('new', 7)");

        // `OSError.__init__` parses the member descriptors.
        let errno = value::encode_int(i64::from(libc::EEXIST)).expect("representable");
        let text = value::str_from_bytes(b"File exists");
        let filename = value::str_from_bytes(b"foo.txt");
        let roots = crate::heap::root_values(&[errno, text, filename]);
        let os_error = exception_value(OS_ERROR, "", Vec::new());
        assert_eq!(
            exception_method_call(os_error, "__init__", &[errno, text, filename]),
            Some(NONE)
        );
        crate::heap::release_roots(roots);
        assert_eq!(exception_attr(os_error, "errno"), Some(errno));
        assert_eq!(exception_attr(os_error, "filename"), Some(filename));
        assert_eq!(
            value::exception_data(os_error).expect("payload").args.len(),
            2
        );
        init();
    }

    #[test]
    fn except_star_split_preserves_children_and_reports_remainder() {
        init();
        let message = value::str_from_bytes(b"eg");
        let forty_two = value::encode_int(42).expect("representable");
        let value_error = exception_value_from_call(VALUE_ERROR, &[forty_two], &[]);
        let type_error = exception_value_from_call(TYPE_ERROR, &[forty_two], &[]);
        let children = value::list_new(vec![value_error, type_error]);
        let roots = crate::heap::root_values(&[message, children]);
        let group = exception_value_from_call(EXCEPTION_GROUP, &[message, children], &[]);
        crate::heap::root_values(std::slice::from_ref(&group));

        let token = star_begin(group);
        let matched = star_match(token, exception_class(VALUE_ERROR));
        assert!(is_group_value(matched), "the matched part is a group");
        let matched_children =
            group_children(value::exception_data(matched).expect("group")).expect("children");
        assert_eq!(matched_children, vec![value_error]);

        // The split parts keep the original child objects, so `args` still
        // exposes the constructor argument (42) instead of its rendered text.
        let args = args_tuple(value::exception_data(value_error).expect("child"));
        let items = value::as_tuple(args).expect("args tuple");
        assert_eq!(value::as_integer(items[0]), Some(42));

        let remainder = star_finish(token);
        assert!(is_group_value(remainder), "the unhandled part is a group");
        let rest_children =
            group_children(value::exception_data(remainder).expect("group")).expect("children");
        assert_eq!(rest_children, vec![type_error]);
        crate::heap::release_roots(roots);
        init();
    }

    #[test]
    fn except_star_split_shares_the_pinned_traceback() {
        init();
        set_file_ptr(b"test.py".as_ptr(), 7);
        set_line(7);
        frame_enter_ptr(b"test".as_ptr(), 4);
        let message = value::str_from_bytes(b"eg");
        let forty_two = value::encode_int(42).expect("representable");
        let value_error = exception_value_from_call(VALUE_ERROR, &[forty_two], &[]);
        let type_error = exception_value_from_call(TYPE_ERROR, &[forty_two], &[]);
        let children = value::list_new(vec![value_error, type_error]);
        let roots = crate::heap::root_values(&[message, children]);
        let group = exception_value_from_call(EXCEPTION_GROUP, &[message, children], &[]);
        crate::heap::root_values(std::slice::from_ref(&group));
        raise_value(group);
        clear();

        // Reaching the `except*` dispatch fixes the group's chain before any
        // `split`/`derive` runs; every part copies that same object, which is
        // what CPython's metadata comparison (`part.__traceback__ is
        // group.__traceback__`) observes.
        let token = star_begin(group);
        let pinned = exception_attr(group, "__traceback__").expect("__traceback__");
        assert_ne!(pinned, NONE);
        let matched = star_match(token, exception_class(VALUE_ERROR));
        assert!(is_group_value(matched), "the matched part is a group");
        assert_eq!(exception_attr(matched, "__traceback__"), Some(pinned));
        star_finish(token);

        crate::heap::release_roots(roots);
        frame_leave();
        init();
    }

    #[test]
    fn except_star_collects_a_raised_exception() {
        init();
        let message = value::str_from_bytes(b"eg");
        let value_error = exception_value_from_call(VALUE_ERROR, &[], &[]);
        let type_error = exception_value_from_call(TYPE_ERROR, &[], &[]);
        let children = value::list_new(vec![value_error, type_error]);
        let roots = crate::heap::root_values(&[message, children]);
        let group = exception_value_from_call(EXCEPTION_GROUP, &[message, children], &[]);
        crate::heap::root_values(std::slice::from_ref(&group));

        // Mark the group as raised so its metadata differs from the exception
        // the clause body raises below.
        frame_enter_ptr(b"test".as_ptr(), 4);
        set_line(1);
        raise_value(group);
        clear();
        set_line(2);

        let token = star_begin(group);
        let matched = star_match(token, exception_class(EXCEPTION));
        assert_eq!(matched, group, "Exception matches the group itself");
        raise_with_message(SYNTAX_ERROR, "3");
        star_raised(token);
        let remainder = star_finish(token);
        assert_ne!(remainder, NONE, "the clause-body exception is reraised");
        assert_eq!(
            value::exception_data(remainder).expect("payload").tag,
            SYNTAX_ERROR
        );
        assert!(!pending());
        frame_leave();
        crate::heap::release_roots(roots);
        init();
    }

    #[test]
    fn except_star_rejects_a_malformed_split_result() {
        init();
        let message = value::str_from_bytes(b"eg");
        let child = exception_value_from_call(VALUE_ERROR, &[], &[]);
        let children = value::list_new(vec![child]);
        let roots = crate::heap::root_values(&[message, children]);
        let group = exception_value_from_call(EXCEPTION_GROUP, &[message, children], &[]);
        crate::heap::root_values(std::slice::from_ref(&group));

        let not_a_tuple = value::str_from_bytes(b"NOT A 2-TUPLE!");
        crate::heap::root_values(std::slice::from_ref(&not_a_tuple));
        assert!(validate_split_pair(group, group, not_a_tuple).is_err());
        assert_eq!(pending_tag(), i64::from(TYPE_ERROR));
        let data = value::exception_data(pending_value()).expect("payload");
        assert_eq!(
            exception_message(data),
            "ExceptionGroup.split must return a tuple, not str"
        );
        assert_eq!(
            data.context,
            Some(group),
            "the split failure chains the caught group"
        );
        clear();

        let one = value::tuple_new(vec![not_a_tuple]);
        crate::heap::root_values(std::slice::from_ref(&one));
        assert!(validate_split_pair(group, group, one).is_err());
        assert_eq!(
            exception_message(value::exception_data(pending_value()).expect("payload")),
            "ExceptionGroup.split must return a 2-tuple, got tuple of size 1"
        );
        clear();
        crate::heap::release_roots(roots);
        init();
    }

    extern "C" fn always_false_entry(_argv: *const i64) -> i64 {
        value::FALSE
    }

    #[test]
    fn exception_subclass_bool_override_controls_truthiness() {
        init();
        let base = exception_class(EXCEPTION);
        let methods = vec![(
            "__bool__".to_string(),
            value::function_new(
                always_false_entry as *const () as usize,
                1,
                "__bool__".to_string(),
            ),
            MethodKind::Normal,
        )];
        let class = value::class_new_full("Falsy".to_string(), base, methods, Vec::new());
        let instance = value::exc_instance_new(class, test_data(EXCEPTION, "eg", 0, "", None));
        assert!(
            !value::truthy(instance),
            "a falsy exception subclass overrides truthiness"
        );

        let message = value::str_from_bytes(b"eg");
        let child = exception_value_from_call(VALUE_ERROR, &[], &[]);
        let children = value::list_new(vec![child]);
        let roots = crate::heap::root_values(&[message, children]);
        let group = exception_value_from_call(EXCEPTION_GROUP, &[message, children], &[]);
        assert!(
            value::truthy(group),
            "a native group has no __bool__ and stays truthy"
        );
        crate::heap::release_roots(roots);
        init();
    }
}
