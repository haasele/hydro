//! Dynamic method dispatch for built-in types (ARCHITECTURE §3.2).
//!
//! `hydro_method` resolves a method by receiver kind and name;
//! [`call_kw`] handles the keyword variant used by `hydro_method_kw`. Every
//! entry point is total: malformed name buffers, missing argument buffers and
//! every user-level misuse report a pending exception and return `None`; the
//! runtime never panics on user input.
//!
//! Details that differ from CPython are documented here: `dict.keys()`,
//! `dict.values()` and `dict.items()` return live views (`dict_keys`,
//! `dict_values`, `dict_items`) that observe later dict mutations, so
//! `len(view)`, iteration, membership, set operators and `repr` always reflect
//! the current contents. `dict_items` iteration yields `(key, value)` tuples.
//! `bytearray` and `memoryview` expose CPython's mutable sequence and buffer
//! surfaces; unsupported buffer formats report a tagged error rather than a
//! placeholder.
//!
//! Class instances follow Python's descriptor precedence (data descriptor,
//! instance dictionary, non-data descriptor/method), class namespaces accept
//! runtime assignment, and `__slots__` restricts instance attributes.
//!
//! Generator objects expose `send`, `throw` and `close`. `throw` accepts an
//! exception *instance* only (Hydro has no exception class objects) and supports
//! just the single-argument form.
//!
//! `int` is a builtin function value at runtime rather than a class object, so
//! its class-level methods are dispatched from the same entry points:
//! `int.from_bytes(data, byteorder='big', *, signed=False)` on the type value
//! (also callable unbound) and `int.to_bytes(length=1, byteorder='big', *,
//! signed=False)`/`int.bit_length()` as instance methods. They follow CPython's
//! `byteorder`, sign-extension and overflow rules; `from_bytes` keeps arbitrary
//! precision through the heap `BigInt` path.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::{BufRead as _, IsTerminal, Read as _, Write as _};
use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::builtins;
use crate::container;
use crate::exc::{
    self, ATTRIBUTE_ERROR, INDEX_ERROR, KEY_ERROR, OS_ERROR, OVERFLOW_ERROR, RUNTIME_ERROR,
    TYPE_ERROR, VALUE_ERROR,
};
use crate::modules;
use crate::ops;
use crate::pool;
use crate::process;
use crate::value::{self, NONE};
use hydro_ir::{MethodKind, ParamKind};
use num_bigint::{BigInt, Sign};

/// Dispatches `obj.<name>(args...)`.
pub(crate) fn call(
    obj: i64,
    name: *const u8,
    name_len: usize,
    argc: usize,
    argv: *const i64,
) -> i64 {
    let Some(_recursion) = crate::fiber::enter_python_call() else {
        return crate::fiber::recursion_error();
    };
    let Some(method) = decode_name(name, name_len) else {
        return attribute_error(obj, "");
    };
    // Fast path for zero-argument `str` predicates. `str` is final, so the
    // generic dispatch below can only reach `str_method`, which copies the
    // receiver into an owned `String` before doing any allocation. The
    // predicates neither allocate nor run user code, so they can test the
    // borrowed text directly and skip the instance/exception/class chain that
    // precedes the `str` arm. The official suite hammers these in all-code-
    // point loops; `str_zero_arg_predicate` mirrors `str_method` exactly.
    if argc == 0 {
        if let Some(text) = value::as_str(obj) {
            if let Some(result) = str_zero_arg_predicate(text, &method) {
                return result;
            }
        }
    }
    // `builtins.str`/`builtins.int` read as native module function values;
    // canonicalise them to the compiler builtin value so the shared type-level
    // dispatch (`int_class_method`, the unbound-method forwarding below, ...)
    // applies exactly as it does to the source spelling.
    let obj = canonical_builtin_type(obj);
    // `dict.__repr__(value)` lowers to a method call on the builtin type
    // value instead of an attribute read, so dispatch the type-level `repr`
    // slot here as well as through `getattr`.
    // Code objects expose their introspection methods (`co_lines()`,
    // `co_positions()`, `replace(**changes)`); the attribute read returns the
    // bound method and this dispatch runs it.
    if value::as_code(obj).is_some() {
        return code_method(obj, &method, argc, argv);
    }
    if method == "__repr__" {
        if let Some(function) = value::as_function(obj) {
            if matches!(
                &function.body,
                value::FunctionBody::Builtin(builtin)
                    if builtin_repr_type_name(*builtin).is_some()
            ) {
                return builtins::call_builtin(hydro_ir::Builtin::Repr, argc, argv);
            }
        }
    }
    // A `property` object exposes its slots as attributes (`p.fget`), and
    // calling `p.fget(...)` must invoke the stored getter rather than looking
    // for a method named `fget` on the property class.
    if let Some(state) = value::as_descriptor(obj) {
        if state.kind == value::DescriptorKind::Property {
            match method.as_str() {
                "fget" | "fset" | "fdel" => {
                    let function = match method.as_str() {
                        "fget" => state.fget(),
                        "fset" => state.fset(),
                        _ => state.fdel(),
                    };
                    if function == NONE {
                        return attribute_error(obj, &method);
                    }
                    return builtins::call(function, argc, argv);
                }
                "getter" | "setter" | "deleter" => {
                    let new_value = if argc == 0 {
                        NONE
                    } else {
                        // SAFETY: callers provide a readable argv buffer.
                        unsafe { std::slice::from_raw_parts(argv, argc) }
                            .first()
                            .copied()
                            .unwrap_or(NONE)
                    };
                    return match method.as_str() {
                        "getter" => property_copy_value(obj, new_value, NONE, NONE),
                        "setter" => property_copy_value(obj, NONE, new_value, NONE),
                        _ => property_copy_value(obj, NONE, NONE, new_value),
                    };
                }
                _ => {}
            }
        }
    }
    // Opaque extension values resolve the attribute in the extension and call
    // the bound method there, so extension-defined methods keep their exact
    // CPython call conventions.
    if value::as_ext_object(obj).is_some() {
        return modules::extension::ext_object_method(obj, &method, argc, argv);
    }
    // An exception raised by a C extension keeps the original instance, so its
    // methods (`exc.errors()`, `exc.error_count()`, ...) dispatch there.
    if let Some(extension) = value::exception_ext_object(obj) {
        if value::as_ext_object(extension).is_some() {
            return modules::extension::ext_object_method(extension, &method, argc, argv);
        }
    }
    // Template values expose only `Interpolation.convert()`.
    if let Some(result) = crate::core::template::call_method(obj, &method, argc, argv) {
        return result;
    }
    // A namespace member used as `obj.method()` is a plain value stored in
    // the namespace, not a bound method: call it without an implicit self.
    // Module namespaces of pure-Python modules use this representation, so
    // `code.InteractiveConsole(...)` must reach the stored class even though
    // it is not a zero-argument native function.
    if let Some(pairs) = value::as_namespace(obj) {
        if let Some((_, function)) = pairs.iter().find(|(name, _)| name == &method) {
            return builtins::call(*function, argc, argv);
        }
    }
    if let Some(module) = value::as_module(obj) {
        let function = modules::module_attr(module, &method);
        if exc::pending() {
            return NONE;
        }
        return builtins::call(function, argc, argv);
    }
    if method == "$super_init" {
        let args = if argc == 0 {
            Vec::new()
        } else if argv.is_null() {
            return type_error(
                "super().__init__() received arguments without an argument buffer".to_string(),
            );
        } else {
            // SAFETY: the ABI requires `argv..argv+argc` to be readable.
            unsafe { std::slice::from_raw_parts(argv, argc) }.to_vec()
        };
        return super_init(obj, &args, &[]);
    }
    // `self.$super_new([class])` materialises a `super` proxy for the runtime
    // (zero-argument `super()` cannot name its class without frame context).
    if method == "$super_new" {
        return super_proxy(obj, argc, argv);
    }
    // `BaseException` methods (`__str__`, `__repr__`, `__setstate__`,
    // `__reduce__`, `with_traceback`) live in the exception core; resolve them
    // before user-instance dispatch.
    let malformed_buffer = argc > 0 && argv.is_null();
    let exception_args: &[i64] = if argc == 0 || malformed_buffer {
        &[]
    } else {
        // SAFETY: the ABI guarantees `argv..argv+argc` is readable.
        unsafe { std::slice::from_raw_parts(argv, argc) }
    };
    if !malformed_buffer {
        if let Some(result) = crate::exc::exception_method_call(obj, &method, exception_args) {
            return result;
        }
    }
    // Instances (including user-defined exception instances) bind `self`
    // while collecting the arguments, so they skip the generic copy below
    // (one allocation instead of two).
    if value::instance_class_value(obj).is_some() {
        return instance_method(obj, &method, argc, argv);
    }
    // `Class.method(...)` resolves through the class namespace; the binding
    // kind decides whether the class or no receiver is prepended.
    if value::as_class(obj).is_some() {
        // The unbound native `dict` mapping methods are bound to a private
        // marker class; the mapping operand is the first argument.
        if value::is_dict_method_receiver(obj) {
            let Some(args) = copy_args(argc, argv) else {
                return type_error(format!(
                    "{}() received {argc} argument(s) without an argument buffer",
                    method
                ));
            };
            let roots = crate::heap::root_values(&args);
            let result = dict_native_method(&method, &args, &[]);
            crate::heap::release_roots(roots);
            return result;
        }
        return class_member_method(obj, &method, argc, argv);
    }
    let Some(args) = copy_args(argc, argv) else {
        return type_error(format!(
            "{}.{}() received {} argument(s) without an argument buffer",
            value::type_name(obj),
            method,
            argc
        ));
    };
    // Universal object protocol slots. Instances and classes were dispatched
    // above, so their own overrides keep precedence; every other receiver kind
    // answers `object.__dir__` and, for `None`, NoneType's rich comparison
    // slots (types whose own dispatchers implement rich comparison never
    // reach here with those names).
    // A `super` proxy resolves `__dir__` through the next class in the MRO
    // (`super().__dir__()` runs `object.__dir__` with the original receiver),
    // so it keeps its dedicated dispatcher below.
    if method == "__dir__" && value::as_super(obj).is_none() {
        // `object.__dir__(x)`/`str.__dir__(x)` are unbound slot wrappers: the
        // first operand is the receiver the directory is computed for.
        if let Some(type_name) = value::builtin_type_name(obj) {
            let Some((&receiver, rest)) = args.split_first() else {
                return type_error(format!(
                    "unbound method {type_name}.__dir__() needs an argument"
                ));
            };
            if !rest.is_empty() {
                return type_error(format!(
                    "object.__dir__() takes no arguments ({} given)",
                    rest.len()
                ));
            }
            return builtins::call_builtin(hydro_ir::Builtin::Dir, 1, &receiver as *const i64);
        }
        if !args.is_empty() {
            return type_error(format!(
                "object.__dir__() takes no arguments ({} given)",
                args.len()
            ));
        }
        return builtins::call_builtin(hydro_ir::Builtin::Dir, 1, &obj as *const i64);
    }
    if obj == NONE && matches!(method.as_str(), "__eq__" | "__ne__") {
        if args.len() != 1 {
            return type_error(format!("expected 1 argument, got {}", args.len()));
        }
        // CPython's NoneType slots: only another `None` compares, and every
        // other operand is left to the reflected operation.
        if args[0] == NONE {
            return if method == "__eq__" {
                value::TRUE
            } else {
                value::FALSE
            };
        }
        return value::NOT_IMPLEMENTED;
    }
    // argparse group/subparsers handles are namespaces with native methods.
    if crate::modules::argparse::is_handle(obj) {
        return crate::modules::argparse::handle_method(obj, &method, &args);
    }
    // Generators expose `send`, `throw` and `close`; async generators expose
    // the `__aiter__`/`__anext__`/`asend`/`athrow`/`aclose` protocol; tasks
    // (coroutine fibers) expose `cancel` and the result probes.
    if let Some(kind) = value::as_fiber(obj).map(|fiber| fiber.kind) {
        return match kind {
            crate::fiber::FiberKind::Generator => generator_method(obj, &method, &args),
            crate::fiber::FiberKind::AsyncGenerator => async_generator_method(obj, &method, &args),
            crate::fiber::FiberKind::Coroutine => coroutine_method(obj, &method, &args),
        };
    }
    if value::as_iter(obj).is_some() {
        return iter_method(obj, &method, &args);
    }
    if value::as_float(obj).is_some() {
        return float_method(obj, &method, &args);
    }
    if let Some(s) = value::as_str(obj) {
        // Copy the receiver before any allocation: a reference into a heap
        // object must not be read after an allocation that may collect.
        return str_method(obj, s.to_string(), &method, &args);
    }
    // Checked before `as_bytes`, which also accepts a `bytearray`.
    if value::as_bytearray(obj).is_some() {
        return bytearray_method(obj, &method, &args);
    }
    if value::as_memoryview(obj).is_some() {
        return memoryview_method(obj, &method, &args);
    }
    if value::as_dict_view(obj).is_some() {
        return dict_view_method(obj, &method, &args);
    }
    if value::as_super(obj).is_some() {
        return super_method(obj, &method, &args);
    }
    if value::as_descriptor(obj).is_some() {
        return descriptor_value_method(obj, &method, &args);
    }
    if let Some(bytes) = value::as_bytes(obj) {
        // Same rule as for strings: copy the payload out first.
        return bytes_method(obj, bytes.to_vec(), &method, &args);
    }
    if value::range_bounds(obj).is_some() {
        return range_method(obj, &method, &args);
    }
    if value::as_list(obj).is_some() {
        return list_method(obj, &method, &args);
    }
    if value::as_dict(obj).is_some() {
        return dict_method(obj, &method, &args);
    }
    if value::as_tuple(obj).is_some() {
        return tuple_method(obj, &method, &args);
    }
    if value::as_set(obj).is_some() {
        return set_method(obj, &method, &args);
    }
    if value::as_lock(obj).is_some() {
        return lock_method(obj, &method, &args);
    }
    if value::as_thread(obj).is_some() {
        return thread_method(obj, &method, &args);
    }
    if value::as_event(obj).is_some() {
        return event_method(obj, &method, &args);
    }
    if value::as_queue(obj).is_some() {
        return queue_method(obj, &method, &args);
    }
    if value::as_process(obj).is_some() {
        return process_method(obj, &method, &args);
    }
    if value::as_mp_queue(obj).is_some() {
        return mp_queue_method(obj, &method, &args);
    }
    if value::as_pool(obj).is_some() {
        return pool_method(obj, &method, &args);
    }
    if value::as_csv_writer(obj).is_some() {
        return crate::csv::writer_method(obj, &method, &args);
    }
    if value::as_file(obj).is_some() {
        return file_method(obj, &method, &args);
    }
    if value::as_std_stream(obj).is_some() {
        return std_stream_method(obj, &method, &args);
    }
    if value::as_random(obj).is_some() {
        return modules::random_method(obj, &method, &args);
    }
    if value::as_path(obj).is_some() {
        return path_method(obj, &method, &args);
    }
    if value::as_arg_parser(obj).is_some() {
        return crate::modules::argparse::method(obj, &method, &args);
    }
    if value::as_defaultdict(obj).is_some() {
        return crate::modules::collections::method(obj, &method, &args);
    }
    if value::as_pattern(obj).is_some() {
        return crate::modules::re::pattern_method(obj, &method, &args);
    }
    if value::as_match(obj).is_some() {
        return crate::modules::re::match_method(obj, &method, &args);
    }
    if value::as_socket(obj).is_some() {
        return crate::modules::socket::method(obj, &method, &args);
    }
    // Class-protocol slots of a builtin type spelling reached through a
    // method call (`int.mro()`, `type(42).mro()`), which does not read the
    // attribute first. This runs before the type-specific dispatchers: they
    // claim every method name, including the class protocol's.
    if let Some(native) = value::builtin_type_class(obj) {
        match method.as_str() {
            "mro" => {
                // `type.mro()` is bound through a class receiver (0 args) and
                // `type.mro(Cls)` is the unbound spelling (1 argument: the
                // class to describe). Both appear; CPython rejects anything
                // else.
                if let Some(err) = check_arity("type", &method, args.len(), 0, 1) {
                    return err;
                }
                let target = match args.first() {
                    Some(&operand) => match type_class_operand(operand, &method) {
                        Some(class) => class,
                        None => return NONE,
                    },
                    None => native,
                };
                return value::list_new(value::class_mro(target));
            }
            "__mro__" => return value::tuple_new(value::class_mro(native)),
            "__bases__" => {
                return value::tuple_new(
                    value::as_class(native)
                        .map(|class| class.bases.clone())
                        .unwrap_or_default(),
                )
            }
            "__base__" => {
                return value::as_class(native)
                    .and_then(|class| class.bases.first().copied())
                    .unwrap_or(NONE)
            }
            _ => {}
        }
    }
    // `dict` is a builtin function value too, so `dict.__getitem__(mapping,
    // key)` and `dict.update(mapping, **kw)` arrive here with the type value as
    // the receiver instead of through the attribute read in [`getattr`].
    if is_builtin_dict_type(obj) {
        if let Some(function) = value::native_dict_method(&method) {
            if method == "fromkeys" {
                let bound = value::partial_new(function, vec![value::dict_class()]);
                return builtins::call(bound, argc, argv);
            }
            return builtins::call(function, argc, argv);
        }
        return attribute_error(obj, &method);
    }
    // `int.__new__(cls, ...)` and the same slot on the other native scalar
    // type spellings. The class argument is explicit, so the whole argument
    // list (class first) reaches the scalar constructor.
    if method == "__new__" {
        if let Some(name) = value::builtin_type_name(obj) {
            if matches!(name, "bool" | "int" | "float" | "str" | "bytes") {
                let roots = crate::heap::root_values(&args);
                let result = builtins::scalar_new_from_args(args.len(), args.as_ptr());
                crate::heap::release_roots(roots);
                return result;
            }
        }
    }
    // `super.__init__(proxy, cls, obj)`: CPython allows re-initializing an
    // existing super object through the unbound slot. Hydro's proxies are
    // immutable, so validate the receiver and accept the call.
    if is_builtin_super(obj) && method == "__init__" {
        match args.first() {
            Some(&proxy) if value::as_super(proxy).is_some() && args.len() <= 3 => return NONE,
            _ => return type_error("super.__init__() argument must be a super object".to_string()),
        }
    }
    // The `int`/`bytes` builtin type values are function objects at runtime,
    // so `int.from_bytes(...)`/`bytes.fromhex(...)` arrive here with the type
    // value as the receiver.
    if is_builtin_int_type(obj) {
        return int_class_method(obj, &method, &args, &[]);
    }
    if is_builtin_bytes_type(obj) {
        return bytes_class_method(obj, &method, &args, &[]);
    }
    if is_builtin_float_type(obj) {
        return float_class_method(obj, &method, &args, &[]);
    }
    // `type` is the metaclass builtin: metaclasses and typing stubs reach
    // `type.__new__`/`type.__subclasscheck__` through the same value.
    if is_builtin_type_type(obj) {
        return type_class_method(obj, &method, &args, &[]);
    }
    // Unbound methods of builtin type spellings: `str.islower("ABC")`,
    // `list.append(items, 1)`. The first argument is the receiver, exactly
    // like CPython's method descriptors. Only documented method names reach
    // here (see `builtin_type_method_names`), so a typo still reports the
    // ordinary `AttributeError` at the attribute read.
    if let Some(type_name) = value::builtin_type_class(obj).and_then(value::class_display_name) {
        if builtin_type_method_names(type_name)
            .is_some_and(|methods| methods.contains(&method.as_str()))
        {
            // `str.maketrans`/`bytes.maketrans` are static methods: every
            // argument is a table operand, so none of them is the unbound
            // receiver.
            if method == "maketrans" {
                let roots = crate::heap::root_values(&args);
                let result = match type_name {
                    "str" => str_maketrans(&args),
                    "bytes" | "bytearray" => bytes_maketrans(&args),
                    _ => attribute_error(obj, &method),
                };
                crate::heap::release_roots(roots);
                return result;
            }
            let Some((&receiver, rest)) = args.split_first() else {
                return type_error(format!(
                    "unbound method {type_name}.{method}() needs an argument"
                ));
            };
            let roots = crate::heap::root_values(&args);
            // CPython's unbound slot is the native descriptor: `list.append`
            // always runs list's implementation, even when the receiver is a
            // subclass that overrides `append`. Forwarding through `call`
            // would re-enter the override (`super().append` recursion).
            let result = match type_name {
                "list" | "tuple" | "set" | "frozenset" => {
                    container_method(type_name, receiver, &method, rest)
                }
                "dict" => dict_method(receiver, &method, rest),
                "str" => {
                    let text = value::as_str(receiver).unwrap_or_default().to_string();
                    str_method(receiver, text, &method, rest)
                }
                "bytes" => {
                    let bytes = value::as_bytes(receiver)
                        .map(|bytes| bytes.to_vec())
                        .unwrap_or_default();
                    bytes_method(receiver, bytes, &method, rest)
                }
                "bytearray" => bytearray_method(receiver, &method, rest),
                "range" => range_method(receiver, &method, rest),
                "memoryview" => memoryview_method(receiver, &method, rest),
                _ => call(
                    receiver,
                    method.as_ptr(),
                    method.len(),
                    rest.len(),
                    rest.as_ptr(),
                ),
            };
            crate::heap::release_roots(roots);
            return result;
        }
    }
    if is_integer_value(obj) {
        return int_method(obj, &method, &args, &[]);
    }
    // Reified frames expose `clear()`; every other name is an ordinary
    // attribute error. A non-frame receiver never reaches this branch.
    if value::as_frame(obj).is_some() {
        return match method.as_str() {
            "clear" => exc::frame_clear(obj).unwrap_or_else(|| attribute_error(obj, &method)),
            _ => attribute_error(obj, &method),
        };
    }
    // Generic attribute call on a callable value: CPython evaluates
    // `f.method(...)` as `getattr(f, "method")(...)`. Generated functions are
    // not covered by the native method tables above, but their attribute
    // surface is (`unittest.mock` publishes `patch.object` and friends this
    // way).
    if value::as_function(obj).is_some() {
        let callee = getattr(obj, method.as_ptr(), method.len());
        if exc::pending() {
            return NONE;
        }
        let roots = crate::heap::root_values(&args);
        let result = crate::builtins::call(callee, args.len(), args.as_ptr());
        crate::heap::release_roots(roots);
        return result;
    }
    attribute_error(obj, &method)
}

thread_local! {
    /// Class whose body defines the method currently running on this thread.
    ///
    /// CPython's zero-argument `super()` reads the `__class__` cell the class
    /// body closes over. Generated code passes that class explicitly when it is
    /// a module-level binding; for every other class (one defined inside a
    /// function, or a base's method reached through a subclass) the runtime
    /// records the class that owns the resolved method here, so the search
    /// still starts after the class whose body contains the call instead of
    /// after the receiver's class. The value is restored on drop, so nested
    /// calls see their own defining class.
    static DEFINING_CLASS: Cell<i64> = const { Cell::new(NONE) };
}

/// Records the defining class of a running method for zero-argument `super()`.
///
/// Entering with [`NONE`] (a call with no class body behind it) leaves the
/// enclosing value untouched.
pub(crate) struct DefiningClassGuard {
    previous: Option<i64>,
}

impl DefiningClassGuard {
    /// Makes `class` the defining class until the guard is dropped.
    pub(crate) fn enter(class: i64) -> Self {
        let previous = if class == NONE {
            None
        } else {
            Some(DEFINING_CLASS.with(|slot| slot.replace(class)))
        };
        Self { previous }
    }
}

impl Drop for DefiningClassGuard {
    fn drop(&mut self) {
        if let Some(previous) = self.previous {
            DEFINING_CLASS.with(|slot| slot.set(previous));
        }
    }
}

/// The class body that contains the running method, or [`NONE`] when the
/// current thread is not executing a method.
pub(crate) fn defining_class() -> i64 {
    DEFINING_CLASS.with(|slot| slot.get())
}

/// Implements the lowered `super().__init__(...)` form.
///
/// Python resolves the initializer on the class after the one that defines the
/// current method. [`defining_class`] names that class for a method invoked
/// through the runtime; without it the search starts after the receiver's
/// class, which is the same position for the common `__init__` case and, with
/// the C3 linearization, follows the full MRO so diamond hierarchies reach the
/// shared ancestor exactly once.
fn super_init(obj: i64, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    // Native exception instances carry their `__init__` in the exception core,
    // not in the frozen class namespace, so `class_lookup_after` would stop at
    // `object.__init__` and reject the arguments. BaseException.__init__
    // accepts any positional arguments (it stores them as `self.args`).
    if value::exception_data(obj).is_some() {
        if !keywords.is_empty() {
            return type_error("BaseException.__init__() takes no keyword arguments".to_string());
        }
        return crate::exc::exception_method_call(obj, "__init__", args).unwrap_or(NONE);
    }
    let class_receiver = value::as_class(obj).is_some();
    let class = match value::instance_class_value(obj) {
        Some(class) => class,
        // A class receiver means `super()` runs in a metaclass hook
        // (`Meta.__init__`/`Meta.__new__`): the search walks the metaclass
        // MRO and `type.__init__`/`type.__new__` receives the new class.
        None if class_receiver => {
            let metaclass = value::class_metaclass(obj);
            if metaclass == NONE {
                value::native_type_class()
            } else {
                metaclass
            }
        }
        None => return type_error("super(): __self__ is not a class instance".to_string()),
    };
    let start = match defining_class() {
        defining if defining != NONE && value::class_mro(class).contains(&defining) => defining,
        _ => class,
    };
    let Some((owner, entry)) = value::class_lookup_after_owner(class, start, "__init__") else {
        return NONE;
    };
    // `type.__init__` is the no-op tail of a metaclass `__init__` chain: Hydro's
    // native `type` class carries no `__init__` entry, so the search reaches
    // `object.__init__`. CPython's `type.__init__(name, bases, ns)` accepts and
    // ignores those arguments, so do not run the object initializer (it would
    // reject them).
    if class_receiver && value::is_object_class(owner) {
        return NONE;
    }
    if let value::ClassEntry::Method(_, function) = &entry {
        if let Some(function) = value::as_function(*function) {
            if let value::FunctionBody::Native { module, name } = &function.body {
                if *module == "threading" && *name == "_threadbase_init" {
                    return NONE;
                }
            }
        }
    }
    // The base initializer now runs with its own class as the `super()` start
    // position, so a chain of `super().__init__()` calls walks the MRO once.
    let _defining_guard = DefiningClassGuard::enter(owner);
    call_bound_entry(obj, class, entry, "__init__", args, keywords)
}

/// `self.$super_new([class])`: materialises a `super` proxy.
///
/// Zero-argument `super()` starts after the class whose body contains the call:
/// the generated code passes that class when it is a module-level binding, and
/// otherwise the runtime recorded it when the method was entered (see
/// [`defining_class`]). An explicit class argument is validated against the
/// receiver's linearization.
pub(crate) fn super_proxy(obj: i64, argc: usize, argv: *const i64) -> i64 {
    // `__self__` may be an instance (ordinary method) or a class object
    // (`classmethod` calling `super()`), matching CPython's second argument.
    let start = match value::instance_class_value(obj) {
        Some(class) => class,
        None if value::as_class(obj).is_some() => obj,
        None => return type_error("super(): no arguments".to_string()),
    };
    if argc == 0 {
        let defining = defining_class();
        if defining != NONE && value::class_mro(start).contains(&defining) {
            return value::super_new(defining, obj);
        }
        return value::super_new(start, obj);
    }
    if argv.is_null() || argc > isize::MAX as usize / std::mem::size_of::<i64>() {
        return type_error("super() received arguments without an argument buffer".to_string());
    }
    // SAFETY: ABI contract: `argv` points at `argc` readable values.
    let args = unsafe { std::slice::from_raw_parts(argv, argc) };
    if args.len() != 1 {
        return type_error("super() takes at most 1 argument here".to_string());
    }
    // The class operand may be a builtin type spelling (`super(int, ...)`),
    // which names the cached class in this runtime.
    let class = value::normalize_class_base(args[0]);
    if value::as_class(class).is_none() {
        return type_error(format!(
            "super() argument 1 must be a type, not '{}'",
            value::type_name(args[0])
        ));
    }
    if !value::class_mro(start).contains(&class) {
        return type_error(
            "super(type, obj): obj must be an instance or subtype of type".to_string(),
        );
    }
    value::super_new(class, obj)
}

/// The class whose linearization a `super()` proxy delegates through.
///
/// CPython's `supercheck` picks this receiver class:
/// - an instance uses its class (`super(C, obj)` searches `type(obj)`'s MRO);
/// - a class object that derives from the start class keeps itself
///   (`classmethod` bodies: `super(B, cls)` with `issubclass(cls, B)`);
/// - any other class object uses its metatype, which is what makes
///   `super().mro()` inside `class Meta(type)` reach `type.mro` (the new class
///   is an instance of `Meta`, not a subclass of it);
/// - every other object uses its type.
fn super_owner(object: i64, start: i64) -> Option<i64> {
    if let Some(class) = value::instance_class_value(object) {
        return Some(class);
    }
    if value::as_class(object).is_some() {
        if value::is_subclass_of(object, start) {
            return Some(object);
        }
        let metaclass = value::class_metaclass(object);
        return Some(if metaclass == NONE {
            value::native_class("type")
        } else {
            metaclass
        });
    }
    let class = value::type_class(object);
    (class != NONE).then_some(class)
}

/// `super().__self_class__`: the receiver class `supercheck` computed.
fn super_receiver_class(object: i64, start: i64) -> Option<i64> {
    if value::as_class(object).is_some() {
        return super_owner(object, start);
    }
    if let Some(class) = value::instance_class_value(object) {
        return Some(class);
    }
    Some(value::type_class(object))
}

/// Resolves a `super()` attribute that belongs to a native base type.
///
/// Class namespaces only record their own entries, so a subclass of a builtin
/// container (`class L(list)`) has no `append` entry anywhere in its MRO even
/// though `L().append` works. `super().append` must therefore dispatch through
/// the native type's slot. Returns a callable with the receiver already
/// applied, suitable for both the attribute and the direct-call paths.
fn super_native_method(state: &value::SuperState, attr: &str) -> Option<i64> {
    if state.object == NONE {
        return None;
    }
    let owner = super_owner(state.object, state.class)?;
    let mro = value::class_mro(owner);
    let position = if mro.first().copied() == Some(state.class) {
        1
    } else {
        mro.iter()
            .position(|&class| class == state.class)
            .map(|index| index + 1)?
    };
    for &ancestor in mro.get(position.min(mro.len())..).unwrap_or(&[]) {
        let Some(name) = value::class_display_name(ancestor) else {
            continue;
        };
        // Only a genuine native type counts: a user class that happens to be
        // named `list` is not the builtin container.
        if value::native_class(name) != ancestor {
            continue;
        }
        if !builtin_type_method_names(name).is_some_and(|names| names.contains(&attr)) {
            continue;
        }
        // Resolve the unbound slot exactly as the source spelling `list.append`
        // does (a native class id canonicalizes through the builtin value),
        // then bind the instance as the first argument.
        let Some(builtin) = hydro_ir::Builtin::from_name(name) else {
            continue;
        };
        let spelling = value::builtin_function_new(builtin);
        let spelling_roots = crate::heap::root_values(&[spelling]);
        let unbound = getattr(spelling, attr.as_ptr(), attr.len());
        crate::heap::release_roots(spelling_roots);
        if exc::pending() {
            exc::clear();
            continue;
        }
        let roots = crate::heap::root_values(&[unbound]);
        let bound = value::partial_new(unbound, vec![state.object]);
        crate::heap::release_roots(roots);
        return Some(bound);
    }
    None
}

/// Calls `super(...).name(...)` through the proxy's MRO position.
fn super_method(proxy: i64, method: &str, args: &[i64]) -> i64 {
    let Some(state) = value::as_super(proxy) else {
        return attribute_error(proxy, method);
    };
    let Some(owner) = super_owner(state.object, state.class) else {
        return attribute_error(proxy, method);
    };
    let Some((entry_owner, entry)) = value::class_lookup_after_owner(owner, state.class, method)
    else {
        if let Some(callable) = super_native_method(state, method) {
            let roots = crate::heap::root_values(&[callable]);
            let result = crate::builtins::call(callable, args.len(), args.as_ptr());
            crate::heap::release_roots(roots);
            return result;
        }
        if std::env::var_os("HYDRO_DEBUG_SUPER").is_some() {
            let mro: Vec<&str> = value::class_mro(owner)
                .iter()
                .map(|&class| value::class_display_name(class).unwrap_or("<non-class>"))
                .collect();
            eprintln!(
                "super call miss: method={method} start={} object={} owner={} mro={mro:?}",
                value::class_display_name(state.class).unwrap_or("<non-class>"),
                value::type_name_of(state.object),
                value::class_display_name(owner).unwrap_or("<non-class>"),
            );
        }
        return attribute_error(proxy, method);
    };
    // `type.__init__(name, bases, ns)` is the no-op tail of a metaclass
    // `__init__` chain. Hydro's native `type` class carries no entry, so the
    // MRO search reaches `object.__init__`, which would reject the three class
    // arguments. A class receiver (`super(Meta, cls).__init__(...)`) therefore
    // stops here instead.
    if method == "__init__"
        && value::as_class(state.object).is_some()
        && value::is_object_class(entry_owner)
    {
        return NONE;
    }
    // The method that runs belongs to `entry_owner`; a `super()` inside its
    // body must continue after that class, not after the receiver's.
    let _defining_guard = DefiningClassGuard::enter(entry_owner);
    call_bound_entry(state.object, owner, entry, method, args, &[])
}

/// Reads `super(...).name` through the proxy's MRO position.
fn super_getattr(proxy: i64, attr: &str) -> Option<i64> {
    let state = value::as_super(proxy)?;
    // The proxy's own data attributes, before the delegated MRO search.
    match attr {
        "__thisclass__" => return Some(state.class),
        "__self__" => return Some(state.object),
        "__self_class__" => {
            if state.object == NONE {
                return None;
            }
            return super_receiver_class(state.object, state.class);
        }
        _ => {}
    }
    let owner = super_owner(state.object, state.class)?;
    let entry = value::class_lookup_after(owner, state.class, attr);
    if entry.is_none() {
        if let Some(callable) = super_native_method(state, attr) {
            return Some(callable);
        }
    }
    if entry.is_none() && std::env::var_os("HYDRO_DEBUG_SUPER").is_some() {
        let mro: Vec<&str> = value::class_mro(owner)
            .iter()
            .map(|&class| value::class_display_name(class).unwrap_or("<non-class>"))
            .collect();
        eprintln!(
            "super getattr miss: attr={attr} start={} object={} owner={} mro={mro:?}",
            value::class_display_name(state.class).unwrap_or("<non-class>"),
            value::type_name_of(state.object),
            value::class_display_name(owner).unwrap_or("<non-class>"),
        );
    }
    let entry = entry?;
    match entry {
        value::ClassEntry::Method(MethodKind::Property, function) => {
            let args = [state.object];
            Some(builtins::call(function, 1, args.as_ptr()))
        }
        value::ClassEntry::Method(kind, function) => {
            // Bind the entry that resolution actually found. Returning a
            // name-bound method would re-resolve from the receiver's class
            // and pick up the override this `super()` call runs past.
            Some(super_bound_value(kind, function, state.object, owner))
        }
        value::ClassEntry::Attr(value) => {
            if let Some(result) = descriptor_get(value, state.object, owner) {
                return Some(result);
            }
            if value::as_function(value).is_some() {
                return Some(value::bound_method_new(state.object, attr.to_string()));
            }
            Some(value)
        }
    }
}

/// Callable for a method resolved through `super(...)`.
///
/// Static methods stay unbound, classmethods bind the owner class, and normal
/// methods bind the receiver, matching [`call_bound_entry`] without
/// re-resolving the name.
fn super_bound_value(kind: MethodKind, function: i64, receiver: i64, owner: i64) -> i64 {
    match kind {
        MethodKind::Staticmethod => function,
        MethodKind::Classmethod => value::partial_new(function, vec![owner]),
        MethodKind::Normal | MethodKind::Property => value::partial_new(function, vec![receiver]),
    }
}

/// Calls one class-namespace entry with Python's receiver binding.
fn call_bound_entry(
    receiver: i64,
    owner: i64,
    entry: value::ClassEntry,
    method: &str,
    args: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
    let (kind, function) = match entry {
        value::ClassEntry::Attr(value) => {
            // A descriptor instance resolves through `__get__` first.
            if let Some(result) = descriptor_get(value, receiver, owner) {
                if exc::pending() {
                    return NONE;
                }
                return builtins::call(result, args.len(), args.as_ptr());
            }
            if value::as_function(value).is_some() && is_descriptor_function(value) {
                (MethodKind::Normal, value)
            } else {
                return builtins::call(value, args.len(), args.as_ptr());
            }
        }
        value::ClassEntry::Method(kind, function) => (kind, function),
    };
    let bound = match kind {
        MethodKind::Normal | MethodKind::Property => Some(receiver),
        MethodKind::Classmethod => Some(owner),
        MethodKind::Staticmethod => None,
    };
    if !value::function_signature(function).is_empty() && value::function_full_entry(function) != 0
    {
        // Record the class whose namespace owns this method so a
        // zero-argument `super()` inside its body starts after it. The entry
        // is trusted only when it really is this function's defining class;
        // otherwise the caller's context (a `super()` chain, a base hook) is
        // kept.
        let defining = value::class_lookup_owner(owner, method)
            .filter(|&candidate| value::class_own_function(candidate, method) == Some(function));
        let _defining_guard = defining.map(DefiningClassGuard::enter);
        return call_user_method_kw(
            bound.unwrap_or(receiver),
            owner,
            kind,
            function,
            method,
            args,
            &KeywordArgs {
                items: keywords.to_vec(),
            },
        );
    }
    // A bound method carries its own keyword handling: forward the named
    // arguments to the receiver's method table instead of rejecting them.
    // This is how `super().__new__(mcls, name, bases, ns, **kwds)` reaches
    // `type.__new__`, which forwards class-header keywords to the new class's
    // `__init_subclass__`; `__call__` forwards them to the constructor and
    // `__prepare__` ignores them.
    let forwards_keywords = matches!(method, "__new__" | "__call__" | "__prepare__")
        && value::as_function(function).is_some_and(|function| {
            matches!(&function.body, value::FunctionBody::BoundMethod { .. })
        });
    if !keywords.is_empty() && !forwards_keywords {
        let name = &keywords[0].0;
        return type_error(format!(
            "{method}() got an unexpected keyword argument '{name}'"
        ));
    }
    let mut call_args = Vec::with_capacity(args.len() + 1);
    call_args.extend(bound);
    call_args.extend_from_slice(args);
    if keywords.is_empty() {
        builtins::call(function, call_args.len(), call_args.as_ptr())
    } else {
        let roots_source: Vec<i64> = keywords.iter().map(|(_, item)| *item).collect();
        let roots = crate::heap::root_values(&roots_source);
        let mut pairs: Vec<i64> = Vec::with_capacity(keywords.len() * 2);
        for (name, item) in keywords {
            pairs.push(value::str_alloc(name.clone()));
            pairs.push(*item);
        }
        let result = builtins::call_kw(
            function,
            call_args.len(),
            call_args.as_ptr(),
            keywords.len(),
            pairs.as_ptr(),
        );
        crate::heap::release_roots(roots);
        result
    }
}

/// Whether the class overrides `object.__new__` (CPython's
/// `tp_new != object_new`).
///
/// The answer decides whether `object.__init__` tolerates extra arguments: a
/// class that supplies its own allocator has already consumed them, while a
/// bare class rejects them.
pub(crate) fn class_has_custom_new(class: i64) -> bool {
    value::class_has_custom_new(class)
}

fn instance_method(obj: i64, method: &str, argc: usize, argv: *const i64) -> i64 {
    if crate::modules::asyncio::is_task_group(obj) {
        return crate::modules::asyncio::task_group_method(obj, method, argc, argv);
    }
    if argc > 0 && (argv.is_null() || argc > isize::MAX as usize / std::mem::size_of::<i64>()) {
        return type_error(format!(
            "{}.{}() received {} argument(s) without an argument buffer",
            value::type_name_of(obj),
            method,
            argc
        ));
    }
    let Some(class) = value::instance_class_value(obj) else {
        return attribute_error(obj, method);
    };
    // CPython 3.12+ deprecates `gen.throw(typ, val, tb)`; the coroutine
    // wrapper sees the raw call-site arity here, before the signature binder
    // fills the optional slots with their `None` defaults.
    if method == "throw"
        && argc > 1
        && matches!(
            value::class_lookup(class, "__coroutine_wrapper__"),
            Some(value::ClassEntry::Attr(marker)) if marker == value::TRUE
        )
    {
        warn_throw_signature("throw");
    }
    let entry = value::class_lookup(class, method);
    // A class whose namespace stores `__hash__ = None` (explicitly, or the
    // implicit slot class creation installs when `__eq__` is defined) is
    // unhashable; `hash(instance)` dispatches through this call path.
    if method == "__hash__"
        && matches!(&entry, Some(value::ClassEntry::Attr(value)) if *value == NONE)
    {
        return type_error(format!(
            "unhashable type: '{}'",
            value::class_display_name(class).unwrap_or("object")
        ));
    }
    // CPython's `object.__init__`: extra arguments are tolerated only when the
    // type overrides `object.__new__` — the allocator consumed them already
    // (`class N(int): pass`; `enum` calls a member's `__init__` after
    // constructing it through `int.__new__`) — while a plain class rejects
    // them with the exact-one-argument error.
    if method == "__init__" {
        if let Some(value::ClassEntry::Method(_, function)) = &entry {
            if value::is_object_init(*function) {
                if argc == 0
                    || value::scalar_payload(obj).is_some()
                    || value::class_has_custom_new(class)
                {
                    return NONE;
                }
                return type_error(format!(
                    "{}.__init__() takes exactly one argument (the instance to initialize)",
                    value::class_display_name(class).unwrap_or("object")
                ));
            }
        }
    }
    // Python's precedence: a data descriptor wins over the instance
    // dictionary, which wins over a normal method / non-data descriptor.
    if let Some(entry) = &entry {
        if let Some(result) = data_descriptor_get(obj, class, entry) {
            if exc::pending() {
                return NONE;
            }
            return builtins::call(result, argc, argv);
        }
        if !is_data_descriptor(entry) {
            if let Some(attribute) = value::instance_attr(obj, method) {
                return builtins::call(attribute, argc, argv);
            }
        }
    } else if let Some(attribute) = value::instance_attr(obj, method) {
        return builtins::call(attribute, argc, argv);
    }
    // A class instance deriving from a native container inherits that
    // container's method surface (`class L(list); L().append(x)`). The methods
    // run against the payload the instance carries; a name the class (or a
    // non-native ancestor) defines itself keeps the ordinary class path, and
    // the native container class's own wrapper slot (`copy`) is redirected
    // here so it cannot delegate back into the same instance.
    if let Some(type_name) = container_subclass_type_name(obj) {
        let inherited =
            value::class_lookup_owner(class, method).is_none_or(value::is_cached_type_class);
        if inherited
            && builtin_type_method_names(type_name).is_some_and(|names| names.contains(&method))
        {
            let args = if argc == 0 {
                Vec::new()
            } else {
                // SAFETY: checked above; caller contract.
                unsafe { std::slice::from_raw_parts(argv, argc) }.to_vec()
            };
            return container_method(type_name, obj, method, &args);
        }
    }
    let Some(entry) = entry else {
        // CPython compiles `obj.name(args)` as an attribute read followed by
        // a call, so a name that only the class's `__getattr__` answers still
        // dispatches (`NameLookupTracer.make_decorator(...)`). Resolve the
        // name through the attribute protocol, which runs the hook exactly
        // once and propagates its exceptions, then call the result. The hook
        // is consulted only in this arm: an existing class or instance
        // attribute never reaches it.
        if instance_attribute_hook(class, "__getattr__").is_some() {
            let callable = getattr(obj, method.as_ptr(), method.len());
            if exc::pending() {
                return NONE;
            }
            return builtins::call(callable, argc, argv);
        }
        // A heap class deriving from a native container inherits the builtin
        // method surface (`class L(list): pass; L().append(1)`).
        if let Some(name) = native_builtin_base_name(obj) {
            if builtin_type_method_names(name).is_some_and(|names| names.contains(&method)) {
                let args = if argc == 0 {
                    Vec::new()
                } else {
                    // SAFETY: caller contract.
                    unsafe { std::slice::from_raw_parts(argv, argc) }.to_vec()
                };
                return match name {
                    "list" => list_method(obj, method, &args),
                    "dict" => dict_method(obj, method, &args),
                    "tuple" => tuple_method(obj, method, &args),
                    "set" | "frozenset" => set_method(obj, method, &args),
                    "str" => {
                        let text = value::as_str(obj).unwrap_or_default().to_string();
                        str_method(obj, text, method, &args)
                    }
                    "bytes" => {
                        let bytes = value::as_bytes(obj).map(|b| b.to_vec()).unwrap_or_default();
                        bytes_method(obj, bytes, method, &args)
                    }
                    "bytearray" => bytearray_method(obj, method, &args),
                    "range" => range_method(obj, method, &args),
                    "memoryview" => memoryview_method(obj, method, &args),
                    _ => attribute_error(obj, method),
                };
            }
        }
        // A scalar subclass instance inherits the wrapped builtin's method
        // surface (`class S(str): pass; S('a').upper()`).
        if let Some(payload) = value::scalar_payload(obj) {
            return call(payload, method.as_ptr(), method.len(), argc, argv);
        }
        // A subclass of a native container (`class L(list): pass`) inherits
        // the wrapped container's method surface the same way. The native
        // methods operate on the payload stored in the instance, so dispatch
        // on the instance itself rather than on an unwrapped value.
        let args = if argc == 0 {
            Vec::new()
        } else {
            // SAFETY: checked above; caller contract.
            unsafe { std::slice::from_raw_parts(argv, argc) }.to_vec()
        };
        // `bytearray` must be checked before `bytes`, which also accepts a
        // bytearray receiver.
        if value::as_bytearray(obj).is_some() {
            return bytearray_method(obj, method, &args);
        }
        if let Some(bytes) = value::as_bytes(obj) {
            return bytes_method(obj, bytes.to_vec(), method, &args);
        }
        if value::as_memoryview(obj).is_some() {
            return memoryview_method(obj, method, &args);
        }
        if value::as_list(obj).is_some() {
            return list_method(obj, method, &args);
        }
        if value::as_dict(obj).is_some() {
            return dict_method(obj, method, &args);
        }
        if value::as_tuple(obj).is_some() {
            return tuple_method(obj, method, &args);
        }
        if value::as_set(obj).is_some() {
            return set_method(obj, method, &args);
        }
        return attribute_error(obj, method);
    };
    let args = if argc == 0 {
        Vec::new()
    } else {
        // SAFETY: checked above; caller contract.
        unsafe { std::slice::from_raw_parts(argv, argc) }.to_vec()
    };
    call_bound_entry(obj, class, entry, method, &args, &[])
}

/// Whether a function value stored as a plain class attribute behaves as a
/// descriptor (binds the receiver).
///
/// CPython's function objects implement `__get__`; C-level callables
/// (`builtin_function_or_method`, extension functions, HNA functions) do not,
/// so `class C: f = os.unlink` keeps `C().f(name)` unbound. Partial objects,
/// bound methods and the `operator` callables are likewise not descriptors.
///
/// Two native shapes are descriptors too, because CPython implements them as
/// method wrappers rather than plain C functions:
///
/// * a native function installed as a class attribute whose declared
///   signature starts with a parameter named `self` — the shared binder
///   already dispatches that shape for class-body methods, so a decorated or
///   otherwise attached assertion binds its receiver the same way;
/// * the native scalar slots (`__scalar_str__`, `__scalar_repr__`,
///   `__scalar_format__`), which are `int`/`str`/... slot wrappers. `enum.py`
///   copies `int.__str__` onto an `IntEnum` class, and CPython's wrapper
///   descriptor binds there; a plain `builtin_function_or_method` still does
///   not.
fn is_descriptor_function(item: i64) -> bool {
    let Some(function) = value::as_function(item) else {
        return false;
    };
    match &function.body {
        value::FunctionBody::Wrapper { .. }
        | value::FunctionBody::Host { .. }
        | value::FunctionBody::ContextFunction { .. }
        | value::FunctionBody::Exec { .. } => true,
        value::FunctionBody::Native { module, name } => {
            if *module == "builtins"
                && matches!(
                    *name,
                    "__scalar_str__" | "__scalar_repr__" | "__scalar_format__"
                )
            {
                return true;
            }
            value::function_signature(item)
                .first()
                .is_some_and(|param| param.name == "self")
        }
        _ => false,
    }
}

/// Whether a function value is a Python-defined function descriptor.
///
/// CPython's `function` type implements `__get__`; bound methods, `partial`,
/// native callables and builtin type spellings do not reach this shape.
fn is_plain_function(function: i64) -> bool {
    value::as_function(function).is_some_and(|function| {
        matches!(
            &function.body,
            value::FunctionBody::Wrapper { .. }
                | value::FunctionBody::Host { .. }
                | value::FunctionBody::Exec { .. }
        )
    })
}

/// `function.__get__(instance, owner)`: binds a plain Python function.
///
/// With a receiver this yields a bound method (so `f.__get__(obj, C)()` and
/// `inspect.getattr_static`'s static lookup see the same callable as class
/// attribute access); `instance is None` returns the function itself, exactly
/// like CPython's `function_descr_get`.
extern "C" fn function_get_trampoline(argv: *const i64) -> i64 {
    // SAFETY: the binder passes the three declared slots in order.
    let function = unsafe { *argv };
    let instance = unsafe { *argv.add(1) };
    if instance == NONE {
        return function;
    }
    let name = value::as_function(function)
        .map(|function| function.name.clone())
        .unwrap_or_else(|| "function".to_string());
    value::bound_method_snapshot(instance, name, function)
}

/// Builds the `function.__get__` bound method for `function`.
fn function_descriptor_get_value(function: i64) -> i64 {
    let getter = value::native_function_new("builtins", "function.__get__", 3);
    value::function_set_signature(
        getter,
        vec![
            value::ParamMeta {
                name: "self".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
            value::ParamMeta {
                name: "instance".to_string(),
                kind: ParamKind::PosOnly,
                default: None,
            },
            value::ParamMeta {
                name: "owner".to_string(),
                kind: ParamKind::PosOnly,
                default: Some(NONE),
            },
        ],
    );
    value::function_set_full_entry(getter, function_get_trampoline as *const () as usize);
    let roots = crate::heap::root_values(&[function, getter]);
    let bound = value::partial_new(getter, vec![function]);
    crate::heap::release_roots(roots);
    bound
}

/// Whether a class-namespace entry is a data descriptor.
///
/// Properties are data descriptors; an object whose class implements
/// `__set__` or `__delete__` is one too. Plain functions and other values are
/// non-data descriptors (they have `__get__` at most).
fn is_data_descriptor(entry: &value::ClassEntry) -> bool {
    match entry {
        value::ClassEntry::Method(MethodKind::Property, _) => true,
        value::ClassEntry::Method(_, _) => false,
        value::ClassEntry::Attr(value) => {
            if let Some(state) = value::as_descriptor(*value) {
                // `property` and the `type.__annotations__` getset descriptor
                // are data descriptors; `classmethod` and `staticmethod` are
                // non-data descriptors.
                return matches!(
                    state.kind,
                    value::DescriptorKind::Property | value::DescriptorKind::TypeAnnotations
                );
            }
            descriptor_method(*value, "__set__").is_some()
                || descriptor_method(*value, "__delete__").is_some()
        }
    }
}

/// Reads a data descriptor stored in a class namespace.
///
/// Returns `None` when the entry is not a data descriptor (the instance
/// dictionary then wins) and `Some(NONE)` when it is one without `__get__`
/// (CPython raises `AttributeError` for that shape).
pub(crate) fn data_descriptor_get(
    instance: i64,
    owner: i64,
    entry: &value::ClassEntry,
) -> Option<i64> {
    match entry {
        value::ClassEntry::Method(MethodKind::Property, function) => {
            // A property getter takes exactly the instance: the descriptor
            // call binds the receiver and passes no extra arguments.
            let result = call_descriptor(
                owner,
                MethodKind::Normal,
                *function,
                "property",
                instance,
                &[],
            );
            Some(result)
        }
        value::ClassEntry::Method(_, _) => None,
        value::ClassEntry::Attr(value) => {
            if !is_data_descriptor(entry) {
                return None;
            }
            // A data descriptor with only `__set__`/`__delete__` has no
            // getter: reading falls back to the instance dictionary.
            descriptor_get(*value, instance, owner)
        }
    }
}

/// Returns the class and resolved method of `name` on the class of the
/// descriptor object `value`.
fn descriptor_method(value: i64, name: &str) -> Option<(i64, MethodKind, i64)> {
    let class = value::as_instance(value)?.class;
    match value::class_lookup(class, name)? {
        value::ClassEntry::Method(kind, function) => Some((class, kind, function)),
        value::ClassEntry::Attr(function) if value::is_python_function(function) => {
            Some((class, MethodKind::Normal, function))
        }
        value::ClassEntry::Attr(_) => None,
    }
}

/// Binds a built-in descriptor value for an instance/class access.
///
/// `classmethod` produces a partial applying the owner class, `staticmethod`
/// returns its target unchanged, and `property` evaluates its getter for an
/// instance (class access returns the property object itself).
fn bind_builtin_descriptor(
    descriptor: i64,
    state: &value::DescriptorState,
    instance: i64,
    owner: i64,
) -> i64 {
    match state.kind {
        value::DescriptorKind::Classmethod => value::partial_new(state.target, vec![owner]),
        value::DescriptorKind::Staticmethod => state.target,
        value::DescriptorKind::Property => {
            if instance == NONE {
                return descriptor;
            }
            let getter = state.fget();
            if getter == NONE {
                // A blank `property()` has no `fget`: reading through it is an
                // `AttributeError` naming the attribute and owner, not a call
                // of `None`.
                return property_missing_accessor(owner, state, "getter");
            }
            call_receiver_callable(getter, instance, owner, "property", &[])
        }
        value::DescriptorKind::TypeAnnotations => {
            // Class access through a namespace: report the owner's own
            // annotations, never a fabricated value.
            value::class_annotations(owner).unwrap_or(NONE)
        }
    }
}

/// Calls a bound method that snapshotted its class function at attribute read.
///
/// Reassignment of the instance (or class) attribute after the method value was
/// created must not retarget it, so the stored function is invoked with the
/// receiver bound as for a normal method instead of resolving the name again.
pub(crate) fn call_bound_snapshot(
    receiver: i64,
    function: i64,
    method: &str,
    argc: usize,
    argv: *const i64,
) -> i64 {
    let Some(_recursion) = crate::fiber::enter_python_call() else {
        return crate::fiber::recursion_error();
    };
    let args: &[i64] = if argc == 0 || argv.is_null() {
        &[]
    } else {
        // SAFETY: the caller guarantees `argc` initialized values at `argv`.
        unsafe { std::slice::from_raw_parts(argv, argc) }
    };
    let owner = if value::as_class(receiver).is_some() {
        receiver
    } else {
        value::instance_class_value(receiver).unwrap_or(receiver)
    };
    call_bound_entry(
        receiver,
        owner,
        value::ClassEntry::Method(MethodKind::Normal, function),
        method,
        args,
        &[],
    )
}

/// Resolves the underlying function of a bound-method value, preferring the
/// function snapshot captured when the attribute was read.
pub(crate) fn bound_method_function_of(obj: i64) -> Option<i64> {
    let function = value::as_function(obj)?;
    if let value::FunctionBody::BoundMethod {
        receiver,
        method,
        function,
    } = &function.body
    {
        if *function != NONE {
            return Some(*function);
        }
        return bound_method_function(*receiver, method);
    }
    None
}

/// The function object bound by `f = receiver.method`: `f.__func__`.
///
/// A bound value that did not snapshot its function stores `(receiver, method
/// name)`, so the function is re-resolved through the receiver's class (or its
/// metaclass), honoring descriptors stored in dynamic class namespaces
/// (`staticmethod(...)`, `classmethod(...)`); a bound classmethod descriptor
/// unwraps to its target.
pub(crate) fn bound_method_function(receiver: i64, method: &str) -> Option<i64> {
    let class = if value::as_class(receiver).is_some() {
        receiver
    } else {
        value::instance_class_value(receiver)?
    };
    let entry = match value::class_lookup(class, method) {
        Some(entry) => entry,
        None => {
            let metaclass = value::class_metaclass(class);
            if metaclass == NONE {
                return None;
            }
            value::class_lookup(metaclass, method)?
        }
    };
    match entry {
        value::ClassEntry::Method(MethodKind::Property, _) => None,
        value::ClassEntry::Method(_, function) => Some(function),
        value::ClassEntry::Attr(item) => {
            let instance = if value::as_class(receiver).is_some() {
                NONE
            } else {
                receiver
            };
            let resolved = descriptor_get(item, instance, class)?;
            match value::as_function(resolved).map(|function| &function.body) {
                Some(value::FunctionBody::Partial {
                    function: inner, ..
                }) => Some(*inner),
                _ => Some(resolved),
            }
        }
    }
}

/// Calls a callable with `receiver` bound as its first positional argument.
///
/// Generated functions bind through the keyword binder (so defaults and
/// keyword-only slots apply); native callables and classes receive the
/// receiver directly.
fn call_receiver_callable(
    target: i64,
    receiver: i64,
    owner: i64,
    method: &str,
    args: &[i64],
) -> i64 {
    if !value::function_signature(target).is_empty() && value::function_full_entry(target) != 0 {
        return call_user_method_kw(
            receiver,
            owner,
            MethodKind::Normal,
            target,
            method,
            args,
            &KeywordArgs { items: Vec::new() },
        );
    }
    let mut call_args = Vec::with_capacity(args.len() + 1);
    call_args.push(receiver);
    call_args.extend_from_slice(args);
    builtins::call(target, call_args.len(), call_args.as_ptr())
}

/// CPython's `property_name`: the name recorded by `__set_name__` or an
/// explicit `__name__` assignment, else the getter's own `__name__`.
///
/// `None` means the property has no name (the accessor-less message then
/// names only the owning type). A non-`AttributeError` raised by the getter
/// lookup propagates to the caller.
fn property_recorded_name(state: &value::DescriptorState) -> Option<i64> {
    if let Some(name) = state.attr("__name__") {
        return Some(name);
    }
    let getter = state.fget();
    if getter == NONE {
        return None;
    }
    let name = getattr(getter, b"__name__".as_ptr(), 8);
    if exc::pending() {
        if exc::pending_tag() == i64::from(ATTRIBUTE_ERROR) {
            exc::clear();
            return None;
        }
        return Some(NONE);
    }
    (name != NONE).then_some(name)
}

/// `AttributeError` for a property access without the requested accessor.
///
/// CPython's `property_descr_get`/`property_descr_set` name the attribute
/// (`prop_name`) and the owning type's *qualified* name:
/// `property 'foo' of 'Outer.cls' object has no getter`.
fn property_missing_accessor(owner: i64, state: &value::DescriptorState, verb: &str) -> i64 {
    let name = property_recorded_name(state);
    if exc::pending() {
        return NONE;
    }
    let qualname = value::class_qualname(owner).map(str::to_string);
    let message = match (name, qualname) {
        (Some(name), Some(qualname)) => format!(
            "property {} of {} object has no {verb}",
            value::repr(name),
            value::quote_str(&qualname)
        ),
        (None, Some(qualname)) => format!(
            "property of {} object has no {verb}",
            value::quote_str(&qualname)
        ),
        _ => format!("property has no {verb}"),
    };
    exc::raise_with_message(ATTRIBUTE_ERROR, &message)
}

/// `property.getter/setter/deleter`: CPython's `property_copy`.
///
/// The copy is of the receiver's own type (`class P(property)` keeps `P`), a
/// `None` replacement keeps the old accessor, and the docstring follows
/// `getter_doc`: a getter-derived docstring is re-derived from the new getter,
/// while an explicit one is preserved. The recorded name is copied too.
fn property_copy_value(obj: i64, get: i64, set: i64, del: i64) -> i64 {
    let Some(state) = value::as_descriptor(obj) else {
        return attribute_error(obj, "getter");
    };
    if value::as_instance(obj).is_some() {
        // A Python subclass: construct the copy through its class, exactly
        // like CPython's `PyObject_CallFunctionObjArgs(type, ...)`.
        let Some(class) = value::instance_class_value(obj) else {
            return attribute_error(obj, "getter");
        };
        let new_get = if get == NONE { state.fget() } else { get };
        let new_set = if set == NONE { state.fset() } else { set };
        let new_del = if del == NONE { state.fdel() } else { del };
        let doc = if state.has_getter_doc() && new_get != NONE {
            NONE
        } else {
            state.attr("__doc__").unwrap_or(NONE)
        };
        let arguments = [new_get, new_set, new_del, doc];
        let roots = crate::heap::root_values(&arguments);
        let copy = crate::core::builtins::call(class, 4, arguments.as_ptr());
        if !exc::pending() {
            if let Some(name) = state.attr("__name__") {
                if let Some(copy_state) = value::as_descriptor(copy) {
                    copy_state.set_attr(copy, "__name__".to_string(), name);
                }
            }
        }
        crate::heap::release_roots(roots);
        return copy;
    }
    value::property_copy_native(
        state,
        (get != NONE).then_some(get),
        (set != NONE).then_some(set),
        (del != NONE).then_some(del),
    )
}

/// Methods of a built-in descriptor value: `property.getter/setter/deleter`
/// plus the descriptor protocol and `__set_name__`, and the
/// `type.__annotations__` getset descriptor's `__get__`/`__set__`.
///
/// CPython's blank `property()` object exposes the same surfaces: `enum` calls
/// `redirect.__set_name__(cls, name)` on a redirect descriptor and copies
/// `__get__`/`__set__`/`__delete__` into `_get`/`_set`/`_del`.
fn descriptor_value_method(obj: i64, method: &str, args: &[i64]) -> i64 {
    let Some(state) = value::as_descriptor(obj) else {
        return attribute_error(obj, method);
    };
    if state.kind == value::DescriptorKind::TypeAnnotations {
        return annotations_descriptor_method(obj, method, args);
    }
    if state.kind != value::DescriptorKind::Property {
        return attribute_error(obj, method);
    }
    let fget = state.fget();
    match method {
        "getter" | "setter" | "deleter" => {
            if let Some(err) = check_arity("property", method, args.len(), 1, 1) {
                return err;
            }
            match method {
                "getter" => property_copy_value(obj, args[0], NONE, NONE),
                "setter" => property_copy_value(obj, NONE, args[0], NONE),
                _ => property_copy_value(obj, NONE, NONE, args[0]),
            }
        }
        // `property.__get__(instance[, owner])`: class access returns the
        // descriptor itself; instance access requires a getter.
        "__get__" => {
            if let Some(err) = check_arity("property", method, args.len(), 1, 2) {
                return err;
            }
            let instance = args[0];
            let owner = args.get(1).copied().unwrap_or(NONE);
            if instance == NONE {
                return obj;
            }
            if fget == NONE {
                let owner = if owner != NONE {
                    owner
                } else {
                    value::type_class(instance)
                };
                return property_missing_accessor(owner, state, "getter");
            }
            call_receiver_callable(fget, instance, owner, "property", &[])
        }
        // `property.__set__(instance, value)`: requires a setter.
        "__set__" => {
            if let Some(err) = check_arity("property", method, args.len(), 2, 2) {
                return err;
            }
            let setter = state.fset();
            if setter == NONE {
                let owner = value::type_class(args[0]);
                return property_missing_accessor(owner, state, "setter");
            }
            call_receiver_callable(setter, args[0], NONE, "property", &[args[1]])
        }
        // `property.__delete__(instance)`: requires a deleter.
        "__delete__" => {
            if let Some(err) = check_arity("property", method, args.len(), 1, 1) {
                return err;
            }
            let deleter = state.fdel();
            if deleter == NONE {
                let owner = value::type_class(args[0]);
                return property_missing_accessor(owner, state, "deleter");
            }
            call_receiver_callable(deleter, args[0], NONE, "property", &[])
        }
        // `property.__set_name__(owner, name)` records the attribute name
        // (used when the property has no getter-derived name) and gives the
        // containing ABC a chance to compute `__abstractmethods__`, which is
        // where CPython's `ABCMeta.__new__` evaluates each descriptor's
        // `__isabstractmethod__`. A wrong argument count is CPython's
        // `METH_VARARGS` arity error, naming two positional parameters.
        "__set_name__" => {
            if args.len() != 2 {
                return type_error(format!(
                    "__set_name__() takes 2 positional arguments but {} were given",
                    args.len()
                ));
            }
            if value::as_str(args[1]).is_none() {
                return type_error("attribute name must be string".to_string());
            }
            state.set_attr(obj, "__name__".to_string(), args[1]);
            crate::modules::abc::materialize_abstract_methods(args[0]);
            NONE
        }
        _ => attribute_error(obj, method),
    }
}

/// `type.__dict__["__annotations__"].__get__(owner[, instance])` and
/// `.__set__(owner, annotations)`.
///
/// `__get__` reports the owner's own annotation dictionary (created empty on
/// first access, like CPython 3.10+) and raises `AttributeError` for a
/// non-class owner rather than fabricating a mapping. The `type` builtin
/// itself resolves to its own `__annotations__` slot.
fn annotations_descriptor_method(obj: i64, method: &str, args: &[i64]) -> i64 {
    match method {
        "__get__" => {
            if let Some(err) = check_arity("getset_descriptor", method, args.len(), 1, 2) {
                return err;
            }
            // `__get__(owner)` and `__get__(instance, owner)`: the owner class
            // is the explicit second argument, or the first argument when that
            // is itself a class (the form `annotationlib` uses).
            let (instance, owner) = if args.len() == 1 {
                (args[0], NONE)
            } else {
                (args[0], args[1])
            };
            let target = if value::as_class(owner).is_some() {
                owner
            } else if value::as_class(instance).is_some() {
                instance
            } else if is_builtin_type_type(instance) {
                return value::type_annotations();
            } else {
                return exc::raise_with_message(ATTRIBUTE_ERROR, "__annotations__");
            };
            match value::class_annotations(target) {
                Some(annotations) => annotations,
                None => exc::raise_with_message(ATTRIBUTE_ERROR, "__annotations__"),
            }
        }
        "__set__" => {
            if let Some(err) = check_arity("getset_descriptor", method, args.len(), 2, 2) {
                return err;
            }
            let (owner, annotations) = (args[0], args[1]);
            if value::as_dict(annotations).is_none() {
                return type_error(format!(
                    "__annotations__ must be set to a dictionary, not a '{}'",
                    value::type_name(annotations)
                ));
            }
            if is_builtin_type_type(owner) {
                value::set_type_annotations(annotations);
                return NONE;
            }
            if value::class_set_attr(owner, "__annotations__".to_string(), annotations) {
                return NONE;
            }
            type_error(format!(
                "descriptor '__annotations__' for 'type' objects doesn't apply to a '{}' object",
                value::type_name(owner)
            ))
        }
        _ => attribute_error(obj, method),
    }
}

/// Calls `value.__get__(instance, owner)` when the object implements the
/// descriptor protocol. `None` means "not a descriptor".
fn descriptor_get(value: i64, instance: i64, owner: i64) -> Option<i64> {
    // Built-in `classmethod`/`staticmethod`/`property`/getset descriptor
    // values have their own binding rules.
    if let Some(state) = value::as_descriptor(value) {
        return Some(bind_builtin_descriptor(value, state, instance, owner));
    }
    let (class, kind, function) = descriptor_method(value, "__get__")?;
    let args = [instance, owner];
    Some(call_descriptor(
        class, kind, function, "__get__", value, &args,
    ))
}

/// Calls `value.__set__(instance, new_value)` for a data descriptor.
fn descriptor_set(value: i64, instance: i64, _owner: i64, new_value: i64) -> Option<i64> {
    let (class, kind, function) = descriptor_method(value, "__set__")?;
    let args = [instance, new_value];
    Some(call_descriptor(
        class, kind, function, "__set__", value, &args,
    ))
}

/// Calls `value.__delete__(instance)` for a data descriptor.
fn descriptor_delete(value: i64, instance: i64, _owner: i64) -> Option<i64> {
    let (class, kind, function) = descriptor_method(value, "__delete__")?;
    let args = [instance];
    Some(call_descriptor(
        class,
        kind,
        function,
        "__delete__",
        value,
        &args,
    ))
}

/// Shared descriptor call: user methods bind through the keyword binder,
/// native/property functions through a positional call.
fn call_descriptor(
    class: i64,
    kind: MethodKind,
    function: i64,
    name: &str,
    receiver: i64,
    args: &[i64],
) -> i64 {
    if !value::function_signature(function).is_empty() && value::function_full_entry(function) != 0
    {
        return call_user_method_kw(
            receiver,
            class,
            kind,
            function,
            name,
            args,
            &KeywordArgs { items: Vec::new() },
        );
    }
    let bound = match kind {
        MethodKind::Normal | MethodKind::Property => Some(receiver),
        MethodKind::Classmethod => Some(class),
        MethodKind::Staticmethod => None,
    };
    let mut call_args = Vec::with_capacity(args.len() + 1);
    call_args.extend(bound);
    call_args.extend_from_slice(args);
    builtins::call(function, call_args.len(), call_args.as_ptr())
}

/// The metaclass class-attribute lookup falls back to.
///
/// A class without an explicit metaclass is still an instance of the native
/// `type` class, whose C-level operations (`mro`, `__subclasscheck__`, …) are
/// part of every class's surface.
fn lookup_metaclass(class: i64) -> i64 {
    let metaclass = value::class_metaclass(class);
    if metaclass == NONE {
        value::native_type_class()
    } else {
        metaclass
    }
}

/// Resolves `class.attr` through the class's metaclass.
///
/// Used only after the class namespace misses (CPython's normal lookup order).
/// The default metaclass is the native `type` class, so `C.mro()` works
/// without an explicit metaclass. A metaclass property runs with the class as
/// its receiver, so `Number.__abstractmethods__` works; every other entry
/// becomes a bound-method value that [`class_member_method`] rebinds through
/// [`call_bound_entry`].
fn metaclass_attribute(class: i64, attr: &str) -> Option<i64> {
    let metaclass = lookup_metaclass(class);
    match value::class_lookup(metaclass, attr)? {
        value::ClassEntry::Attr(item) => {
            if let Some(result) = descriptor_get(item, NONE, class) {
                return Some(result);
            }
            Some(item)
        }
        value::ClassEntry::Method(MethodKind::Property, function) => {
            let args = [class];
            Some(builtins::call(function, 1, args.as_ptr()))
        }
        value::ClassEntry::Method(MethodKind::Normal, function) => Some(
            value::bound_method_snapshot(class, attr.to_string(), function),
        ),
        value::ClassEntry::Method(_, _) => Some(value::bound_method_new(class, attr.to_string())),
    }
}

/// Reads the *data* descriptor the metaclass defines for `class`, if any.
///
/// CPython's `type.__getattribute__` consults the metatype before the class
/// namespace and lets a data descriptor there win, so a metaclass property
/// shadows a class-body value of the same name (`class M(type): @property …`).
/// Non-data metatype entries only apply after the class namespace misses.
fn metaclass_data_descriptor(class: i64, attr: &str) -> Option<i64> {
    let metaclass = lookup_metaclass(class);
    match value::class_lookup(metaclass, attr)? {
        value::ClassEntry::Method(MethodKind::Property, function) => {
            let args = [class];
            Some(builtins::call(function, 1, args.as_ptr()))
        }
        value::ClassEntry::Attr(item) => {
            if !is_data_descriptor(&value::ClassEntry::Attr(item)) {
                return None;
            }
            descriptor_get(item, class, metaclass)
        }
        value::ClassEntry::Method(_, _) => None,
    }
}

thread_local! {
    /// Class whose construction an explicit `type.__call__(...)` is running.
    ///
    /// CPython's `type.__call__` *is* `type_call`: it builds `C` through
    /// `C.__new__`/`C.__init__` and never re-enters an overridden metaclass
    /// `__call__`. `dateutil`'s `_TzFactory.instance` relies on that when it
    /// calls `type.__call__(cls, ...)` from inside the override itself, so the
    /// dispatch in [`metaclass_call`] steps aside for that one class.
    static TYPE_CALL_CLASS: Cell<i64> = const { Cell::new(NONE) };
}

/// Restores the previous `type.__call__` target when dropped.
struct TypeCallBypass {
    previous: i64,
}

impl TypeCallBypass {
    fn enter(class: i64) -> Self {
        let previous = TYPE_CALL_CLASS.with(|slot| slot.replace(class));
        TypeCallBypass { previous }
    }
}

impl Drop for TypeCallBypass {
    fn drop(&mut self) {
        let previous = self.previous;
        TYPE_CALL_CLASS.with(|slot| slot.set(previous));
    }
}

/// Calls the metaclass `__call__` that overrides the native constructor.
///
/// CPython's call protocol dispatches `Class(args...)` through
/// `type(Class).__call__`, so a metaclass that defines its own `__call__`
/// intercepts every construction call. `enum`'s `EnumType.__call__` is the
/// motivating case: it serves both the functional API
/// (`Enum('Name', 'A B', module=...)`) and member lookups (`Color(1)`). The
/// native `type.__call__` entry is the default allocator rather than a hook,
/// so it leaves the ordinary constructor fast path in place.
///
/// Returns `None` when no metaclass `__call__` overrides the default. A class
/// that still has effective abstract methods is rejected here, on the default
/// construction path (an overriding metaclass `__call__` runs first, as in
/// CPython); the rejection is reported as `Some(NONE)` with a pending
/// `TypeError`.
pub(crate) fn metaclass_call(class: i64, args: &[i64], keywords: &[(String, i64)]) -> Option<i64> {
    // An explicit `type.__call__(class, ...)` constructs the class directly.
    // That is still CPython's allocation path (`object.__new__` performs the
    // abstract-class check), so the bypass does not skip the rejection.
    if TYPE_CALL_CLASS.with(|slot| slot.get()) == class {
        return modules::abc::check_instantiable(class);
    }
    let metaclass = value::class_metaclass(class);
    if metaclass == NONE {
        return None;
    }
    let Some(owner) = value::class_lookup_owner(metaclass, "__call__") else {
        return modules::abc::check_instantiable(class);
    };
    if value::is_type_class(owner) {
        return modules::abc::check_instantiable(class);
    }
    let entry = value::class_lookup(metaclass, "__call__")?;
    Some(match entry {
        // A descriptor stored in the metaclass namespace resolves through
        // `__get__` with the class as the instance; a plain function binds the
        // class as its first argument, like any other method.
        value::ClassEntry::Attr(item) => {
            if let Some(resolved) = descriptor_get(item, class, metaclass) {
                call_with_keywords(resolved, args, keywords)
            } else if value::as_function(item).is_some() {
                let method_entry = value::ClassEntry::Method(MethodKind::Normal, item);
                call_bound_entry(class, metaclass, method_entry, "__call__", args, keywords)
            } else {
                call_with_keywords(item, args, keywords)
            }
        }
        // A property runs `__get__(class, metaclass)`; the value it returns is
        // the callable handling the construction.
        value::ClassEntry::Method(MethodKind::Property, function) => {
            let receiver = [class];
            let resolved = builtins::call(function, 1, receiver.as_ptr());
            if exc::pending() {
                return Some(NONE);
            }
            call_with_keywords(resolved, args, keywords)
        }
        entry => call_bound_entry(class, metaclass, entry, "__call__", args, keywords),
    })
}

/// Calls a resolved callable, forwarding keywords when the call site had any.
fn call_with_keywords(target: i64, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if keywords.is_empty() {
        return builtins::call(target, args.len(), args.as_ptr());
    }
    // The positional and keyword vectors live in native memory the collector
    // cannot scan; root them while the keyword names are allocated.
    let mut roots_source: Vec<i64> = args.to_vec();
    roots_source.extend(keywords.iter().map(|(_, item)| *item));
    let roots = crate::heap::root_values(&roots_source);
    let mut pairs: Vec<i64> = Vec::with_capacity(keywords.len() * 2);
    for (name, item) in keywords {
        pairs.push(value::str_alloc(name.clone()));
        pairs.push(*item);
    }
    let result = builtins::call_kw(
        target,
        args.len(),
        args.as_ptr(),
        keywords.len(),
        pairs.as_ptr(),
    );
    crate::heap::release_roots(roots);
    result
}

/// Calls `Class.method(...)` and `Class.attr`-style methods on a class value.
///
/// Ordinary methods are unbound (the caller supplies `self`), classmethods
/// bind the class and staticmethods bind nothing. Properties are data
/// attributes of instances, not callables on the class, so they report an
/// `AttributeError` here. A name missing from the class namespace is resolved
/// on the metaclass, where the class itself is the receiver.
fn class_member_method(class: i64, method: &str, argc: usize, argv: *const i64) -> i64 {
    // `type(it).__anext__(it)` / `type(gen).__next__(gen)`: the fiber type
    // classes expose unbound protocol methods, and a call through the class
    // forwards to the receiver's own dispatcher.
    if value::class_display_name(class)
        .is_some_and(|name| matches!(name, "generator" | "coroutine" | "async_generator"))
    {
        // The class stores the protocol methods unbound, so the explicit
        // receiver is the first argument; calling the function value directly
        // runs the same entry point an attribute read would return.
        if let Some(value::ClassEntry::Method(_, function)) = value::class_lookup(class, method) {
            return builtins::call(function, argc, argv);
        }
        return attribute_error(class, method);
    }
    // `io.IOBase.register(Sub)` is a virtual-ABC registration. The cached
    // `IOBase` has no `ABCMeta`, so accept the subclass directly; `_pyio` uses
    // this only to declare its pure-Python class as the virtual base.
    if method == "register"
        && value::class_display_name(class).is_some_and(|name| name.ends_with("IOBase"))
    {
        if argc != 1 || argv.is_null() {
            return type_error("register() takes exactly one argument".to_string());
        }
        // SAFETY: exactly one argument was checked above.
        let subclass = unsafe { *argv };
        if value::as_class(subclass).is_none() {
            return type_error("register() argument must be a class".to_string());
        }
        return subclass;
    }
    // `type(obj).__repr__(value)` resolves the type-level `repr` slot the
    // cached native classes expose, not the metaclass's own `__repr__`.
    if method == "__repr__" && cached_repr_type_name(class).is_some() {
        return builtins::call_builtin(hydro_ir::Builtin::Repr, argc, argv);
    }
    // The default allocator is `object.__new__`, whether it is reached through
    // the class's own MRO (once `object`'s protocol slots are visible to
    // `class_lookup`) or inherited implicitly by a class without bases.
    let default_new =
        value::class_lookup_owner(class, "__new__").is_none_or(value::is_object_class);
    if method == "__new__" && default_new && !metaclass_defines_new(class) {
        // `Cls.__new__(Cls)` allocates without running `__init__` when the
        // class (and its metaclass) define no custom `__new__`. The first
        // argument is the class to allocate, so `Base.__new__(Sub)` creates a
        // `Sub` instance (CPython's `object.__new__` contract).
        let target = if argc > 0 && !argv.is_null() {
            // SAFETY: the caller guarantees `argc` initialized values at
            // `argv` (checked before dispatch).
            let candidate = unsafe { *argv };
            if value::as_class(candidate).is_none() {
                return type_error("__new__(): first argument must be a type".to_string());
            }
            candidate
        } else {
            class
        };
        // `object.__new__` accepts extra arguments only for a class whose
        // `__init__` consumes them; a bare class reports CPython's
        // "takes no arguments" (and a custom allocator on the target rejects
        // them itself).
        if argc > 1 {
            if value::class_has_custom_new(target) {
                return type_error(
                    "object.__new__() takes exactly one argument (the type to instantiate)"
                        .to_string(),
                );
            }
            if !value::class_has_custom_init(target) {
                return type_error(format!(
                    "{}() takes no arguments",
                    value::class_display_name(target).unwrap_or("object")
                ));
            }
        }
        return value::instance_new(target);
    }
    if argc > 0 && (argv.is_null() || argc > isize::MAX as usize / std::mem::size_of::<i64>()) {
        return type_error(format!(
            "{}.{}() received {} argument(s) without an argument buffer",
            value::type_name_of(class),
            method,
            argc
        ));
    }
    let (entry, via_metaclass) = match value::class_lookup(class, method) {
        Some(entry) => (entry, false),
        None => {
            let metaclass = lookup_metaclass(class);
            match value::class_lookup(metaclass, method) {
                Some(entry) => (entry, true),
                None => return attribute_error(class, method),
            }
        }
    };
    if via_metaclass {
        // A property is a data attribute of the class, not something callable
        // through `Cls.prop()`.
        if matches!(&entry, value::ClassEntry::Method(MethodKind::Property, _)) {
            return attribute_error(class, method);
        }
        let metaclass = lookup_metaclass(class);
        let args = if argc == 0 {
            Vec::new()
        } else {
            // SAFETY: argument buffer validated above.
            unsafe { std::slice::from_raw_parts(argv, argc) }.to_vec()
        };
        return call_bound_entry(class, metaclass, entry, method, &args, &[]);
    }
    let (kind, function) = match entry {
        // A `classmethod(...)`/`staticmethod(...)` (or other descriptor)
        // stored in the class namespace as an attribute resolves through
        // `__get__`, exactly like a read does: `C.method(...)` calls the
        // wrapped function and a classmethod call binds the class. A plain
        // attribute value (including an ordinary function) has no `__get__`
        // and is called as-is.
        value::ClassEntry::Attr(item) => {
            return match descriptor_get(item, NONE, class) {
                Some(resolved) => builtins::call(resolved, argc, argv),
                None => builtins::call(item, argc, argv),
            };
        }
        value::ClassEntry::Method(MethodKind::Property, _) => {
            return attribute_error(class, method)
        }
        value::ClassEntry::Method(kind, function) => (kind, function),
    };
    // Native `dict` methods are unbound functions in `dict.__dict__`, so the
    // caller supplies the mapping operand (`D.__getitem__(d, key)`).
    // `fromkeys` keeps its classmethod binding and builds an instance of the
    // class it was reached through, exactly like CPython.
    if value::is_native_dict_method(function) {
        if method == "fromkeys" {
            let mut call_args: Vec<i64> = Vec::with_capacity(argc + 1);
            call_args.push(class);
            if argc > 0 {
                // SAFETY: argument buffer validated above.
                call_args.extend_from_slice(unsafe { std::slice::from_raw_parts(argv, argc) });
            }
            let roots = crate::heap::root_values(&call_args);
            let result = builtins::call(function, call_args.len(), call_args.as_ptr());
            crate::heap::release_roots(roots);
            return result;
        }
        return builtins::call(function, argc, argv);
    }
    if matches!(kind, MethodKind::Classmethod | MethodKind::Staticmethod)
        && !value::function_signature(function).is_empty()
        && value::function_full_entry(function) != 0
    {
        let args = if argc == 0 {
            Vec::new()
        } else {
            // SAFETY: checked above; caller contract.
            unsafe { std::slice::from_raw_parts(argv, argc) }.to_vec()
        };
        // `super()` in the classmethod body continues after the class that
        // defines it, even when the method is reached through a subclass.
        let defining = value::class_lookup_owner(class, method)
            .filter(|&candidate| value::class_own_function(candidate, method) == Some(function));
        let _defining_guard = defining.map(DefiningClassGuard::enter);
        return call_user_method(class, class, kind, function, method, &args, &[]);
    }
    let defining = value::class_lookup_owner(class, method)
        .filter(|&candidate| value::class_own_function(candidate, method) == Some(function));
    let _defining_guard = defining.map(DefiningClassGuard::enter);
    let receiver = (kind == MethodKind::Classmethod).then_some(class);
    let mut call_args = Vec::with_capacity(argc + 1);
    call_args.extend(receiver);
    if argc > 0 {
        // SAFETY: ABI contract: `argv` points at `argc` readable values; length checked above.
        let args = unsafe { std::slice::from_raw_parts(argv, argc) };
        call_args.extend_from_slice(args);
    }
    builtins::call(function, call_args.len(), call_args.as_ptr())
}

/// Whether the class's metaclass defines its own `__new__`.
///
/// The native `type.__new__` entry is the default allocator, not a custom
/// hook: it does not change how `Cls.__new__` behaves, so the fast
/// instance-allocation path stays available.
fn metaclass_defines_new(class: i64) -> bool {
    let metaclass = value::class_metaclass(class);
    if metaclass == NONE {
        return false;
    }
    value::class_lookup_owner(metaclass, "__new__")
        .is_some_and(|owner| !value::is_type_class(owner))
}

/// Keyword parameter names for native class methods that bind keywords.
///
/// `timeit.Timer` methods, the `ssl.SSLContext` methods and the
/// `select`/`selectors` objects declare names; generated user methods have no
/// parameter metadata, so every other instance method rejects keywords.
/// `self` is implicit and excluded from the returned names.
fn native_instance_params(obj: i64, method: &str) -> Option<(&'static [&'static str], usize)> {
    let state = value::as_instance(obj)?;
    let function = value::class_method(state.class, method)?;
    let value::FunctionBody::Native { module, name } = &value::as_function(function)?.body else {
        return None;
    };
    if *module == "timeit" {
        return crate::modules::timeit::method_keyword_params(name).map(|params| (params, 0));
    }
    match (*module, *name) {
        ("ssl", "_ssl_context_wrap_socket") => Some((&["sock", "server_hostname"], 1)),
        ("ssl", "_ssl_context_load_verify_locations") => Some((&["cafile", "capath", "cadata"], 0)),
        ("ssl", "_ssl_context_load_cert_chain") => Some((&["certfile", "keyfile", "password"], 1)),
        ("selectors", "_selector_register") => Some((&["fileobj", "events", "data"], 2)),
        ("selectors", "_selector_unregister") => Some((&["fileobj"], 1)),
        ("selectors", "_selector_modify") => Some((&["fileobj", "events", "data"], 2)),
        ("selectors", "_selector_select") => Some((&["timeout"], 0)),
        ("selectors", "_selector_get_key") => Some((&["fileobj"], 1)),
        ("select", "_poll_register") => Some((&["fd", "eventmask"], 1)),
        ("select", "_poll_unregister") => Some((&["fd"], 1)),
        ("select", "_poll_modify") => Some((&["fd", "eventmask"], 2)),
        ("select", "_poll_poll") => Some((&["timeout"], 0)),
        _ => None,
    }
}

/// Runtime keyword binding for a generated user method, also used by class
/// instantiation to bind constructor arguments through the same path.
///
/// The source signature is stored on the function value (all slots including
/// the receiver). Positional arguments fill positional slots, a `*args` slot
/// captures the remainder, keyword arguments fill positional/keyword-only
/// slots by name, and unknown names go to `**kwargs`. Missing slots use the
/// literal default or raise `TypeError`. The resulting full slot vector is
/// forwarded through the generated uniform full-argv trampoline.
pub(crate) fn call_user_method(
    instance: i64,
    class: i64,
    kind: MethodKind,
    function: i64,
    method: &str,
    args: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
    let keywords = KeywordArgs {
        items: keywords.to_vec(),
    };
    call_user_method_kw(instance, class, kind, function, method, args, &keywords)
}

fn call_user_method_kw(
    instance: i64,
    class: i64,
    kind: MethodKind,
    function: i64,
    method: &str,
    args: &[i64],
    keywords: &KeywordArgs,
) -> i64 {
    let signature = value::function_signature(function);
    let assigned_kwdefaults = value::function_kwdefaults_slot(function);
    let entry = value::function_full_entry(function);
    let receiver_name = value::class_display_name(class)
        .unwrap_or("object")
        .to_string();
    // A signature starts with its hidden prefix followed by the explicit
    // parameters: a generated closure stores its captured values there, and a
    // runtime-compiled function stores its tagged body id, globals and
    // captured environments. Every hidden name is NUL-prefixed, so no caller
    // can bind one. The full-entry ABI receives the prefix before the
    // explicit parameters, so the receiver belongs after it instead of at
    // slot 0 (writing it into the body-id slot would corrupt the identity a
    // runtime-compiled method dispatches on).
    let hidden = signature
        .iter()
        .take_while(|param| param.name.starts_with('\u{0}'))
        .count();
    let capture_values: Vec<i64> = match value::as_function(function).map(|function| &function.body)
    {
        Some(value::FunctionBody::Wrapper { captures, .. }) if hidden >= captures.len() => {
            captures.clone()
        }
        _ => Vec::new(),
    };
    let mut slots: Vec<Option<i64>> = vec![None; signature.len()];
    for (index, capture) in capture_values.into_iter().enumerate() {
        slots[index] = Some(capture);
    }
    let receiver = match kind {
        MethodKind::Normal | MethodKind::Property => Some(instance),
        MethodKind::Classmethod => Some(class),
        MethodKind::Staticmethod => None,
    };
    // A decorator wrapper commonly has the shape `def wrapper(*args)`.  The
    // first explicit slot is then the `*args` slot itself; putting the
    // receiver into it would be overwritten when the collected varargs list is
    // installed below, so seed that list instead.
    let mut receiver_vararg = None;
    if let Some(receiver) = receiver {
        if hidden < slots.len() {
            if signature[hidden].kind == ParamKind::VarArg {
                receiver_vararg = Some(receiver);
            } else {
                // Normal methods bind the instance; classmethods bind the class.
                slots[hidden] = Some(receiver);
            }
        }
    }
    // The receiver is already seeded into the `*args` slot (or into the first
    // explicit parameter) above, so it is not part of the argument stream the
    // caller supplied. A vararg wrapper therefore starts binding at the
    // explicit parameters after the hidden prefix, not one slot later.
    let receiver_count = if receiver_vararg.is_some() {
        hidden
    } else {
        hidden + usize::from(kind != MethodKind::Staticmethod)
    };

    // Positional binding starts after the receiver slot.  When the receiver
    // seeded a `*args` slot, that slot lies just before `receiver_count`, so
    // the scan must start at it: otherwise the call's positional arguments are
    // never consumed and every variadic wrapper call is rejected as too long.
    let positional_start = if receiver_vararg.is_some() {
        hidden
    } else {
        receiver_count
    };

    let mut next_positional = 0usize;
    let mut vararg_items: Vec<i64> = receiver_vararg.into_iter().collect();
    for (index, param) in signature.iter().enumerate().skip(positional_start) {
        match param.kind {
            // Positional-only parameters bind exactly like positional ones;
            // only keyword matching treats them differently.
            ParamKind::Positional | ParamKind::PosOnly => {
                if next_positional < args.len() {
                    slots[index] = Some(args[next_positional]);
                    next_positional += 1;
                }
            }
            ParamKind::VarArg => {
                vararg_items.extend_from_slice(&args[next_positional..]);
                next_positional = args.len();
            }
            ParamKind::KwOnly | ParamKind::KwArg => {}
        }
    }
    if next_positional < args.len() {
        // A generated Python method reports CPython's `takes from N to M
        // positional arguments but K were given` wording, counting the
        // receiver and excluding the keyword-only parameters. A native
        // full-entry method keeps the C-level `at most N positional
        // argument(s)` wording its callers expect.
        let native = value::as_function(function)
            .is_some_and(|func| matches!(func.body, value::FunctionBody::Native { .. }));
        if native {
            return type_error(format!(
                "{receiver_name}.{method}() takes at most {} positional argument(s) ({} given)",
                signature.len().saturating_sub(receiver_count),
                args.len()
            ));
        }
        let positional = signature
            .iter()
            .skip(hidden)
            .filter(|param| matches!(param.kind, ParamKind::Positional | ParamKind::PosOnly))
            .count();
        let defaults = signature
            .iter()
            .skip(hidden)
            .filter(|param| {
                matches!(param.kind, ParamKind::Positional | ParamKind::PosOnly)
                    && param.default.is_some()
            })
            .count();
        let receiver_given = usize::from(kind != MethodKind::Staticmethod);
        let kwonly_given = keywords
            .items
            .iter()
            .filter(|(name, _)| {
                signature
                    .iter()
                    .skip(hidden)
                    .any(|param| param.kind == ParamKind::KwOnly && param.name == *name)
            })
            .count();
        return type_error(crate::builtins::too_many_positional_message(
            &format!("{receiver_name}.{method}"),
            positional,
            defaults,
            args.len() + receiver_given,
            kwonly_given,
        ));
    }

    let mut extra_keywords: Vec<(String, i64)> = Vec::new();
    let mut positional_only_keywords: Vec<String> = Vec::new();
    let mut unexpected: Option<String> = None;
    // With `**kwargs`, a keyword naming a positional-only parameter is not a
    // conflict: CPython collects it into the kwargs dict instead, exactly like
    // the plain-function binder in `builtins::call_kw`.
    let has_kwargs = signature
        .iter()
        .skip(receiver_count)
        .any(|param| param.kind == ParamKind::KwArg);
    for (name, argument) in &keywords.items {
        let mut matched = false;
        for (index, param) in signature.iter().enumerate().skip(receiver_count) {
            if param.name != *name {
                continue;
            }
            // A positional-only parameter never accepts a keyword: CPython
            // collects the names and reports them together after binding, or
            // forwards the value to `**kwargs` when that slot exists.
            if param.kind == ParamKind::PosOnly {
                if has_kwargs {
                    break;
                }
                positional_only_keywords.push(name.clone());
                matched = true;
                break;
            }
            if param.kind != ParamKind::Positional && param.kind != ParamKind::KwOnly {
                continue;
            }
            if slots[index].is_some() {
                return type_error(format!(
                    "{receiver_name}.{method}() got multiple values for argument '{name}'"
                ));
            }
            slots[index] = Some(*argument);
            matched = true;
            break;
        }
        if !matched {
            if has_kwargs {
                extra_keywords.push((name.clone(), *argument));
            } else if unexpected.is_none() {
                unexpected = Some(name.clone());
            }
        }
    }
    // A positional-only name passed by keyword wins over an unrelated
    // unexpected keyword, whatever the call-site order (CPython reports the
    // collected names in signature order).
    if !positional_only_keywords.is_empty() {
        let conflicts: Vec<&str> = signature
            .iter()
            .skip(receiver_count)
            .filter(|param| param.kind == ParamKind::PosOnly)
            .filter(|param| positional_only_keywords.contains(&param.name))
            .map(|param| param.name.as_str())
            .collect();
        return type_error(format!(
            "{receiver_name}.{method}() got some positional-only arguments passed as keyword arguments: '{}'",
            conflicts.join(", ")
        ));
    }
    if let Some(name) = unexpected {
        return type_error(format!(
            "{receiver_name}.{method}() got an unexpected keyword argument '{name}'"
        ));
    }

    let vararg_index = signature
        .iter()
        .position(|param| param.kind == ParamKind::VarArg);
    if let Some(index) = vararg_index {
        // Generated Python methods bind `*args` as a tuple (CPython
        // semantics); native full-entry methods keep the historical list
        // representation their C-style entries read.
        let native = value::as_function(function)
            .is_some_and(|func| matches!(&func.body, value::FunctionBody::Native { .. }));
        slots[index] = Some(if native {
            value::list_new(vararg_items)
        } else {
            value::tuple_new(vararg_items)
        });
    }
    let kwargs_index = signature
        .iter()
        .position(|param| param.kind == ParamKind::KwArg);
    if let Some(index) = kwargs_index {
        // The keyword names are freshly allocated, and `extra_keywords` is
        // native memory the collector cannot scan: root each name (and its
        // value) before the next allocation, then release the whole batch.
        let mark = crate::heap::root_values(&[]);
        let mut pairs: Vec<(i64, i64)> = Vec::with_capacity(extra_keywords.len());
        for (name, item) in &extra_keywords {
            let name_value = value::str_alloc(name.clone());
            crate::heap::root_values(std::slice::from_ref(&name_value));
            crate::heap::root_values(std::slice::from_ref(item));
            pairs.push((name_value, *item));
        }
        slots[index] = Some(value::dict_new(pairs));
        crate::heap::release_roots(mark);
    }

    // Fill every unbound slot from its default. This includes the hidden
    // prefix: a runtime-compiled function carries its tagged body id, globals
    // and captured environments as keyword-only defaults, and its full entry
    // reads them before the explicit parameters. Missing explicit arguments
    // still report CPython's positional-arity error.
    for (index, param) in signature.iter().enumerate() {
        if slots[index].is_some() {
            continue;
        }
        match value::default_for_param(assigned_kwdefaults, param) {
            Some(default) => slots[index] = Some(default),
            None => {
                return type_error(format!(
                    "{receiver_name}.{method}() missing required argument '{}'",
                    param.name
                ))
            }
        }
    }

    let full: Vec<i64> = slots.into_iter().map(|slot| slot.unwrap_or(NONE)).collect();
    if let Some(func) = value::as_function(function) {
        if let value::FunctionBody::Host { token, captures } = &func.body {
            return crate::host::call_slots(*token, captures, &full, func.flags, &func.name);
        }
    }
    if let Some(func) = value::as_function(function) {
        if func.flags & (value::FUNCTION_FLAG_GENERATOR | value::FUNCTION_FLAG_ASYNC) != 0 {
            if signature.iter().all(|param| param.kind.is_positional()) {
                return builtins::call(function, full.len(), full.as_ptr());
            }
            // A keyword-bearing signature (captures or the runtime-compiled
            // hidden prefix) cannot be re-bound by the generated prologue, so
            // create the suspended fiber from the fully bound vector, exactly
            // like the shared binder's keyword path.
            if entry != 0 {
                let roots = crate::heap::root_values(&full);
                let name = func.name.clone();
                let created = if func.flags & value::FUNCTION_FLAG_ASYNC != 0 {
                    if func.flags & value::FUNCTION_FLAG_GENERATOR != 0 {
                        value::fiber_async_generator_new(entry, name, full)
                    } else {
                        value::fiber_coroutine_new(entry, name, full)
                    }
                } else {
                    value::fiber_generator_new(entry, name, full)
                };
                crate::heap::release_roots(roots);
                return match created {
                    Some(fiber) => {
                        // `@types.coroutine` marks a generator function as an
                        // awaitable; the marker lives on the function, so copy
                        // it onto the freshly created fiber before it can be
                        // awaited.
                        if func.flags & value::FUNCTION_FLAG_GENERATOR != 0
                            && func.flags & value::FUNCTION_FLAG_ASYNC == 0
                            && crate::fiber::function_is_coroutine_marked(function)
                        {
                            crate::fiber::mark_iterable_coroutine(fiber);
                        }
                        crate::core::builtins::attach_generator_code(function, fiber);
                        fiber
                    }
                    None => exc::raise_with_message(
                        RUNTIME_ERROR,
                        "cannot allocate a generator/coroutine stack",
                    ),
                };
            }
            return type_error(format!(
                "{receiver_name}.{method}() cannot bind keywords for a generator"
            ));
        }
    }
    crate::core::builtins::call_full_entry(entry, &full)
}

/// Keyword arguments decoded from the `[name, value, ...]` buffer passed by
/// generated code. Names are tagged strings.
pub(crate) struct KeywordArgs {
    pub(crate) items: Vec<(String, i64)>,
}

impl KeywordArgs {
    fn from_abi(kwargc: usize, kw_argv: *const i64) -> Result<KeywordArgs, i64> {
        if kwargc == 0 {
            return Ok(KeywordArgs { items: Vec::new() });
        }
        if kw_argv.is_null() || kwargc > isize::MAX as usize / (2 * std::mem::size_of::<i64>()) {
            return Err(type_error(
                "keyword arguments were passed without an argument buffer".to_string(),
            ));
        }
        // SAFETY: ABI contract: `kw_argv` points at `2 * kwargc` readable values; length checked.
        let pairs = unsafe { std::slice::from_raw_parts(kw_argv, kwargc * 2) };
        let mut items = Vec::with_capacity(kwargc);
        for pair in pairs.as_chunks::<2>().0 {
            let Some(name) = value::as_str(pair[0]) else {
                return Err(type_error(format!(
                    "keyword argument name must be str, not {}",
                    value::type_name(pair[0])
                )));
            };
            items.push((name.to_string(), pair[1]));
        }
        Ok(KeywordArgs { items })
    }

    fn first_name(&self) -> Option<&str> {
        self.items.first().map(|(name, _)| name.as_str())
    }

    /// Reports the first keyword as unsupported for a method that has no
    /// keyword binding.
    fn reject(&self, receiver: &str, method: &str) -> i64 {
        match self.first_name() {
            Some(name) => type_error(format!(
                "{receiver}.{method}() got an unexpected keyword argument '{name}'"
            )),
            None => type_error(format!(
                "{receiver}.{method}() does not support keyword arguments"
            )),
        }
    }

    /// Binds the keywords to the named positional parameters of a method and
    /// rewrites `positional` into the full argument vector. Duplicate and
    /// unknown names are rejected, as are missing required parameters.
    fn bind(
        &self,
        receiver: &str,
        method: &str,
        params: &[&str],
        min_args: usize,
        positional: &mut Vec<i64>,
    ) -> Result<(), i64> {
        if positional.len() > params.len() {
            return Err(type_error(format!(
                "{receiver}.{method}() takes at most {} positional argument(s) ({} given)",
                params.len(),
                positional.len()
            )));
        }
        let mut supplied: Vec<Option<i64>> = positional.iter().copied().map(Some).collect();
        supplied.resize(params.len(), None);
        for (name, argument) in &self.items {
            let Some(index) = params.iter().position(|param| *param == name.as_str()) else {
                return Err(type_error(format!(
                    "{receiver}.{method}() got an unexpected keyword argument '{name}'"
                )));
            };
            if supplied[index].is_some() {
                return Err(type_error(format!(
                    "{receiver}.{method}() got multiple values for argument '{name}'"
                )));
            }
            supplied[index] = Some(*argument);
        }
        for (index, slot) in supplied.iter().enumerate() {
            if slot.is_none() && index < min_args {
                return Err(type_error(format!(
                    "{receiver}.{method}() missing required argument: '{}'",
                    params[index]
                )));
            }
        }
        // Omitted trailing slots stay unset, matching the direct-call ABI
        // where trailing parameters are simply absent. Explicitly passed
        // `None` values (Some(NONE)) are preserved.
        while supplied.len() > min_args && supplied.last().is_some_and(|slot| slot.is_none()) {
            supplied.pop();
        }
        positional.clear();
        for slot in supplied {
            positional.push(slot.unwrap_or(NONE));
        }
        Ok(())
    }
}

/// Whether an instance of a user class defines `method` itself, above the
/// native builtin base it subclasses (`class S(list): def a(...)`).
///
/// A builtin-container or scalar-subclass instance also answers the native
/// payload views (`value::as_list`, `value::as_str`), so the native keyword
/// branches would claim the call and reject the user method's keywords. Only
/// an owner below the cached native type counts as an override: a subclass
/// without one (`class L(list): pass`) still inherits the native surface.
fn user_class_overrides(obj: i64, method: &str) -> bool {
    let Some(class) = value::as_instance(obj).map(|state| state.class) else {
        return false;
    };
    value::class_lookup_owner(class, method)
        .is_some_and(|owner| !value::is_cached_type_class(owner))
}

/// Dispatches `obj.<name>(args..., name=value...)`.
///
/// Calls without keywords delegate to [`call`] unchanged. Calls with keywords
/// bind them to the named positional parameters of the supported native
/// methods; unsupported receivers and method names report a `TypeError`
/// instead of silently ignoring the keywords.
pub(crate) fn call_kw(
    obj: i64,
    name: *const u8,
    name_len: usize,
    argc: usize,
    argv: *const i64,
    kwargc: usize,
    kw_argv: *const i64,
) -> i64 {
    if kwargc == 0 {
        return call(obj, name, name_len, argc, argv);
    }
    let Some(method) = decode_name(name, name_len) else {
        return attribute_error(obj, "");
    };
    let Some(mut args) = copy_args(argc, argv) else {
        return type_error(format!(
            "{}.{}() received {} argument(s) without an argument buffer",
            value::type_name(obj),
            method,
            argc
        ));
    };
    let keywords = match KeywordArgs::from_abi(kwargc, kw_argv) {
        Ok(keywords) => keywords,
        Err(err) => return err,
    };
    if value::as_code(obj).is_some() {
        return code_method_kw(obj, &method, &args, &keywords.items);
    }
    // Unbound native `dict` mapping methods (see `value::dict_native_class`).
    if value::is_dict_method_receiver(obj) {
        let roots = crate::heap::root_values(&args);
        let result = dict_native_method(&method, &args, &keywords.items);
        crate::heap::release_roots(roots);
        return result;
    }
    if value::as_ext_object(obj).is_some() {
        return modules::extension::ext_object_method_kw(obj, &method, argc, argv, kwargc, kw_argv);
    }
    // An exception raised by a C extension keeps the original instance, so its
    // methods dispatch there, exactly like the positional path.
    if let Some(extension) = value::exception_ext_object(obj) {
        if value::as_ext_object(extension).is_some() {
            return modules::extension::ext_object_method_kw(
                extension, &method, argc, argv, kwargc, kw_argv,
            );
        }
    }
    if let Some(pairs) = value::as_namespace(obj) {
        if let Some((_, function)) = pairs.iter().find(|(name, _)| name == &method) {
            return builtins::call_kw(*function, argc, argv, kwargc, kw_argv);
        }
    }
    if let Some(module) = value::as_module(obj) {
        // A source (pure-Python) module has no native spec: resolve the
        // attribute from the module namespace and call the resulting value
        // with the keyword binder. `module_call_kw` only knows the native
        // spec tables, so it would report a spurious missing attribute for
        // every pure module (`unittest.mock.patch(target=...)`).
        if module.path().is_some() || hydro_ir::stdlib::module(module.name()).is_none() {
            let function = modules::module_attr(module, &method);
            if exc::pending() {
                return NONE;
            }
            return builtins::call_kw(function, argc, argv, kwargc, kw_argv);
        }
        let module_name = module.name();
        return modules::module_call_kw(
            module_name.as_ptr(),
            module_name.len(),
            method.as_ptr(),
            method.len(),
            argc,
            argv,
            kwargc,
            kw_argv,
        );
    }
    if method == "$super_init" {
        return super_init(obj, &args, &keywords.items);
    }
    if method == "$super_new" {
        // The lowering passes the defining class positionally; keywords are
        // never part of the `super()` protocol.
        return type_error("$super_new() takes no keyword arguments".to_string());
    }
    // `super().name(...)` keyword calls resolve through the proxy's MRO
    // position, exactly like the positional path.
    if let Some(state) = value::as_super(obj) {
        let owner = if let Some(class) = value::instance_class_value(state.object) {
            class
        } else if value::as_class(state.object).is_some() {
            state.object
        } else {
            return attribute_error(obj, &method);
        };
        let Some(entry) = value::class_lookup_after(owner, state.class, &method) else {
            return attribute_error(obj, &method);
        };
        return call_bound_entry(state.object, owner, entry, &method, &args, &keywords.items);
    }
    if crate::modules::argparse::is_handle(obj) {
        return crate::modules::argparse::handle_method_kw(obj, &method, &mut args, &keywords);
    }
    if value::as_list(obj).is_some() && !user_class_overrides(obj, &method) {
        let (params, min_args): (&[&str], usize) = match method.as_str() {
            "sort" => (&["key", "reverse"], 0),
            _ => return keywords.reject("list", &method),
        };
        if let Err(err) = keywords.bind("list", &method, params, min_args, &mut args) {
            return err;
        }
        return list_method(obj, &method, args.as_slice());
    }
    if value::as_dict(obj).is_some() {
        match method.as_str() {
            // `d.update([source], **kwargs)`: keywords are entries layered on
            // top of the positional source, with later keys winning.
            "update" => {
                if args.len() > 1 {
                    return type_error(format!(
                        "update expected at most 1 argument, got {}",
                        args.len()
                    ));
                }
                if let Some(&source) = args.first() {
                    let result = dict_method(obj, "update", &[source]);
                    if exc::pending() {
                        return result;
                    }
                }
                for (name, item) in &keywords.items {
                    let key = value::str_alloc(name.clone());
                    let roots = crate::heap::root_values(&[key, *item]);
                    let result = container::dict_set(obj, key, *item);
                    crate::heap::release_roots(roots);
                    if exc::pending() {
                        return result;
                    }
                }
                return NONE;
            }
            _ => return keywords.reject("dict", &method),
        }
    }
    if value::as_lock(obj).is_some() {
        match method.as_str() {
            "acquire" => {
                if let Err(err) =
                    keywords.bind("lock", &method, &["blocking", "timeout"], 0, &mut args)
                {
                    return err;
                }
                return lock_method(obj, &method, args.as_slice());
            }
            _ => return keywords.reject("lock", &method),
        }
    }
    if let Some(s) = value::as_str(obj) {
        if !user_class_overrides(obj, &method) {
            return str_method_kw(obj, s.to_string(), &method, &mut args, &keywords);
        }
    }
    // `hex` binds its optional `sep`/`bytes_per_sep` keywords; the other
    // bytes/bytearray methods with named parameters bind here too (`bytes` is
    // also the receiver of `bytes.decode(encoding=...)`). Class instances
    // (including scalar subclasses, which may override `hex`) keep instance
    // dispatch below.
    if value::as_instance(obj).is_none() {
        if let Some(bytes) = value::as_bytearray(obj) {
            let data = bytes.clone();
            if method == "hex" {
                return hex_keyword_call("bytearray", &data, &args, &keywords.items);
            }
            return bytes_method_kw(obj, data, "bytearray", &method, &mut args, &keywords);
        }
        if let Some(bytes) = value::as_bytes(obj) {
            let data = bytes.to_vec();
            if method == "hex" {
                return hex_keyword_call("bytes", &data, &args, &keywords.items);
            }
            return bytes_method_kw(obj, data, "bytes", &method, &mut args, &keywords);
        }
    }
    if value::as_pattern(obj).is_some() {
        // `Pattern.match(string, pos=0, endpos=...)`, `sub(repl, string,
        // count=...)` and friends bind their trailing positional parameters by
        // name; the positional dispatcher then sees the full slot vector.
        let params: &[&str] = match method.as_str() {
            "search" | "match" | "fullmatch" | "findall" | "finditer" => {
                &["string", "pos", "endpos"]
            }
            "sub" | "subn" => &["repl", "string", "count"],
            "split" => &["string", "maxsplit"],
            _ => &[],
        };
        if params.is_empty() {
            return keywords.reject("Pattern", &method);
        }
        let min = match method.as_str() {
            "sub" | "subn" => 2,
            _ => 1,
        };
        if let Err(err) = keywords.bind("Pattern", &method, params, min, &mut args) {
            return err;
        }
        return crate::modules::re::pattern_method(obj, &method, args.as_slice());
    }
    if value::as_path(obj).is_some() {
        return path_method_kw(obj, &method, &mut args, &keywords);
    }
    if value::as_arg_parser(obj).is_some() {
        return crate::modules::argparse::method_kw(obj, &method, &mut args, &keywords);
    }
    if value::as_class(obj).is_some() {
        match value::class_lookup(obj, &method) {
            Some(value::ClassEntry::Method(kind, function))
                if matches!(kind, MethodKind::Classmethod | MethodKind::Staticmethod)
                    && !value::function_signature(function).is_empty()
                    && value::function_full_entry(function) != 0 =>
            {
                return call_user_method(obj, obj, kind, function, &method, &args, &keywords.items);
            }
            // A dynamically built class stores `staticmethod(...)` and
            // `classmethod(...)` results as descriptor attributes. Resolve
            // them exactly like the read path and forward the keywords to the
            // wrapped callable: `Meta.static(x=1)`, `Meta.cm(x=1)`.
            Some(value::ClassEntry::Attr(item)) => {
                if let Some(resolved) = descriptor_get(item, NONE, obj) {
                    return builtins::call_kw(resolved, args.len(), args.as_ptr(), kwargc, kw_argv);
                }
            }
            // An ordinary method stays unbound when reached through the class,
            // exactly like the positional path: the caller supplies the
            // receiver itself. `enum.py` builds a class with
            // `metacls.__new__(metacls, cls, bases, classdict, boundary=...)`,
            // which binds the metaclass constructor's keyword-only slots.
            Some(value::ClassEntry::Method(MethodKind::Normal, function))
                if !value::function_signature(function).is_empty()
                    && value::function_full_entry(function) != 0 =>
            {
                return builtins::call_kw(function, args.len(), args.as_ptr(), kwargc, kw_argv);
            }
            None => {
                // A name missing from the class namespace resolves on the
                // metaclass with the class itself as receiver, exactly like the
                // positional path. `enum.py` reaches `Enum._create_(
                // class_name=..., module=...)` this way, and a classmethod of
                // the metaclass (`Meta.cm(x=1)`) binds its owner.
                let metaclass = lookup_metaclass(obj);
                if let Some(entry) = value::class_lookup(metaclass, &method) {
                    if !matches!(&entry, value::ClassEntry::Method(MethodKind::Property, _)) {
                        return call_bound_entry(
                            obj,
                            metaclass,
                            entry,
                            &method,
                            &args,
                            &keywords.items,
                        );
                    }
                }
                // Some metaclass slots are synthesized by attribute lookup
                // rather than stored in the namespace (the native `type`
                // classmethod `__prepare__`, which ignores the class-header
                // keywords). `Meta.__prepare__(name, bases, **kwds)` must
                // still resolve and bind those keywords through the callable.
                let bound = getattr_named(obj, &method);
                if exc::pending() {
                    if exc::pending_tag() == i64::from(ATTRIBUTE_ERROR) {
                        exc::clear();
                    } else {
                        return NONE;
                    }
                } else if bound != NONE {
                    return builtins::call_kw(bound, args.len(), args.as_ptr(), kwargc, kw_argv);
                }
            }
            _ => {
                // `type.__prepare__` has no Python signature, so the arms
                // above skip it, but it accepts (and ignores) the class
                // header keywords. `types.prepare_class` calls it with
                // `metaclass=`/arbitrary names that CPython discards.
                if method == "__prepare__" {
                    return type_class_method(obj, "__prepare__", &args, &keywords.items);
                }
            }
        }
        return keywords.reject("class", &method);
    }
    // `random.Random` generators are a dedicated value kind (not class
    // instances), so their keyword calls are bound by the module dispatcher.
    if value::as_random(obj).is_some() {
        return crate::modules::random_method_kw(obj, &method, &args, &keywords.items);
    }
    if value::as_instance(obj).is_some() {
        // Generated user methods carry full parameter metadata and a uniform
        // full-argv trampoline. Bind all parameter kinds (including
        // keyword-only slots and **kwargs) before falling back to the native
        // class tables.
        if let Some(state) = value::as_instance(obj) {
            if let Some(value::ClassEntry::Method(kind, function)) =
                value::class_lookup(state.class, &method)
            {
                // Native methods such as `ExitStack.callback` forward the
                // call-site keywords to the callable they register; their
                // spec declares dynamic keyword support, so dispatch them
                // with the receiver in the positional list.
                if let Some(func) = value::as_function(function) {
                    if let value::FunctionBody::Native { module, name } = &func.body {
                        if crate::modules::native_accepts_keywords(module, name) {
                            let mut call_args = Vec::with_capacity(args.len() + 1);
                            call_args.push(obj);
                            call_args.extend_from_slice(&args);
                            return crate::modules::call_native_kw(
                                module,
                                name,
                                call_args.len(),
                                call_args.as_ptr(),
                                kwargc,
                                kw_argv,
                            );
                        }
                    }
                }
                // A class-body value can be a callable *wrapper* rather than a
                // generated method: `@contextmanager` stores a partial that
                // binds the decorated generator, and decorators may store a
                // bound method. Such a value must forward the receiver and the
                // keywords to its own binder even when the entry still carries
                // stale signature metadata, so this runs before the generated
                // binder below (which would reject a name the wrapper accepts).
                let forwards_keywords = matches!(
                    value::as_function(function).map(|function| &function.body),
                    Some(
                        value::FunctionBody::Partial { .. }
                            | value::FunctionBody::BoundMethod { .. }
                    )
                );
                if forwards_keywords && kind != MethodKind::Property {
                    let mut call_args = Vec::with_capacity(args.len() + 1);
                    match kind {
                        MethodKind::Staticmethod => {}
                        MethodKind::Classmethod => call_args.push(state.class),
                        _ => call_args.push(obj),
                    }
                    call_args.extend_from_slice(&args);
                    return builtins::call_kw(
                        function,
                        call_args.len(),
                        call_args.as_ptr(),
                        kwargc,
                        kw_argv,
                    );
                }
                if kind != MethodKind::Property
                    && !value::function_signature(function).is_empty()
                    && value::function_full_entry(function) != 0
                {
                    return call_user_method_kw(
                        obj,
                        state.class,
                        kind,
                        function,
                        &method,
                        &args,
                        &keywords,
                    );
                }
            }
            // Descriptor attributes (a dynamically stored `staticmethod(...)`
            // or a property object) resolve through `__get__` before the
            // keyword call, matching the attribute-read path.
            if let Some(value::ClassEntry::Attr(item)) = value::class_lookup(state.class, &method) {
                if let Some(resolved) = descriptor_get(item, obj, state.class) {
                    return builtins::call_kw(resolved, argc, argv, kwargc, kw_argv);
                }
                // A class stored as a class attribute (`class Outer: class
                // Inner: ...`) is returned unchanged by attribute access, so
                // `self.Inner(value=...)` calls the class value itself with no
                // receiver. The positional path already runs
                // `builtins::call(item, ...)` through `call_bound_entry`; the
                // keyword path must forward the names to the class constructor
                // (which binds `__init__`) instead of rejecting them.
                if value::as_class(item).is_some() {
                    return builtins::call_kw(item, argc, argv, kwargc, kw_argv);
                }
                // A decorated method is stored as a plain attribute whose
                // value is a callable wrapper (`@contextmanager` stores a
                // partial binding the decorated generator). It is not a
                // descriptor, so the read returns it unchanged; the positional
                // path binds the receiver through `call_bound_entry`, and the
                // keyword path must do the same and forward the names to the
                // wrapper instead of rejecting them.
                let callable_wrapper = value::as_function(item).is_some_and(|function| {
                    matches!(
                        &function.body,
                        value::FunctionBody::Partial { .. }
                            | value::FunctionBody::BoundMethod { .. }
                    )
                });
                if callable_wrapper {
                    let mut call_args = Vec::with_capacity(args.len() + 1);
                    call_args.push(obj);
                    call_args.extend_from_slice(&args);
                    return builtins::call_kw(
                        item,
                        call_args.len(),
                        call_args.as_ptr(),
                        kwargc,
                        kw_argv,
                    );
                }
                if is_descriptor_function(item) {
                    if !value::function_signature(item).is_empty()
                        && value::function_full_entry(item) != 0
                    {
                        // A signed native/host attribute binds exactly like a
                        // class-body method: the shared keyword binder fills
                        // the receiver slot and the named parameters.
                        return call_user_method_kw(
                            obj,
                            state.class,
                            MethodKind::Normal,
                            item,
                            &method,
                            &args,
                            &keywords,
                        );
                    }
                    let mut call_args = Vec::with_capacity(args.len() + 1);
                    call_args.push(obj);
                    call_args.extend_from_slice(&args);
                    return builtins::call_kw(
                        item,
                        call_args.len(),
                        call_args.as_ptr(),
                        kwargc,
                        kw_argv,
                    );
                }
                if !value::function_signature(item).is_empty()
                    && value::function_full_entry(item) != 0
                {
                    let mut call_args = Vec::with_capacity(args.len() + 1);
                    call_args.push(obj);
                    call_args.extend_from_slice(&args);
                    return builtins::call_kw(
                        item,
                        call_args.len(),
                        call_args.as_ptr(),
                        kwargc,
                        kw_argv,
                    );
                }
                // Every other class attribute is a plain value the read
                // returns unchanged (a nested class, a callable object, a
                // C-level function such as `os.unlink`), so the call belongs
                // to that value without a receiver, exactly like the
                // positional path in `call_bound_entry`.
                return builtins::call_kw(item, argc, argv, kwargc, kw_argv);
            }
        }
        // A keyword call to a name neither the class nor the instance defines
        // resolves through the class's `__getattr__`, exactly like the
        // positional path; the value it returns receives the keywords.
        if let Some(class) = value::instance_class_value(obj) {
            if value::class_lookup(class, &method).is_none()
                && value::instance_attr(obj, &method).is_none()
                && instance_attribute_hook(class, "__getattr__").is_some()
            {
                let callable = getattr(obj, method.as_ptr(), method.len());
                if exc::pending() {
                    return NONE;
                }
                return builtins::call_kw(callable, argc, argv, kwargc, kw_argv);
            }
        }
        // Native class methods with declared parameter names bind keywords;
        // generated user methods have no names in this ABI.
        if let Some((params, min_args)) = native_instance_params(obj, &method) {
            let receiver = value::instance_class_name(obj).unwrap_or("instance");
            if let Err(err) = keywords.bind(receiver, &method, params, min_args, &mut args) {
                return err;
            }
            return instance_method(obj, &method, args.len(), args.as_ptr());
        }
        // `random.Random` methods bind the fixed names (`sample(pop, k=3)`,
        // `randrange(start, stop, step=2)`, `choices(..., k=5)`); the module
        // dispatcher owns those signatures.
        if value::as_random(obj).is_some() {
            return crate::modules::random_method_kw(obj, &method, &args, &keywords.items);
        }
        // Function values carry no parameter names in this ABI, so user
        // methods only support positional arguments.
        return keywords.reject(&value::type_name_of(obj), &method);
    }
    // `dict` reaches here as the builtin type value for a keyword call such as
    // `dict.update(mapping, **kw)`; the mapping operand is the first argument.
    if is_builtin_dict_type(obj) {
        if let Some(function) = value::native_dict_method(&method) {
            return builtins::call_kw(function, argc, argv, kwargc, kw_argv);
        }
        return attribute_error(obj, &method);
    }
    // `int.from_bytes` binds `byteorder` and the keyword-only `signed`;
    // `to_bytes`/`bit_length` do the same for integer receivers.
    if is_builtin_int_type(obj) {
        return int_class_method(obj, &method, &args, &keywords.items);
    }
    if is_builtin_bytes_type(obj) {
        return bytes_class_method(obj, &method, &args, &keywords.items);
    }
    if is_builtin_float_type(obj) {
        return float_class_method(obj, &method, &args, &keywords.items);
    }
    if is_builtin_type_type(obj) {
        return type_class_method(obj, &method, &args, &keywords.items);
    }
    if is_integer_value(obj) {
        return int_method(obj, &method, &args, &keywords.items);
    }
    // Native thread objects expose `join(timeout=...)`; bind the keyword to
    // the same positional slot the positional ABI uses.
    if value::as_thread(obj).is_some() && method == "join" {
        if let Err(err) = keywords.bind("Thread", "join", &["timeout"], 0, &mut args) {
            return err;
        }
        return thread_method(obj, "join", &args);
    }
    // `sys.stdout.reconfigure(encoding=..., errors=..., newline=...,
    // line_buffering=..., write_through=...)`: keyword-only in CPython, so
    // bind the names to the method's positional slots here.
    if value::as_std_stream(obj).is_some() {
        if method == "reconfigure" {
            if let Err(err) = keywords.bind(
                "TextIOWrapper",
                "reconfigure",
                &[
                    "encoding",
                    "errors",
                    "newline",
                    "line_buffering",
                    "write_through",
                ],
                0,
                &mut args,
            ) {
                return err;
            }
            return std_stream_method(obj, &method, &args);
        }
        return keywords.reject("TextIOWrapper", &method);
    }
    // `lock.acquire(blocking=True, timeout=-1)`: bind the two named slots.
    if value::as_lock(obj).is_some() {
        if method == "acquire" {
            if let Err(err) =
                keywords.bind("lock", "acquire", &["blocking", "timeout"], 0, &mut args)
            {
                return err;
            }
            return lock_method(obj, "acquire", &args);
        }
        return keywords.reject("lock", &method);
    }
    // `queue.Queue.put(item, block=True, timeout=None)` and
    // `get(block=True, timeout=None)` bind their named slots.
    if value::as_queue(obj).is_some() {
        let (params, min_args): (&[&str], usize) = match method.as_str() {
            "put" => (&["item", "block", "timeout"], 1),
            "put_nowait" => (&["item"], 1),
            "get" => (&["block", "timeout"], 0),
            "get_nowait" | "qsize" | "empty" | "full" => (&[], 0),
            _ => return keywords.reject("Queue", &method),
        };
        if let Err(err) = keywords.bind("Queue", &method, params, min_args, &mut args) {
            return err;
        }
        return queue_method(obj, &method, &args);
    }
    // Native objects whose methods take no keyword parameters (and every
    // other receiver kind) reject the keywords explicitly.
    keywords.reject(value::type_name(obj), &method)
}

/// `obj.name(args..., *star, name=value..., **star_map)`.
///
/// Normalizes the positional and keyword operands exactly like
/// [`crate::core::builtins::call_star_kw`], then dispatches through [`call_kw`]
/// so every receiver kind (class, instance, native object) keeps its existing
/// keyword rules.
#[allow(clippy::too_many_arguments)]
pub(crate) fn method_star_kw(
    receiver: i64,
    name_ptr: *const u8,
    name_len: usize,
    argc: usize,
    argv: *const i64,
    star: i64,
    kwargc: usize,
    kw_argv: *const i64,
    star_map: i64,
) -> i64 {
    if argc > 0 && argv.is_null() {
        return type_error(format!(
            "method call received {argc} argument(s) without an argument buffer"
        ));
    }
    if argc > isize::MAX as usize / std::mem::size_of::<i64>()
        || kwargc > isize::MAX as usize / (2 * std::mem::size_of::<i64>())
    {
        return type_error("method call has too many arguments".to_string());
    }
    let Some(method) = decode_name(name_ptr, name_len) else {
        return attribute_error(receiver, "");
    };
    // SAFETY: ABI contract: `argv`/`kw_argv` point at readable buffers whose
    // lengths were validated above.
    let mut args: Vec<i64> = if argc == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(argv, argc) }.to_vec()
    };
    if star != NONE {
        match builtins::star_sequence(star) {
            Ok(items) => args.extend_from_slice(&items),
            Err(err) => return err,
        }
    }
    let mut keywords: Vec<(String, i64)> = Vec::with_capacity(kwargc);
    if kwargc > 0 {
        if kw_argv.is_null() {
            return type_error(
                "keyword arguments were passed without an argument buffer".to_string(),
            );
        }
        // SAFETY: ABI contract: `kw_argv` holds `2 * kwargc` readable values.
        let pairs = unsafe { std::slice::from_raw_parts(kw_argv, kwargc * 2) };
        for pair in pairs.as_chunks::<2>().0 {
            let Some(keyword) = value::as_str(pair[0]) else {
                return type_error("keyword name must be str".to_string());
            };
            keywords.push((keyword.to_string(), pair[1]));
        }
    }
    if star_map != NONE {
        let Some(mapping) = value::as_dict(star_map) else {
            return type_error(format!(
                "argument after ** must be a mapping, not '{}'",
                value::type_name(star_map)
            ));
        };
        let entries: Vec<(i64, i64)> = mapping.to_vec();
        for (key, item) in entries {
            let Some(keyword) = value::as_str(key) else {
                return type_error("keywords must be strings".to_string());
            };
            if keywords
                .iter()
                .any(|(existing, _)| existing.as_str() == keyword)
            {
                return type_error(format!(
                    "{method}() got multiple values for keyword argument '{keyword}'"
                ));
            }
            keywords.push((keyword.to_string(), item));
        }
    }
    let mut roots_source: Vec<i64> = args.clone();
    roots_source.extend(keywords.iter().map(|(_, item)| *item));
    let roots = crate::heap::root_values(&roots_source);
    let mut pairs: Vec<i64> = Vec::with_capacity(keywords.len() * 2);
    for (keyword, item) in &keywords {
        let name_value = value::str_alloc(keyword.clone());
        // Root the freshly allocated name immediately: `pairs` is native
        // memory the collector cannot scan, and the next allocation may
        // collect this one before the dispatcher sees the pair. The single
        // release below covers these roots because they start after `roots`.
        crate::heap::root_values(std::slice::from_ref(&name_value));
        pairs.push(name_value);
        pairs.push(*item);
    }
    let result = call_kw(
        receiver,
        name_ptr,
        name_len,
        args.len(),
        args.as_ptr(),
        keywords.len(),
        pairs.as_ptr(),
    );
    crate::heap::release_roots(roots);
    result
}

/// Keyword dispatch for string methods: `split`, `rsplit`, `splitlines`,
/// `expandtabs`, `replace`, `startswith`, `endswith`, `removeprefix`,
/// `removesuffix` and `count` bind their named parameters; every other method
/// rejects them.
fn str_method_kw(
    obj: i64,
    s: String,
    method: &str,
    args: &mut Vec<i64>,
    keywords: &KeywordArgs,
) -> i64 {
    if method == "format" {
        return match crate::format::call_format_kw(&s, args, &keywords.items) {
            Ok(text) => value::str_alloc(text),
            Err(error) => exc::raise_with_message(error.tag, &error.message),
        };
    }
    let (params, min_args): (&[&str], usize) = match method {
        "split" | "rsplit" => (&["sep", "maxsplit"], 0),
        "splitlines" => (&["keepends"], 0),
        "expandtabs" => (&["tabsize"], 0),
        "replace" => (&["old", "new", "count"], 2),
        "startswith" => (&["prefix", "start", "end"], 1),
        "endswith" => (&["suffix", "start", "end"], 1),
        "removeprefix" => (&["prefix"], 1),
        "removesuffix" => (&["suffix"], 1),
        "count" => (&["sub", "start", "end"], 1),
        _ => return keywords.reject("str", method),
    };
    if let Err(err) = keywords.bind("str", method, params, min_args, args) {
        return err;
    }
    str_method(obj, s, method, args.as_slice())
}

/// Keyword dispatch for `bytes`/`bytearray` methods.
///
/// The named parameters mirror the `str` table plus `decode(encoding,
/// errors)`; the binder fills the positional slots the runtime dispatch
/// already understands.
fn bytes_method_kw(
    obj: i64,
    data: Vec<u8>,
    kind: &str,
    method: &str,
    args: &mut Vec<i64>,
    keywords: &KeywordArgs,
) -> i64 {
    let (params, min_args): (&[&str], usize) = match method {
        "split" | "rsplit" => (&["sep", "maxsplit"], 0),
        "splitlines" => (&["keepends"], 0),
        "expandtabs" => (&["tabsize"], 0),
        "replace" => (&["old", "new", "count"], 2),
        "startswith" => (&["prefix", "start", "end"], 1),
        "endswith" => (&["suffix", "start", "end"], 1),
        "find" | "index" | "count" => (&["sub", "start", "end"], 1),
        "strip" | "lstrip" | "rstrip" => (&["chars"], 0),
        "center" | "ljust" | "rjust" => (&["width", "fillchar"], 1),
        "decode" => (&["encoding", "errors"], 0),
        "translate" => (&["table", "delete"], 1),
        "partition" | "rpartition" => (&["sep"], 1),
        "removeprefix" | "removesuffix" => (&["prefix"], 1),
        _ => return keywords.reject(kind, method),
    };
    if let Err(err) = keywords.bind(kind, method, params, min_args, args) {
        return err;
    }
    if kind == "bytearray" {
        bytearray_method(obj, method, args.as_slice())
    } else {
        bytes_method(obj, data, method, args.as_slice())
    }
}

/// Keyword dispatch for `pathlib.Path` methods. `joinpath(*parts)` takes no
/// keyword parameters and is therefore rejected like any other unsupported
/// method.
fn path_method_kw(obj: i64, method: &str, args: &mut Vec<i64>, keywords: &KeywordArgs) -> i64 {
    let (params, min_args): (&[&str], usize) = match method {
        "mkdir" => (&["parents", "exist_ok"], 0),
        "touch" => (&["mode", "exist_ok"], 0),
        "open" => (&["mode", "buffering", "encoding", "errors", "newline"], 0),
        "write_text" => (&["text", "encoding"], 1),
        "read_text" => (&["encoding"], 0),
        "write_bytes" => (&["data"], 1),
        "glob" => (&["pattern"], 1),
        "resolve" => (&["strict"], 0),
        "absolute" => (&[], 0),
        _ => return keywords.reject("Path", method),
    };
    if let Err(err) = keywords.bind("Path", method, params, min_args, args) {
        return err;
    }
    path_method(obj, method, args.as_slice())
}

// builtin type-level attributes

thread_local! {
    /// Cached `__repr__` callables for builtin types, keyed by type name and
    /// tagged with the heap generation that owns the value.
    static BUILTIN_TYPE_REPRS: RefCell<HashMap<&'static str, (u64, i64)>> =
        RefCell::new(HashMap::new());
    /// Stable `__dict__` namespaces of builtin type spellings, keyed by type
    /// name and tagged with the heap generation that owns the value. The
    /// mapping is registered as a GC root while the cache holds it.
    static BUILTIN_TYPE_NAMESPACES: RefCell<HashMap<&'static str, (u64, i64)>> =
        RefCell::new(HashMap::new());
}

/// Builtin types whose type-level `__repr__` the runtime exposes.
///
/// `pprint` keys its dispatch table on `dict.__repr__` and compares
/// `type(object).__repr__` with `is dict.__repr__`, so every lookup must
/// return the same callable object.
fn builtin_repr_type_name(builtin: hydro_ir::Builtin) -> Option<&'static str> {
    Some(match builtin {
        hydro_ir::Builtin::Dict => "dict",
        hydro_ir::Builtin::List => "list",
        hydro_ir::Builtin::Set => "set",
        hydro_ir::Builtin::Frozenset => "frozenset",
        hydro_ir::Builtin::Tuple => "tuple",
        hydro_ir::Builtin::Str => "str",
        hydro_ir::Builtin::Bytes => "bytes",
        hydro_ir::Builtin::ByteArray => "bytearray",
        hydro_ir::Builtin::Int => "int",
        _ => return None,
    })
}

/// Type name of a cached native class in the exposed `__repr__` set.
///
/// Only classes cached by [`value::type_class`] qualify, so a user class that
/// happens to be named `dict` keeps its own `__repr__`.
fn cached_repr_type_name(class: i64) -> Option<&'static str> {
    if !value::is_cached_type_class(class) {
        return None;
    }
    let name = value::class_display_name(class)?;
    matches!(
        name,
        "dict" | "list" | "set" | "frozenset" | "tuple" | "str" | "bytes" | "bytearray" | "int"
    )
    .then_some(name)
}

/// Stable `__repr__` callable for the builtin type called `name`.
///
/// The value is the native `repr` builtin, which already runs
/// [`value::repr`] on its single argument, so the unbound form
/// `dict.__repr__(value)` has CPython's descriptor shape. It is cached per
/// heap generation and registered as a GC root while the cache holds it;
/// [`crate::heap::reset`] bumps the generation and drops the roots, so a later
/// access allocates a fresh callable instead of returning a freed object.
fn builtin_type_repr(name: &'static str) -> i64 {
    let generation = crate::heap::generation();
    let cached = BUILTIN_TYPE_REPRS.with(|cache| {
        cache
            .borrow()
            .get(name)
            .filter(|(cached, _)| *cached == generation)
            .map(|(_, value)| *value)
    });
    if let Some(value) = cached {
        return value;
    }
    let wrapper = value::builtin_function_new(hydro_ir::Builtin::Repr);
    crate::heap::add_thread_root(wrapper);
    BUILTIN_TYPE_REPRS.with(|cache| {
        cache.borrow_mut().insert(name, (generation, wrapper));
    });
    wrapper
}

/// The Python type name a builtin type spelling denotes, for the types whose
/// `__dict__` the runtime publishes.
///
/// The spellings are callable function values (or native `builtins` module
/// functions for `object`, `complex` and `slice`), while CPython exposes them
/// as type objects whose `__dict__` carries the type namespace. Only the types
/// listed here get that namespace; ordinary builtin functions (`len`, `print`,
/// ...) keep CPython's missing `__dict__`.
fn builtin_type_namespace_name(obj: i64) -> Option<&'static str> {
    let function = value::as_function(obj)?;
    Some(match &function.body {
        value::FunctionBody::Builtin(builtin) => match builtin {
            hydro_ir::Builtin::Tuple => "tuple",
            hydro_ir::Builtin::Dict => "dict",
            hydro_ir::Builtin::List => "list",
            hydro_ir::Builtin::Set => "set",
            hydro_ir::Builtin::Str => "str",
            hydro_ir::Builtin::Int => "int",
            hydro_ir::Builtin::Float => "float",
            hydro_ir::Builtin::Bytes => "bytes",
            hydro_ir::Builtin::Bool => "bool",
            hydro_ir::Builtin::Range => "range",
            hydro_ir::Builtin::Object => "object",
            hydro_ir::Builtin::Property => "property",
            hydro_ir::Builtin::Staticmethod => "staticmethod",
            hydro_ir::Builtin::Classmethod => "classmethod",
            hydro_ir::Builtin::Super => "super",
            hydro_ir::Builtin::Enumerate => "enumerate",
            hydro_ir::Builtin::Map => "map",
            hydro_ir::Builtin::Filter => "filter",
            hydro_ir::Builtin::Zip => "zip",
            hydro_ir::Builtin::Reversed => "reversed",
            hydro_ir::Builtin::Frozenset => "frozenset",
            hydro_ir::Builtin::ByteArray => "bytearray",
            hydro_ir::Builtin::MemoryView => "memoryview",
            _ => return None,
        },
        // `complex` and `slice` have no `Builtin` variant: source uses them
        // through the `builtins` module dispatcher.
        value::FunctionBody::Native {
            module: "builtins",
            name,
        } => match *name {
            "object" => "object",
            "complex" => "complex",
            "slice" => "slice",
            _ => return None,
        },
        _ => return None,
    })
}

/// `__dict__` of a builtin type spelling: the type's namespace mapping.
///
/// CPython's type objects expose their namespace; Hydro spells the same type
/// as a function value, so the mapping is synthesized (once per type and heap
/// generation) and returned on every read, which keeps
/// `tuple.__dict__ is tuple.__dict__` true. It holds `__name__`,
/// `__qualname__`, `__module__` and every documented method the runtime
/// already dispatches for the type, so membership (`name in tuple.__dict__`)
/// agrees with the attributes the type answers. The method values are the same
/// stable unbound callables attribute reads return.
fn builtin_type_namespace_of(obj: i64) -> Option<i64> {
    let type_name = builtin_type_namespace_name(obj)?;
    let generation = crate::heap::generation();
    let cached = BUILTIN_TYPE_NAMESPACES.with(|cache| {
        cache
            .borrow()
            .get(type_name)
            .filter(|(cached, _)| *cached == generation)
            .map(|(_, value)| *value)
    });
    if let Some(namespace) = cached {
        return Some(namespace);
    }
    // The mapping is rooted for the whole build, so a collection triggered by
    // one entry's allocation cannot drop an entry stored earlier.
    let namespace = value::dict_new(Vec::new());
    let namespace_roots = crate::heap::root_values(std::slice::from_ref(&namespace));
    {
        let insert = |name: &str, item: i64| {
            let key = value::str_alloc(name.to_string());
            let roots = crate::heap::root_values(&[key, item]);
            crate::container::dict_set(namespace, key, item);
            crate::heap::release_roots(roots);
        };
        insert("__name__", value::str_alloc(value::function_name(obj)));
        insert(
            "__qualname__",
            value::str_alloc(value::function_qualname(obj)),
        );
        insert("__module__", value::str_alloc("builtins".to_string()));
        // `pprint` and `inspect` compare the type-level `__repr__` with the
        // `dict.__repr__` the type value returns from attribute access; the
        // namespace entry must be that same cached callable.
        if matches!(
            type_name,
            "dict" | "list" | "set" | "frozenset" | "tuple" | "str" | "bytes" | "bytearray" | "int"
        ) {
            insert("__repr__", builtin_type_repr(type_name));
        }
        if let Some(methods) = builtin_type_method_names(type_name) {
            for &method in methods {
                // `dict`'s mapping methods are unbound native functions in its
                // namespace (with `fromkeys` bound to the class); every other
                // type's table entries are the stable unbound wrappers
                // attribute reads return.
                let item = if type_name == "dict" {
                    match value::native_dict_method(method) {
                        Some(native) if method == "fromkeys" => {
                            value::partial_new(native, vec![value::dict_class()])
                        }
                        Some(native) => native,
                        None => builtin_type_method(obj, type_name, method),
                    }
                } else {
                    builtin_type_method(obj, type_name, method)
                };
                insert(method, item);
            }
        }
    }
    crate::heap::add_thread_root(namespace);
    BUILTIN_TYPE_NAMESPACES.with(|cache| {
        cache
            .borrow_mut()
            .insert(type_name, (generation, namespace));
    });
    crate::heap::release_roots(namespace_roots);
    Some(namespace)
}

/// Documented methods of a builtin type spelling.
///
/// `str.islower` is CPython's unbound method descriptor; the runtime exposes
/// it as a stable callable that applies the method to its first argument. Only
/// the documented names are listed, so `str.nonsense` still reports
/// `AttributeError`; the value-level dispatchers accept a wider internal
/// vocabulary. `int.__index__` is part of `int`'s public surface
/// (`operator.index` uses it and `test_index` calls it directly), and the six
/// rich-comparison slot wrappers are real `int`/`bool` attributes
/// (`int.__lt__(a, b)`); user code such as test_sort's `WackyComparator` calls
/// them to bypass its own override.
pub(crate) fn builtin_type_method_names(name: &str) -> Option<&'static [&'static str]> {
    /// `bool` inherits `int`'s method surface.
    const INT_METHODS: &[&str] = &[
        "__index__",
        "__round__",
        "__lt__",
        "__le__",
        "__gt__",
        "__ge__",
        "__eq__",
        "__ne__",
        "__abs__",
        "__add__",
        "__and__",
        "__ceil__",
        "__floor__",
        "__floordiv__",
        "__invert__",
        "__lshift__",
        "__mod__",
        "__mul__",
        "__neg__",
        "__or__",
        "__pos__",
        "__pow__",
        "__radd__",
        "__rand__",
        "__rfloordiv__",
        "__rlshift__",
        "__rmod__",
        "__rmul__",
        "__ror__",
        "__rpow__",
        "__rrshift__",
        "__rshift__",
        "__rsub__",
        "__rtruediv__",
        "__rxor__",
        "__sub__",
        "__truediv__",
        "__trunc__",
        "__xor__",
        "bit_length",
        "from_bytes",
        "is_integer",
        "to_bytes",
    ];
    const FLOAT_METHODS: &[&str] = &[
        "__abs__",
        "__add__",
        "__ceil__",
        "__eq__",
        "__float__",
        "__floor__",
        "__floordiv__",
        "__ge__",
        "__gt__",
        "__hash__",
        "__le__",
        "__lt__",
        "__mod__",
        "__mul__",
        "__ne__",
        "__neg__",
        "__pos__",
        "__pow__",
        "__radd__",
        "__rfloordiv__",
        "__rmod__",
        "__rmul__",
        "__round__",
        "__rpow__",
        "__rsub__",
        "__rtruediv__",
        "__sub__",
        "__truediv__",
        "__trunc__",
        "as_integer_ratio",
        "conjugate",
        "fromhex",
        "hex",
        "is_integer",
    ];
    Some(match name {
        "int" | "bool" => INT_METHODS,
        "float" => FLOAT_METHODS,
        "str" => &[
            "capitalize",
            "casefold",
            "center",
            "count",
            "encode",
            "endswith",
            "expandtabs",
            "find",
            "format",
            "format_map",
            "index",
            "isalnum",
            "isalpha",
            "isascii",
            "isdecimal",
            "isdigit",
            "isidentifier",
            "islower",
            "isnumeric",
            "isprintable",
            "isspace",
            "istitle",
            "isupper",
            "join",
            "ljust",
            "lower",
            "lstrip",
            "maketrans",
            "partition",
            "removeprefix",
            "removesuffix",
            "replace",
            "rfind",
            "rindex",
            "rjust",
            "rpartition",
            "rsplit",
            "rstrip",
            "split",
            "splitlines",
            "startswith",
            "strip",
            "swapcase",
            "title",
            "translate",
            "upper",
            "zfill",
            "__add__",
            "__contains__",
            "__getitem__",
            "__len__",
            "__mul__",
            "__rmul__",
            "__hash__",
        ],
        "bytes" => &[
            "capitalize",
            "center",
            "count",
            "decode",
            "endswith",
            "expandtabs",
            "find",
            "hex",
            "index",
            "isalnum",
            "isalpha",
            "isascii",
            "isdigit",
            "islower",
            "isspace",
            "istitle",
            "isupper",
            "join",
            "ljust",
            "lower",
            "lstrip",
            "maketrans",
            "partition",
            "removeprefix",
            "removesuffix",
            "replace",
            "rfind",
            "rindex",
            "rjust",
            "rpartition",
            "rsplit",
            "rstrip",
            "split",
            "splitlines",
            "startswith",
            "strip",
            "swapcase",
            "title",
            "translate",
            "upper",
            "zfill",
            "__add__",
            "__contains__",
            "__getitem__",
            "__len__",
            "__mul__",
            "__rmul__",
        ],
        "bytearray" => &[
            "append",
            "capitalize",
            "center",
            "clear",
            "copy",
            "count",
            "decode",
            "endswith",
            "expandtabs",
            "extend",
            "find",
            "fromhex",
            "hex",
            "index",
            "insert",
            "isalnum",
            "isalpha",
            "isascii",
            "isdigit",
            "islower",
            "isspace",
            "istitle",
            "isupper",
            "join",
            "ljust",
            "lower",
            "lstrip",
            "maketrans",
            "partition",
            "pop",
            "remove",
            "removeprefix",
            "removesuffix",
            "replace",
            "reverse",
            "rfind",
            "rindex",
            "rjust",
            "rpartition",
            "rsplit",
            "rstrip",
            "split",
            "splitlines",
            "startswith",
            "strip",
            "swapcase",
            "title",
            "translate",
            "upper",
            "zfill",
            "__add__",
            "__contains__",
            "__delitem__",
            "__getitem__",
            "__iadd__",
            "__imul__",
            "__len__",
            "__mul__",
            "__rmul__",
            "__setitem__",
        ],
        "list" => &[
            "append",
            "clear",
            "copy",
            "count",
            "extend",
            "index",
            "insert",
            "pop",
            "remove",
            "reverse",
            "sort",
            "__add__",
            "__contains__",
            "__delitem__",
            "__getitem__",
            "__iadd__",
            "__imul__",
            "__iter__",
            "__len__",
            "__mul__",
            "__rmul__",
            "__setitem__",
        ],
        "tuple" => &[
            "count",
            "index",
            "__add__",
            "__contains__",
            "__getitem__",
            "__iter__",
            "__len__",
            "__mul__",
            "__rmul__",
        ],
        "set" => &[
            "add",
            "clear",
            "copy",
            "difference",
            "difference_update",
            "discard",
            "intersection",
            "intersection_update",
            "isdisjoint",
            "issubset",
            "issuperset",
            "pop",
            "remove",
            "symmetric_difference",
            "symmetric_difference_update",
            "union",
            "update",
            "__contains__",
        ],
        "frozenset" => &[
            "copy",
            "difference",
            "intersection",
            "isdisjoint",
            "issubset",
            "issuperset",
            "symmetric_difference",
            "union",
            "__contains__",
            "__len__",
        ],
        "dict" => &[
            "clear",
            "copy",
            "get",
            "items",
            "keys",
            "pop",
            "popitem",
            "setdefault",
            "update",
            "values",
            "__contains__",
            "__delitem__",
            "__getitem__",
            "__len__",
            "__setitem__",
        ],
        "range" => &[
            "count",
            "index",
            "__contains__",
            "__getitem__",
            "__iter__",
            "__len__",
        ],
        "memoryview" => &[
            "cast",
            "release",
            "tobytes",
            "tolist",
            "__enter__",
            "__exit__",
        ],
        _ => return None,
    })
}

/// The native builtin type a Python subclass instance inherits its method
/// surface from (`list` for `class L(list)`, `str` for `class S(str): …`).
fn native_builtin_base_name(obj: i64) -> Option<&'static str> {
    let class = value::instance_class_value(obj)?;
    for &ancestor in value::class_mro(class).iter() {
        if !value::is_cached_type_class(ancestor) {
            continue;
        }
        let Some(name) = value::class_display_name(ancestor) else {
            continue;
        };
        if builtin_type_method_names(name).is_some() {
            return Some(name);
        }
    }
    None
}

thread_local! {
    /// Stable unbound-method callables of builtin type spellings, keyed by
    /// `(type, method)` and tagged with the heap generation that owns them.
    static BUILTIN_TYPE_METHODS: RefCell<HashMap<(String, String), (u64, i64)>> =
        RefCell::new(HashMap::new());
}

/// Stable unbound-method callable of a builtin type spelling.
///
/// `str.islower`, `list.append`, ... read back the same object every time,
/// like CPython's method descriptors (`str.islower is str.islower`). The
/// callable carries the type spelling as its receiver: invoking it applies the
/// method to the first argument (see the forwarding arm in [`call`]).
fn builtin_type_method(obj: i64, type_name: &str, method: &str) -> i64 {
    let generation = crate::heap::generation();
    let cached = BUILTIN_TYPE_METHODS.with(|cache| {
        cache
            .borrow()
            .get(&(type_name.to_string(), method.to_string()))
            .filter(|(cached, _)| *cached == generation)
            .map(|(_, value)| *value)
    });
    if let Some(value) = cached {
        return value;
    }
    let unbound = if method == "__hash__" {
        // `str.__hash__` (and the other scalar types') is the unbound slot
        // wrapper: calling it with an instance hashes that instance, exactly
        // like `hash(x)`.
        value::builtin_function_new(hydro_ir::Builtin::Hash)
    } else {
        value::bound_method_new(obj, method.to_string())
    };
    crate::heap::add_thread_root(unbound);
    BUILTIN_TYPE_METHODS.with(|cache| {
        cache.borrow_mut().insert(
            (type_name.to_string(), method.to_string()),
            (generation, unbound),
        );
    });
    unbound
}

/// Dispatches `obj.<name>` for data attributes of native objects, class
/// instances, class objects and built-in exception objects.
///
/// Method attributes stay callable through [`call`] and remain an
/// `AttributeError` when read without a call; a `@property` is a data
/// attribute and calls its getter. Class instances resolve their own attribute
/// table first, then `__class__`, properties and the frozen class attributes.
/// Class objects expose their frozen attributes, `__name__` and the cached
/// type-level `__repr__` used by `pprint`. Exception
/// objects expose `args`, `__class__`, `__cause__`, `__context__`,
/// `__suppress_context__` and `__traceback__` through
/// [`crate::exc::exception_attr`]. Unknown names and receivers without
/// attributes report a pending `AttributeError` and return `None`.
///
/// Class instances follow Python's attribute protocol: a class-defined
/// `__getattribute__` runs first, and an attribute the default lookup cannot
/// find falls back to a class-defined `__getattr__`. `object`'s own slots are
/// the default implementations, so they never re-enter the hooks.
pub(crate) fn getattr(obj: i64, name: *const u8, name_len: usize) -> i64 {
    let Some(attr) = decode_name(name, name_len) else {
        return attribute_error(obj, "");
    };
    if let Some(class) = value::instance_class_value(obj) {
        if let Some(entry) = instance_attribute_hook(class, "__getattribute__") {
            let name_value = value::str_alloc(attr);
            let roots = crate::heap::root_values(&[name_value]);
            let result =
                call_bound_entry(obj, class, entry, "__getattribute__", &[name_value], &[]);
            crate::heap::release_roots(roots);
            return result;
        }
    }
    let result = getattr_named(obj, &attr);
    if !exc::pending() || exc::pending_tag() != ATTRIBUTE_ERROR as i64 {
        return result;
    }
    let Some(class) = value::instance_class_value(obj) else {
        return result;
    };
    let Some(entry) = instance_attribute_hook(class, "__getattr__") else {
        return result;
    };
    exc::clear();
    let name_value = value::str_alloc(attr);
    let roots = crate::heap::root_values(&[name_value]);
    let result = call_bound_entry(obj, class, entry, "__getattr__", &[name_value], &[]);
    crate::heap::release_roots(roots);
    result
}

/// Class entry of a user-defined attribute-protocol hook (`__getattribute__`,
/// `__getattr__`, `__setattr__`, `__delattr__`).
///
/// `object`'s entry is the default implementation and is skipped, as are
/// properties and plain class attributes: only methods are protocol slots.
fn instance_attribute_hook(class: i64, name: &str) -> Option<value::ClassEntry> {
    if value::class_lookup_owner(class, name).is_some_and(value::is_object_class) {
        return None;
    }
    match value::class_lookup(class, name)? {
        entry @ value::ClassEntry::Method(
            MethodKind::Normal | MethodKind::Classmethod | MethodKind::Staticmethod,
            _,
        ) => Some(entry),
        _ => None,
    }
}

/// `object.__getattribute__(self, name)`: the default lookup, ignoring any
/// class-defined `__getattribute__` override (CPython's slot calls the base
/// implementation directly).
pub(crate) extern "C" fn object_getattribute_entry(argv: *const i64) -> i64 {
    // SAFETY: `value::object_native_class` registers this wrapper with arity 2.
    let args = unsafe { std::slice::from_raw_parts(argv, 2) };
    let Some(attr) = value::as_str(args[1]) else {
        return type_error(format!(
            "attribute name must be string, not '{}'",
            value::type_name(args[1])
        ));
    };
    if value::instance_class_value(args[0]).is_none() {
        return type_error(format!(
            "descriptor '__getattribute__' for 'object' objects doesn't apply to a '{}' object",
            value::type_name(args[0])
        ));
    }
    let attr = attr.to_string();
    getattr_named(args[0], &attr)
}

/// `object.__setattr__(self, name, value)`: the default assignment, bypassing
/// any class-defined `__setattr__` override.
pub(crate) extern "C" fn object_setattr_entry(argv: *const i64) -> i64 {
    // SAFETY: `value::object_native_class` registers this wrapper with arity 3.
    let args = unsafe { std::slice::from_raw_parts(argv, 3) };
    let Some(attr) = value::as_str(args[1]) else {
        return type_error(format!(
            "attribute name must be string, not '{}'",
            value::type_name(args[1])
        ));
    };
    let attr = attr.to_string();
    if value::as_class(args[0]).is_some() {
        return type_error("can't apply this __setattr__ to type object".to_string());
    }
    if value::instance_class_value(args[0]).is_none() {
        return type_error(format!(
            "descriptor '__setattr__' requires a 'object' object but received a '{}'",
            value::type_name(args[0])
        ));
    }
    setattr_named(args[0], &attr, args[2])
}

/// `object.__delattr__(self, name)`: the default deletion, bypassing any
/// class-defined `__delattr__` override.
pub(crate) extern "C" fn object_delattr_entry(argv: *const i64) -> i64 {
    // SAFETY: `value::object_native_class` registers this wrapper with arity 2.
    let args = unsafe { std::slice::from_raw_parts(argv, 2) };
    let Some(attr) = value::as_str(args[1]) else {
        return type_error(format!(
            "attribute name must be string, not '{}'",
            value::type_name(args[1])
        ));
    };
    let attr = attr.to_string();
    if value::as_class(args[0]).is_some() {
        return type_error("can't apply this __delattr__ to type object".to_string());
    }
    if value::instance_class_value(args[0]).is_none() {
        return type_error(format!(
            "descriptor '__delattr__' requires a 'object' object but received a '{}'",
            value::type_name(args[0])
        ));
    }
    delete_attr_named(args[0], &attr)
}

// ---------------------------------------------------------------------------
// Default reducing protocol (`object.__reduce__`, `__reduce_ex__`, ...)
// ---------------------------------------------------------------------------

/// Reads `name` and reports a missing attribute as `None`, clearing the
/// pending `AttributeError`. Every other failure stays pending for the caller.
fn optional_attribute(obj: i64, name: &str) -> Option<i64> {
    let attribute = getattr(obj, name.as_ptr(), name.len());
    if exc::pending() {
        if exc::pending_tag() == ATTRIBUTE_ERROR as i64 {
            exc::clear();
        }
        return None;
    }
    Some(attribute)
}

/// Calls a zero-argument reduction hook.
fn call_reduction_hook(hook: i64) -> i64 {
    builtins::call(hook, 0, std::ptr::null())
}

/// Calls a user-overridden `__getstate__`, if any.
///
/// Resolving the hook through the class (rather than always taking the
/// attribute) distinguishes a real override from `object`'s cached default,
/// which must answer through [`object_getstate_entry`] so `__slots__` state
/// and classes that do not record `object` in their linearization both work.
fn user_getstate_override(obj: i64) -> Option<i64> {
    let default = class_reduce_function(value::object_class(), "__getstate__")?;
    let class = value::type_class(obj);
    if class_reduce_function(class, "__getstate__")? == default {
        return None;
    }
    let hook = optional_attribute(obj, "__getstate__")?;
    Some(call_reduction_hook(hook))
}

/// The state CPython's default `__reduce__` stores: the value of the user's
/// `__getstate__` (the native default returns the instance dictionary and any
/// `__slots__` values), with a missing hook falling back to `__dict__`.
fn default_reduce_state(obj: i64) -> i64 {
    if let Some(state) = user_getstate_override(obj) {
        return if exc::pending() { NONE } else { state };
    }
    if exc::pending() {
        return NONE;
    }
    if value::instance_class_value(obj).is_some() {
        let arguments = [obj];
        return object_getstate_entry(arguments.as_ptr());
    }
    match optional_attribute(obj, "__dict__") {
        Some(dictionary) if value::as_dict(dictionary).is_some_and(|pairs| !pairs.is_empty()) => {
            dictionary
        }
        _ => NONE,
    }
}

/// Builds the `(callable, args)` constructor pair of the protocol-2 reduction
/// shape, honoring `__getnewargs_ex__`/`__getnewargs__`.
fn reduce_newobj(self_value: i64, class: i64) -> i64 {
    if let Some(hook) = optional_attribute(self_value, "__getnewargs_ex__") {
        let pair = call_reduction_hook(hook);
        if exc::pending() {
            return NONE;
        }
        let Some(items) = value::as_tuple(pair) else {
            return type_error("__getnewargs_ex__ must return a tuple".to_string());
        };
        let (Some(args), Some(keywords)) = (items.first().copied(), items.get(1).copied()) else {
            return type_error("__getnewargs_ex__ must return a 2-tuple".to_string());
        };
        if value::as_tuple(args).is_none() {
            return type_error("__getnewargs_ex__ must return a tuple of args".to_string());
        }
        if value::as_dict(keywords).is_none() {
            return type_error("__getnewargs_ex__ must return a dict of kwargs".to_string());
        }
        let newobj = value::function_new_with_flags(
            object_newobj_ex_entry as *const () as usize,
            3,
            "__newobj_ex__".to_string(),
            0,
        );
        let roots = crate::heap::root_values(&[newobj, class, args, keywords]);
        let call_args = value::tuple_new(vec![class, args, keywords]);
        crate::heap::release_roots(roots);
        return value::tuple_new(vec![newobj, call_args]);
    }
    if exc::pending() {
        return NONE;
    }
    let newobj = value::function_new_with_flags(
        object_newobj_entry as *const () as usize,
        1,
        "__newobj__".to_string(),
        value::FUNCTION_FLAG_VARARGS,
    );
    let mut call_args = vec![class];
    if let Some(hook) = optional_attribute(self_value, "__getnewargs__") {
        let args = call_reduction_hook(hook);
        if exc::pending() {
            return NONE;
        }
        let Some(items) = value::as_tuple(args) else {
            return type_error("__getnewargs__ must return a tuple".to_string());
        };
        call_args.extend_from_slice(items);
    }
    let roots = crate::heap::root_values(&call_args);
    let args = value::tuple_new(call_args);
    crate::heap::release_roots(roots);
    value::tuple_new(vec![newobj, args])
}

/// Iterates the contents of a list/dict subclass for the reduction tuple.
fn reduce_container_iterator(self_value: i64) -> i64 {
    if value::as_list(self_value).is_some() {
        return value::iter_new(self_value);
    }
    // A `dict` subclass keeps its contents in the reserved native mapping
    // storage rather than as a plain `dict` value; `mapping_pairs` resolves
    // both spellings.
    if let Some(pairs) = value::mapping_pairs(self_value) {
        let pair_source: Vec<i64> = pairs.iter().flat_map(|(key, item)| [*key, *item]).collect();
        let roots = crate::heap::root_values(&pair_source);
        let items: Vec<i64> = pairs
            .iter()
            .map(|(key, item)| value::tuple_new(vec![*key, *item]))
            .collect();
        let items_root = crate::heap::root_values(&items);
        let list = value::list_new(items);
        let list_root = crate::heap::root_values(std::slice::from_ref(&list));
        let iterator = value::iter_new(list);
        crate::heap::release_roots(list_root);
        crate::heap::release_roots(items_root);
        crate::heap::release_roots(roots);
        return iterator;
    }
    NONE
}

/// CPython's default reduction: protocol 0/1 returns the
/// `(reconstructor, (cls, base, None), state)` form, protocol 2+ the
/// `(__newobj__, (cls, ...), state, listiter, dictiter)` form.
fn default_reduce(obj: i64, protocol: i64) -> i64 {
    let class = value::type_class(obj);
    let state = default_reduce_state(obj);
    if exc::pending() {
        return NONE;
    }
    if protocol < 2 {
        let reconstructor = value::function_new(
            object_reconstructor_entry as *const () as usize,
            3,
            "__reconstructor__".to_string(),
        );
        let roots = crate::heap::root_values(&[reconstructor, class, state]);
        let args = value::tuple_new(vec![class, value::object_class(), NONE]);
        let result = value::tuple_new(vec![reconstructor, args, state]);
        crate::heap::release_roots(roots);
        return result;
    }
    let pair = reduce_newobj(obj, class);
    if exc::pending() {
        return NONE;
    }
    let Some(items) = value::as_tuple(pair) else {
        return NONE;
    };
    let (Some(newobj), Some(args)) = (items.first().copied(), items.get(1).copied()) else {
        return NONE;
    };
    let roots = crate::heap::root_values(&[newobj, args, state]);
    // A native container subclass keeps its contents in a reserved payload,
    // so look through it before deciding which item iterators to emit.
    let container = value::container_payload(obj).unwrap_or(obj);
    let listiter = if value::as_list(container).is_some() {
        value::iter_new(obj)
    } else {
        NONE
    };
    let list_root = crate::heap::root_values(std::slice::from_ref(&listiter));
    let dictiter = if value::mapping_pairs(obj).is_some() {
        reduce_container_iterator(obj)
    } else {
        NONE
    };
    let roots2 = crate::heap::root_values(&[listiter, dictiter]);
    let result = value::tuple_new(vec![newobj, args, state, listiter, dictiter]);
    crate::heap::release_roots(roots2);
    crate::heap::release_roots(list_root);
    crate::heap::release_roots(roots);
    result
}

/// `object.__new__(cls)`: an uninitialized instance of `cls`, enforcing
/// CPython's excess-argument rules against the type's `__new__`/`__init__`.
pub(crate) extern "C" fn object_new_entry(argv: *const i64) -> i64 {
    // SAFETY: a varargs wrapper always receives the tagged argument count in
    // its first slot.
    let count = value::as_integer(unsafe { *argv }).unwrap_or(0);
    if count < 1 {
        return type_error("object.__new__(): not enough arguments".to_string());
    }
    // SAFETY: `count >= 1`, so one argument follows the count slot.
    let cls = unsafe { *argv.add(1) };
    let Some(class) = value::as_class(cls)
        .map(|_| cls)
        .or_else(|| value::builtin_type_class(cls))
    else {
        return type_error(format!(
            "object.__new__(X): X is not a type object ({})",
            value::type_name(cls)
        ));
    };
    if count > 1 {
        if value::class_has_custom_new(class) {
            return type_error(
                "object.__new__() takes exactly one argument (the type to instantiate)".to_string(),
            );
        }
        if !value::class_has_custom_init(class) {
            return type_error(format!(
                "{}() takes no arguments",
                value::class_display_name(class).unwrap_or("object")
            ));
        }
    }
    value::instance_new(class)
}

/// `object.__init__(self, *args)`: CPython's default initialiser.
///
/// Extra arguments are tolerated when the instance's type overrides
/// `object.__new__` (the allocator consumed them) and does not override
/// `object.__init__` — the shape of `enum`'s member classes. Otherwise CPython
/// reports the exactly-one-argument diagnostic, which a plain class statement
/// sees through the class-call fast path as `C() takes no arguments`.
pub(crate) extern "C" fn object_init_entry(argv: *const i64) -> i64 {
    // SAFETY: a varargs wrapper always receives the tagged argument count in
    // its first slot.
    let count = value::as_integer(unsafe { *argv }).unwrap_or(0);
    if count < 1 {
        return type_error(
            "object.__init__() takes exactly one argument (the instance to initialize)".to_string(),
        );
    }
    // SAFETY: `count >= 1`, so one argument follows the count slot.
    let instance = unsafe { *argv.add(1) };
    if count == 1 {
        return NONE;
    }
    let class = value::type_class(instance);
    if value::as_class(class).is_some()
        && value::class_has_custom_new(class)
        && !value::class_has_custom_init(class)
    {
        return NONE;
    }
    // CPython's `object_init` reports the `object.__init__` wording when the
    // type overrides `tp_init` (an explicit `super().__init__(*args)` call
    // from its own `__init__`), and the class-name diagnostic otherwise.
    if value::class_has_custom_init(class) {
        return type_error(
            "object.__init__() takes exactly one argument (the instance to initialize)".to_string(),
        );
    }
    // CPython's `object_init` for a type that overrides neither slot: the
    // class-name spelling names the inherited `__init__` slot.
    let name = value::class_display_name(class).unwrap_or("object");
    type_error(format!(
        "{name}.__init__() takes exactly one argument (the instance to initialize)"
    ))
}

/// `object.__reduce__()` (protocol 0 reconstruction form).
pub(crate) extern "C" fn object_reduce_entry(argv: *const i64) -> i64 {
    // SAFETY: the slot is registered with arity 1.
    let receiver = unsafe { *argv };
    default_reduce(receiver, 0)
}

/// The function a class resolves `name` to, honoring a runtime class
/// assignment (`Class.__reduce__ = f`) as well as a method.
fn class_reduce_function(class: i64, name: &str) -> Option<i64> {
    match value::class_lookup(class, name)? {
        value::ClassEntry::Method(_, function) => Some(function),
        // A runtime class assignment stores a plain attribute; a function is
        // bound by attribute lookup, and a non-callable override still has to
        // be reported by the call, exactly like CPython.
        value::ClassEntry::Attr(item) => Some(item),
    }
}

/// Calls a user-overridden `__reduce__`, if the receiver's class resolves the
/// name to anything but `object`'s cached default.
///
/// CPython's `object.__reduce_ex__` dispatches through `self.__reduce__()`
/// when the type overrides it, and falls back to the protocol-specific default
/// reduction otherwise.
fn user_reduce_override(receiver: i64) -> Option<i64> {
    let default = class_reduce_function(value::object_class(), "__reduce__")?;
    let class = value::type_class(receiver);
    if class_reduce_function(class, "__reduce__")? == default {
        return None;
    }
    let hook = optional_attribute(receiver, "__reduce__")?;
    Some(call_reduction_hook(hook))
}

/// `object.__reduce_ex__(protocol=0)`.
pub(crate) extern "C" fn object_reduce_ex_entry(argv: *const i64) -> i64 {
    // SAFETY: a varargs wrapper receives the tagged count first.
    let count = value::as_integer(unsafe { *argv }).unwrap_or(0);
    if count < 1 {
        return type_error("__reduce_ex__() missing required argument".to_string());
    }
    // SAFETY: `count >= 1`, so the receiver follows the count slot.
    let receiver = unsafe { *argv.add(1) };
    let protocol = if count >= 2 {
        value::as_integer(unsafe { *argv.add(2) }).unwrap_or(0)
    } else {
        0
    };
    if let Some(result) = user_reduce_override(receiver) {
        return result;
    }
    default_reduce(receiver, protocol)
}

/// The attribute name a raw `__slots__` entry is stored under, applying
/// CPython's private-name mangling (`copyreg._slotnames`).
fn slot_attribute_name(class: &str, slot: &str) -> String {
    if slot.starts_with("__") && !slot.ends_with("__") {
        let stripped = class.trim_start_matches('_');
        if !stripped.is_empty() {
            return format!("_{stripped}{slot}");
        }
    }
    slot.to_string()
}

/// `object.__getstate__()`.
///
/// CPython 3.14's default state is the non-empty instance dictionary, or a
/// `(dictionary_or_None, slots_dict_or_None)` tuple when the class (or an
/// ancestor) declares `__slots__` with a value set. Slot names follow
/// `copyreg._slotnames`: every class in the MRO contributes its declarations,
/// `__dict__`/`__weakref__` are skipped, and private names are mangled.
pub(crate) extern "C" fn object_getstate_entry(argv: *const i64) -> i64 {
    // SAFETY: the slot is registered with arity 1.
    let receiver = unsafe { *argv };
    let Some(class) = value::instance_class_value(receiver) else {
        return NONE;
    };
    // Slot names come from every class in the MRO, mangled like
    // `copyreg._slotnames`.
    let mut slot_names: Vec<String> = Vec::new();
    for ancestor in value::class_mro(class) {
        let Some(class_state) = value::as_class(ancestor) else {
            continue;
        };
        for raw in &class_state.slots {
            if raw == "__dict__" || raw == "__weakref__" {
                continue;
            }
            let name = slot_attribute_name(&class_state.name, raw);
            if !slot_names.iter().any(|existing| existing == &name) {
                slot_names.push(name);
            }
        }
    }
    // Hydro stores slot values in the same attribute table as instance
    // dictionary entries, so a slots-only class must not be materialised as a
    // live `__dict__` (CPython has no instance dictionary there), and a class
    // with both must report the slot values only in the slots mapping.
    let dictionary = if class_has_instance_dict(class) {
        value::instance_dict(receiver).and_then(|dictionary| {
            let pairs = value::as_dict(dictionary)?;
            if slot_names.is_empty() {
                return (!pairs.is_empty()).then_some(dictionary);
            }
            let visible: Vec<(i64, i64)> = pairs
                .iter()
                .filter(|(key, _)| {
                    let name = value::as_str(*key);
                    !slot_names.iter().any(|slot| name == Some(slot.as_str()))
                })
                .copied()
                .collect();
            if visible.is_empty() {
                None
            } else {
                Some(value::dict_new(visible))
            }
        })
    } else {
        None
    };
    let state = dictionary.unwrap_or(NONE);
    // Keep the receiver and the materialised state alive while the slot names
    // (and their freshly allocated keys) are built.
    let mark = crate::heap::root_values(&[receiver, state]);
    let mut slots: Vec<(i64, i64)> = Vec::new();
    for name in slot_names {
        let Some(slot_value) = value::instance_attr(receiver, &name) else {
            continue;
        };
        let key = value::str_alloc(name);
        // The pair vector is native memory; root the key before the next
        // allocation.
        crate::heap::root_values(std::slice::from_ref(&key));
        slots.push((key, slot_value));
    }
    if slots.is_empty() {
        crate::heap::release_roots(mark);
        return state;
    }
    let slot_dict = value::dict_new(slots);
    let result = value::tuple_new(vec![state, slot_dict]);
    crate::heap::release_roots(mark);
    result
}

/// `object.__subclasshook__(subclass)`: the structural default that leaves the
/// decision to the ABC registry (`NotImplemented`).
pub(crate) extern "C" fn object_subclasshook_entry(_argv: *const i64) -> i64 {
    value::NOT_IMPLEMENTED
}

/// `copyreg.__newobj__(cls, *args)`: `cls.__new__(cls, *args)`.
pub(crate) extern "C" fn object_newobj_entry(argv: *const i64) -> i64 {
    // SAFETY: a varargs wrapper receives the tagged count first.
    let count = value::as_integer(unsafe { *argv }).unwrap_or(0);
    if count < 1 {
        return type_error("__newobj__() missing required arguments".to_string());
    }
    // SAFETY: `count >= 1`, so `cls` follows the count slot.
    let cls = unsafe { *argv.add(1) };
    let rest = if count > 1 {
        let rest_len = usize::try_from(count - 1).unwrap_or(0);
        unsafe { std::slice::from_raw_parts(argv.add(2), rest_len) }
    } else {
        &[]
    };
    let new = getattr(cls, b"__new__".as_ptr(), 7);
    if exc::pending() {
        return NONE;
    }
    let mut call_args = Vec::with_capacity(rest.len() + 1);
    call_args.push(cls);
    call_args.extend_from_slice(rest);
    let roots = crate::heap::root_values(&call_args);
    let result = builtins::call(new, call_args.len(), call_args.as_ptr());
    crate::heap::release_roots(roots);
    result
}

/// `copyreg.__newobj_ex__(cls, args, kwargs)`: `cls.__new__(cls, *args, **kwargs)`.
pub(crate) extern "C" fn object_newobj_ex_entry(argv: *const i64) -> i64 {
    // SAFETY: the slot is registered with arity 3.
    let args = unsafe { std::slice::from_raw_parts(argv, 3) };
    let (cls, positionals, keywords) = (args[0], args[1], args[2]);
    let new = getattr(cls, b"__new__".as_ptr(), 7);
    if exc::pending() {
        return NONE;
    }
    let rest: Vec<i64> = value::as_tuple(positionals)
        .map(|items| items.to_vec())
        .unwrap_or_default();
    let pairs: Vec<(i64, i64)> = value::as_dict(keywords)
        .map(|items| items.to_vec())
        .unwrap_or_default();
    let mut call_args = Vec::with_capacity(rest.len() + 1);
    call_args.push(cls);
    call_args.extend_from_slice(&rest);
    let mut kw_source = Vec::with_capacity(pairs.len() * 2);
    for (key, item) in pairs {
        kw_source.push(key);
        kw_source.push(item);
    }
    let roots = crate::heap::root_values(&call_args);
    let kw_roots = crate::heap::root_values(&kw_source);
    let result = if kw_source.is_empty() {
        builtins::call(new, call_args.len(), call_args.as_ptr())
    } else {
        builtins::call_kw(
            new,
            call_args.len(),
            call_args.as_ptr(),
            kw_source.len() / 2,
            kw_source.as_ptr(),
        )
    };
    crate::heap::release_roots(kw_roots);
    crate::heap::release_roots(roots);
    result
}

/// Protocol-0 reconstructor: `(cls, base, state)` → an instance built through
/// `base.__new__`/`__init__`, or the plain object allocator.
pub(crate) extern "C" fn object_reconstructor_entry(argv: *const i64) -> i64 {
    // SAFETY: the slot is registered with arity 3.
    let args = unsafe { std::slice::from_raw_parts(argv, 3) };
    let (cls, base, state) = (args[0], args[1], args[2]);
    let Some(class) = value::as_class(cls).map(|_| cls) else {
        return type_error("__reconstructor__ first argument must be a type".to_string());
    };
    if base == value::object_class() || base == NONE {
        return value::instance_new(class);
    }
    let new = getattr(base, b"__new__".as_ptr(), 7);
    if exc::pending() {
        return NONE;
    }
    let call_args = [cls, state];
    let instance = builtins::call(new, call_args.len(), call_args.as_ptr());
    if exc::pending() {
        return instance;
    }
    instance
}

/// `type([...]).copy(value)`: the unbound `copy` slot of a builtin container
/// class, which `copy.copy` calls as `cls.copy(x)`. A tuple copies to itself;
/// the mutable containers run their ordinary value-level `copy` method.
pub(crate) extern "C" fn container_copy_entry(argv: *const i64) -> i64 {
    // SAFETY: `value::container_native_class` registers this wrapper with arity 1.
    let target = unsafe { *argv };
    if value::as_tuple(target).is_some() {
        return target;
    }
    call(target, b"copy".as_ptr(), "copy".len(), 0, std::ptr::null())
}

/// `function.__globals__` for a Python function value.
///
/// CPython stores a pointer to the defining module's live namespace dict on
/// every function object. Hydro function values keep no such pointer, so the
/// owner is recovered from the runtime global store: the module whose global
/// bindings (or whose class namespaces) hold this exact value. The result is
/// `modules::module_dict`, the same live mapping `module.__dict__`/`globals()`
/// return, so `module.__dict__ is f.__globals__` holds for module-level
/// functions and writes through the mapping are visible to later reads.
///
/// `None` reports the callable kinds CPython gives no `__globals__` slot
/// (native functions, builtins, `functools.partial` and operator helpers), or
/// a Python function whose defining module is not reachable from any loaded
/// namespace (a function local to another function); the attribute path turns
/// the latter into an empty namespace.
pub(crate) fn function_globals(function: i64) -> Option<i64> {
    let func = value::as_function(function)?;
    // `types.FunctionType(code, globals)` records an explicit namespace that
    // may differ from the code's defining module.
    if let Some(globals) = value::function_runtime_globals(function) {
        return Some(globals);
    }
    // A function compiled by the runtime `exec` evaluator carries its globals
    // in a hidden signature slot; that mapping can be a plain dict that is not
    // any module's namespace.
    if matches!(&func.body, value::FunctionBody::Wrapper { .. }) {
        if let Some(globals) = value::function_hidden_globals(function) {
            return Some(globals);
        }
    }
    match &func.body {
        // `exec`-compiled functions own the mappings they resolve against.
        value::FunctionBody::Exec { globals, .. } => Some(*globals),
        value::FunctionBody::Wrapper { .. } | value::FunctionBody::Host { .. } => {
            let module = function_owner_module(function)?;
            Some(modules::module_dict(&module))
        }
        // A bound method proxies the underlying function in CPython.
        value::FunctionBody::BoundMethod {
            receiver, method, ..
        } => {
            let inner = bound_method_function(*receiver, method)?;
            function_globals(inner)
        }
        _ => None,
    }
}

/// Best-effort defining module of a Python function whose namespace is not
/// reachable through a module/class binding (a function local to another
/// function).
///
/// An assigned `__module__` wins; a single loaded user module is unambiguous;
/// otherwise the innermost running frame's module is the closest observable
/// owner. The compatibility harness runs user programs as `__main__`, which is
/// also the final fallback.
fn function_local_module(function: i64) -> String {
    if let Some(module) = value::function_module(function).and_then(value::as_str) {
        return module.to_string();
    }
    let modules = crate::core::globals::module_names();
    if modules.len() == 1 {
        return modules[0].clone();
    }
    crate::exc::frame_module_at(0).unwrap_or_else(|| "__main__".to_string())
}

/// `function.__globals__` for attribute access: [`function_globals`], falling
/// back to the live `globals()` namespace of the function's module for a
/// Python function whose binding is not reachable (a function local to
/// another function). `None` preserves CPython's `AttributeError` for
/// callables that never carry the slot.
pub(crate) fn function_globals_or_empty(function: i64) -> Option<i64> {
    match function_globals(function) {
        Some(namespace) => Some(namespace),
        None if is_python_function(function) => {
            // A function value with no reachable owner (a test-created or
            // detached wrapper) reports an empty namespace; inventing a
            // module view would leak unrelated names into `__globals__`.
            let _ = function_local_module(function);
            Some(value::dict_new(Vec::new()))
        }
        None => None,
    }
}

/// CPython always exposes `function.__builtins__` as a mapping: a module bound
/// through `globals()["__builtins__"]` is replaced by its namespace dict, and a
/// missing binding reports the interpreter's `builtins` dict.
fn builtins_mapping(value_to_map: i64) -> Option<i64> {
    if value::as_dict(value_to_map).is_some() {
        return Some(value_to_map);
    }
    let module = value::as_module(value_to_map)?;
    Some(modules::module_dict(module.name()))
}

/// The `__builtins__` mapping a function resolves against (used when a code
/// object is materialised, so `FunctionType(code, globals)` can inherit it).
pub(crate) fn function_builtins_of(function: i64) -> i64 {
    function_builtins_value(function)
}

/// `function.__builtins__`: the builtins binding visible to the function's
/// globals, or the interpreter's `builtins` namespace for a module that
/// carries no explicit binding.
fn function_builtins_value(function: i64) -> i64 {
    if let Some(builtins) = value::function_runtime_builtins(function) {
        return builtins;
    }
    if let Some(namespace) = function_globals_or_empty(function) {
        if let Some(builtins) = value::as_dict(namespace)
            .and_then(|pairs| {
                pairs.iter().find_map(|(key, item)| {
                    (value::as_str(*key) == Some("__builtins__")).then_some(*item)
                })
            })
            .and_then(builtins_mapping)
        {
            return builtins;
        }
    }
    if let Some(module) = function_owner_module(function) {
        if let Some(builtins) =
            crate::core::globals::lookup(&module, "__builtins__").and_then(builtins_mapping)
        {
            return builtins;
        }
    }
    modules::module_dict("builtins")
}

/// Whether `function` is a Python-level function (`def`, interpreter body or
/// runtime-compiled `exec` body), the kinds CPython gives a `__globals__`.
fn is_python_function(function: i64) -> bool {
    value::as_function(function).is_some_and(|function| {
        if let value::FunctionBody::BoundMethod {
            receiver, method, ..
        } = &function.body
        {
            return bound_method_function(*receiver, method).is_some_and(is_python_function);
        }
        matches!(
            &function.body,
            value::FunctionBody::Wrapper { .. }
                | value::FunctionBody::Host { .. }
                | value::FunctionBody::Exec { .. }
        )
    })
}

/// Argument Clinic `__text_signature__` for a native callable, when the
/// runtime knows one.
///
/// `inspect.signature` parses this string before it falls back to the
/// synthesized `__code__` shape, so the `operator` factories (and the getter
/// objects they return) report CPython's signatures. Other native callables
/// have no text signature and keep raising `AttributeError`, like builtins
/// without one.
pub(crate) fn function_text_signature(function: i64) -> Option<&'static str> {
    let function = value::as_function(function)?;
    match &function.body {
        value::FunctionBody::Native {
            module: "operator" | "_operator",
            name,
        } => crate::modules::operator::text_signature(name),
        value::FunctionBody::AttributeGetter { .. }
        | value::FunctionBody::ItemGetter { .. }
        | value::FunctionBody::MethodCaller { .. } => Some("(obj, /)"),
        _ => None,
    }
}

/// Name of the loaded module that defines `function`, when discoverable.
///
/// An assigned `__module__` wins; otherwise the runtime global store is
/// searched for a binding of this exact function value, first among module
/// globals and then among the namespaces of classes those modules define.
pub(crate) fn function_owner_module(function: i64) -> Option<String> {
    value::as_function(function)?;
    if let Some(module) = value::function_module(function) {
        if let Some(name) = value::as_str(module) {
            return Some(name.to_string());
        }
    }
    let modules = crate::core::globals::module_names();
    for module in &modules {
        let owned = crate::core::globals::entries(module)
            .into_iter()
            .any(|(_, binding)| binding == function);
        if owned {
            return Some(module.clone());
        }
    }
    // Methods live in a class namespace, not in module globals; the class
    // records the module it was defined in.
    for module in &modules {
        for (_, binding) in crate::core::globals::entries(module) {
            if value::as_class(binding).is_none() {
                continue;
            }
            if let Some(class) = class_defining_function(binding, function, &mut Vec::new()) {
                if let Some(name) = class_module_name(class) {
                    return Some(name);
                }
                return Some(module.clone());
            }
        }
    }
    None
}

/// `f.__module__` for function values.
///
/// An assigned slot wins and keeps whatever object the program stored, exactly
/// like CPython's writable slot; native bodies carry their defining module
/// ([`value::function_module`]). Builtins report `builtins`. Compiled wrappers
/// and interpreter bodies recover their owner from the runtime global store; a
/// function not reachable from any module namespace (a nested function, or a
/// decorator still running while its class body is being built) belongs to the
/// entry unit and reports `__main__`.
fn function_module_name(function: i64) -> Option<i64> {
    if let Some(module) = value::function_module(function) {
        return Some(module);
    }
    let func = value::as_function(function)?;
    let name = match &func.body {
        value::FunctionBody::Builtin(_) => "builtins".to_string(),
        value::FunctionBody::Wrapper { .. }
        | value::FunctionBody::Host { .. }
        | value::FunctionBody::Exec { .. } => {
            function_owner_module(function).unwrap_or_else(|| "__main__".to_string())
        }
        _ => return None,
    };
    Some(value::str_alloc(name))
}

/// `Cls.__module__` when the class namespace stores one.
fn class_module_name(class: i64) -> Option<String> {
    match value::class_own_lookup(class, "__module__")? {
        value::ClassEntry::Attr(module) => value::as_str(module).map(str::to_string),
        value::ClassEntry::Method(..) => None,
    }
}

/// The class whose namespace holds `function`, searching nested classes.
///
/// `visited` breaks cycles from a class that reaches itself through an
/// attribute; classes carry no parent back-edges otherwise.
fn class_defining_function(class: i64, function: i64, visited: &mut Vec<i64>) -> Option<i64> {
    if visited.contains(&class) {
        return None;
    }
    visited.push(class);
    let namespace = value::class_namespace(class);
    if namespace.iter().any(|(_, item)| *item == function) {
        return Some(class);
    }
    for (_, item) in &namespace {
        if value::as_class(*item).is_some() {
            if let Some(found) = class_defining_function(*item, function, visited) {
                return Some(found);
            }
        }
    }
    None
}

/// `function.__doc__`, including CPython's delegation through a bound method
/// to its underlying function (`obj.method.__doc__ is type(obj).method.__doc__`).
/// Builtin type spellings keep their synthesized `"<name> built-in type"` doc.
fn function_doc_attribute(obj: i64) -> i64 {
    let doc = value::function_doc(obj);
    if doc != NONE {
        return doc;
    }
    if let Some(function) = value::as_function(obj) {
        if let value::FunctionBody::BoundMethod {
            receiver, method, ..
        } = &function.body
        {
            if let Some(inner) = bound_method_function(*receiver, method) {
                let inner_doc = value::function_doc(inner);
                if inner_doc != NONE {
                    return inner_doc;
                }
            }
        }
    }
    match value::builtin_type_name(obj) {
        Some(name) => value::str_alloc(format!("{name} built-in type")),
        None => NONE,
    }
}

/// Whether `function` is a Python-level function with the CPython
/// `__defaults__`/`__kwdefaults__` slots (not a native callable, builtin or
/// `functools.partial`).
fn python_function_with_defaults(function: i64) -> bool {
    let Some(func) = value::as_function(function) else {
        return false;
    };
    matches!(
        &func.body,
        value::FunctionBody::Host { .. }
            | value::FunctionBody::Wrapper { .. }
            | value::FunctionBody::Exec { .. }
    )
}

/// `function.__defaults__`: the trailing positional literal defaults.
///
/// An assignment made through the function's writable attribute surface wins;
/// otherwise the tuple is derived from the attached signature (positional-only
/// and positional-or-keyword slots), like CPython's function object.
fn function_defaults(function: i64) -> i64 {
    if let Some(assigned) = value::function_attribute(function, "__defaults__") {
        return assigned;
    }
    if !python_function_with_defaults(function) {
        return attribute_error(function, "__defaults__");
    }
    let positional: Vec<&value::ParamMeta> = value::function_signature(function)
        .iter()
        .filter(|param| {
            !param.name.starts_with('\0')
                && matches!(param.kind, ParamKind::PosOnly | ParamKind::Positional)
        })
        .collect();
    // CPython stores only the trailing run of defaults.
    let start = positional
        .iter()
        .rposition(|param| param.default.is_none())
        .map(|index| index + 1)
        .unwrap_or(0);
    if start >= positional.len() {
        return NONE;
    }
    let defaults: Vec<i64> = positional[start..]
        .iter()
        .filter_map(|param| param.default)
        .collect();
    if defaults.is_empty() {
        NONE
    } else {
        value::tuple_new(defaults)
    }
}

/// `function.__kwdefaults__`: the assigned dictionary (or `None`) when the
/// program wrote the slot, otherwise the signature's keyword-only literal
/// defaults.
fn function_kwdefaults(function: i64) -> i64 {
    if let Some(assigned) = value::function_kwdefaults_slot(function) {
        return assigned;
    }
    if !python_function_with_defaults(function) {
        // Non-Python callables keep whatever the generic attribute surface
        // stored in their `__dict__`; native functions have none, so they
        // report the attribute error.
        if let Some(assigned) = value::function_attribute(function, "__kwdefaults__") {
            return assigned;
        }
        return attribute_error(function, "__kwdefaults__");
    }
    let defaults: Vec<(String, i64)> = value::function_signature(function)
        .iter()
        .filter(|param| !param.name.starts_with('\0') && param.kind == ParamKind::KwOnly)
        .filter_map(|param| param.default.map(|default| (param.name.clone(), default)))
        .collect();
    if defaults.is_empty() {
        return NONE;
    }
    let dict = value::dict_new(Vec::new());
    let root = crate::heap::root_values(std::slice::from_ref(&dict));
    for (name, default) in defaults {
        let key = value::str_alloc(name);
        let entry_root = crate::heap::root_values(&[key, default]);
        container::dict_set(dict, key, default);
        crate::heap::release_roots(entry_root);
    }
    crate::heap::release_roots(root);
    dict
}
/// Whether `obj` is an instance carrying a builtin-container payload, so its
/// own attribute table answers reads rather than the plain container shortcut.
///
/// The exact native `frozenset` is carried as an instance too, but it has no
/// instance dictionary and keeps the plain collection's surface.
fn has_instance_container_payload(obj: i64) -> bool {
    value::container_payload(obj).is_some() && !value::is_exact_frozenset(obj)
}

/// Native container type whose method surface an instance inherits through its
/// builtin-container payload (`class L(list)` -> `"list"`).
fn container_subclass_type_name(obj: i64) -> Option<&'static str> {
    value::container_payload(obj)?;
    if value::is_frozen_set(obj) {
        Some("frozenset")
    } else if value::as_list(obj).is_some() {
        Some("list")
    } else if value::as_tuple(obj).is_some() {
        Some("tuple")
    } else if value::as_set(obj).is_some() {
        Some("set")
    } else {
        None
    }
}

/// Runs an inherited native container method against the receiver, whose
/// payload supplies the real container (`list.append`, `set.add`, ...).
fn container_method(type_name: &str, receiver: i64, method: &str, args: &[i64]) -> i64 {
    match type_name {
        "list" => list_method(receiver, method, args),
        "tuple" => tuple_method(receiver, method, args),
        _ => set_method(receiver, method, args),
    }
}

/// The default attribute lookup: data descriptors, the instance dictionary,
/// class attributes and every native receiver kind.
fn getattr_named(obj: i64, attr: &str) -> i64 {
    // A subclass of a native container (`class L(list): data = []`) keeps its
    // class attributes and overrides ahead of the builtin container methods.
    if value::as_list(obj).is_some()
        || value::as_dict(obj).is_some()
        || value::as_tuple(obj).is_some()
        || value::as_set(obj).is_some()
        || value::as_str(obj).is_some()
        || value::as_bytes(obj).is_some()
    {
        if let Some(class) = value::instance_class_value(obj) {
            if let Some(entry) = value::class_lookup(class, attr) {
                // The instance dictionary wins over a non-data descriptor
                // (CPython's namedtuple fields are `_tuplegetter`s whose
                // value lives in the instance `__dict__`).
                if !is_data_descriptor(&entry) {
                    if let Some(attribute) = value::instance_attr(obj, attr) {
                        return attribute;
                    }
                }
                match entry {
                    // A class attribute may be a descriptor (`property(...)`,
                    // `classmethod(...)`, `staticmethod(...)`, or a user
                    // object with `__get__`): bind it to the instance exactly
                    // like CPython, so `StrEnum`'s `.value` does not leak the
                    // property object. Plain values stay untouched.
                    value::ClassEntry::Attr(item) => {
                        return match descriptor_get(item, obj, class) {
                            Some(resolved) => resolved,
                            None => item,
                        }
                    }
                    value::ClassEntry::Method(kind, function) => {
                        return match kind {
                            hydro_ir::MethodKind::Normal => value::partial_new(function, vec![obj]),
                            hydro_ir::MethodKind::Classmethod => {
                                value::partial_new(function, vec![class])
                            }
                            hydro_ir::MethodKind::Staticmethod => function,
                            hydro_ir::MethodKind::Property => {
                                crate::builtins::call(function, 1, &obj as *const i64)
                            }
                        };
                    }
                }
            }
        }
    }
    if attr == "__class__" && value::instance_class_value(obj).is_none() {
        // A builtin type spelling (`int`, `str`, `object`, ...) is a function
        // value in the runtime but names a real class in Python, so its type
        // is the metaclass of that class, not `function`: `int.__class__` is
        // `type` in CPython. Instances fall through to the instance branch,
        // where a class-body `__class__` attribute shadows the descriptor.
        if let Some(class) = value::builtin_type_class(obj) {
            return value::type_class(class);
        }
        return value::type_class(obj);
    }
    if let Some(attribute) = modules::extension::ext_function_getattr(obj, attr) {
        return attribute;
    }
    if value::as_ext_function(obj).is_some() {
        return attribute_error(obj, attr);
    }
    if value::as_ext_object(obj).is_some() {
        if let Some(attribute) = modules::extension::ext_object_metadata_getattr(obj, attr) {
            return attribute;
        }
        return modules::extension::ext_object_getattr(obj, attr);
    }
    // Closure cells expose `cell_contents`; an empty cell raises ValueError.
    if value::is_cell(obj) {
        if attr == "cell_contents" {
            let contents = value::cell_get(obj);
            if contents == NONE {
                return exc::raise_with_message(VALUE_ERROR, "Cell is empty");
            }
            return contents;
        }
        return attribute_error(obj, attr);
    }
    // PEP 750 template values expose `strings`, `interpolations`, `values`
    // and the interpolation fields directly.
    if let Some(attribute) = crate::core::template::getattr(obj, attr) {
        return attribute;
    }
    if let Some(fiber) = value::as_fiber(obj) {
        // Protocol methods (`send`, `throw`, `close`, `__next__`, `__iter__`,
        // `asend`, `athrow`, `aclose`, `__anext__`, `__aiter__`) are native
        // descriptors on the fiber's type in CPython, so attribute lookup must
        // find them before the data attributes below.
        if let Some(attribute) = crate::fiber::protocol_attr(obj, attr) {
            return attribute;
        }
        match fiber.kind {
            crate::fiber::FiberKind::Generator => match attr {
                "gi_running" => return value::bool_value(crate::fiber::is_running(obj)),
                // CPython 3.14: true while the generator is suspended at a
                // `yield` (started, not finished, not running).
                "gi_suspended" => {
                    return value::bool_value(fiber.started && !fiber.done && !fiber.running)
                }
                "gi_yieldfrom" => return crate::fiber::yieldfrom_value(obj),
                "gi_code" => return crate::fiber::code_value(obj),
                "gi_frame" => return crate::fiber::frame_value(obj),
                // The generator copies its creating function's name and
                // qualname; a later `f.__name__` assignment only affects
                // generators created afterwards. The values live on the
                // attached code object (see `fiber_rename`).
                "__name__" => return value::str_alloc(fiber_names(obj).0),
                "__qualname__" => return value::str_alloc(fiber_names(obj).1),
                "send" | "throw" | "close" | "__iter__" | "__next__" => {
                    return value::bound_method_new(obj, attr.to_string())
                }
                _ => {}
            },
            // A plain coroutine object mirrors the generator protocol;
            // asyncio Tasks are driven by the loop and expose the task
            // surface instead.
            crate::fiber::FiberKind::Coroutine if !fiber.owned => match attr {
                "send" | "throw" | "close" => {
                    return value::bound_method_new(obj, attr.to_string())
                }
                _ => {}
            },
            // Async generators are driven through the async iteration
            // protocol; `methods::call` implements these in
            // `async_generator_method`.
            crate::fiber::FiberKind::AsyncGenerator => match attr {
                "__aiter__" | "__anext__" | "asend" | "athrow" | "aclose" => {
                    return value::bound_method_new(obj, attr.to_string())
                }
                _ => {}
            },
            // asyncio Tasks (owned coroutines) expose the task surface.
            crate::fiber::FiberKind::Coroutine => match attr {
                "cancel" | "done" | "cancelled" | "result" | "exception" => {
                    return value::bound_method_new(obj, attr.to_string());
                }
                _ => {}
            },
        }
        if fiber.kind == crate::fiber::FiberKind::Coroutine {
            match attr {
                "__name__" | "__qualname__" => return value::str_alloc(fiber.name.clone()),
                "cr_origin" => return crate::fiber::origin_value(obj),
                "cr_running" => return value::bool_value(crate::fiber::is_running(obj)),
                "cr_code" => return crate::fiber::code_value(obj),
                "cr_frame" => return crate::fiber::frame_value(obj),
                "cr_await" => return fiber.awaiting,
                // `coro.__await__()` builds the iterator wrapper that drives
                // the coroutine through the raw `send`/`throw`/`close`
                // protocol (CPython's `coroutine_wrapper`).
                "__await__" if !fiber.owned => {
                    return value::bound_method_new(obj, attr.to_string())
                }
                _ => {}
            }
        }
        if fiber.kind == crate::fiber::FiberKind::AsyncGenerator {
            match attr {
                // CPython 3.11+: async generators carry the defining
                // function's name/qualname; the runtime keeps the function
                // name only.
                "__name__" | "__qualname__" => return value::str_alloc(fiber.name.clone()),
                "ag_running" => return value::bool_value(crate::fiber::is_running(obj)),
                "ag_frame" => return crate::fiber::frame_value(obj),
                "ag_code" => return crate::fiber::code_value(obj),
                "ag_await" => return NONE,
                _ => {}
            }
        }
    }
    if value::as_frame(obj).is_some() {
        if let Some(attribute) = exc::frame_attr(obj, attr) {
            return attribute;
        }
        return attribute_error(obj, attr);
    }
    if value::as_code(obj).is_some() {
        // `co_lines`, `co_positions` and `replace` are methods, not data
        // attributes; the other `co_*` slots come from the code state.
        if matches!(attr, "co_lines" | "co_positions" | "replace") {
            return value::bound_method_new(obj, attr.to_string());
        }
        if let Some(attribute) = exc::code_attr(obj, attr) {
            return attribute;
        }
        return attribute_error(obj, attr);
    }
    // Builtin scalar receivers expose their type-level method surface as
    // bound methods: `''.join`, `b''.join`, `(1).bit_length`, ...
    // A plain class instance never matches a builtin type spelling, so skip the
    // `type_name_of` allocation for it and fall through to the instance branch.
    if value::as_instance(obj).is_none() {
        let receiver_type = value::type_name_of(obj);
        if builtin_type_method_names(&receiver_type).is_some_and(|methods| methods.contains(&attr))
        {
            return value::bound_method_new(obj, attr.to_string());
        }
    }
    if let Some(module) = value::as_module(obj) {
        return crate::modules::module_attr(module, attr);
    }
    // Builtin scalar instances inherit their type's docstring: `'x'.__doc__`,
    // `True.__doc__`, `1.__doc__` and `None.__doc__`. User instances, classes,
    // functions, modules and built-in descriptors keep their own attribute
    // lookup below — a `classmethod`/`staticmethod`/`property` reports the
    // wrapped callable's (or accessors') `__doc__`, not the descriptor type's
    // — and any other missing name still reports `AttributeError`.
    if attr == "__doc__"
        && value::as_class(obj).is_none()
        && value::as_function(obj).is_none()
        && value::as_instance(obj).is_none()
        && value::as_descriptor(obj).is_none()
    {
        let class = value::type_class(obj);
        // Builtin scalars report their type as the cached builtin spelling (a
        // function value, not a native class), so `str.__doc__` and
        // `(1).__doc__` share the same synthesized type docstring path.
        if value::as_class(class).is_some() || value::builtin_type_name(class).is_some() {
            return getattr_named(class, "__doc__");
        }
    }
    // Function metadata: the generated code stores the bare definition name,
    // so `f.__name__`/`f.__qualname__` report it and `__doc__` stays `None`
    // until a program assigns one. `__module__` reports the defining module
    // (see [`function_module_name`]); `__annotations__` stays absent until a
    // program assigns it; every other name falls back to the function's live
    // `__dict__`.
    if let Some(function) = value::as_function(obj) {
        // `@abstractmethod` marks the function in `abc`'s side registry
        // (CPython stores the flag in the function's `__dict__`). Expose it
        // only when the decorator ran — a plain function must not report the
        // attribute, and an explicit assignment wins, exactly like CPython's
        // function `__dict__`.
        if attr == "__isabstractmethod__" && value::function_attribute(obj, attr).is_none() {
            let marked = crate::core::globals::registry_get("abc.abstract")
                .and_then(value::as_list)
                .is_some_and(|items| items.contains(&obj));
            if marked {
                return value::TRUE;
            }
        }
        // Builtin type values expose the same stable `__repr__` callable as
        // their native classes; `pprint` keys its dispatch table on
        // `dict.__repr__` and compares classes by identity.
        if attr == "__repr__" {
            if let value::FunctionBody::Builtin(builtin) = &function.body {
                if let Some(name) = builtin_repr_type_name(*builtin) {
                    return builtin_type_repr(name);
                }
            }
        }
        // Every native scalar type spelling exposes `__new__`, so
        // `str.__new__(cls, value)` (enum.py's `StrEnum.__new__`) and
        // `int.__new__(cls, value)` reach the scalar constructor.
        if attr == "__new__" {
            if let Some(name) = value::builtin_type_name(obj) {
                if matches!(name, "bool" | "int" | "float" | "str" | "bytes") {
                    return value::bound_method_new(obj, attr.to_string());
                }
            }
        }
        // The `int` builtin type value exposes its class-level methods as
        // callable attributes, like CPython's type objects.
        if matches!(
            &function.body,
            value::FunctionBody::Builtin(hydro_ir::Builtin::Int)
        ) && matches!(
            attr,
            "from_bytes" | "to_bytes" | "bit_length" | "__index__" | "__new__"
        ) {
            return value::bound_method_new(obj, attr.to_string());
        }
        // The `bytes` builtin type value exposes its classmethods the same
        // way (`bytes.fromhex('00')`).
        if matches!(
            &function.body,
            value::FunctionBody::Builtin(hydro_ir::Builtin::Bytes)
        ) && attr == "fromhex"
        {
            return value::bound_method_new(obj, attr.to_string());
        }
        // `float.fromhex('0x1p3')` is the `float` type's classmethod; `hex`
        // and `__getformat__` are the unbound descriptors CPython exposes on
        // the type (`toHex = float.hex`, `float.__getformat__("double")`).
        if matches!(
            &function.body,
            value::FunctionBody::Builtin(hydro_ir::Builtin::Float)
        ) && matches!(attr, "fromhex" | "hex" | "__getformat__")
        {
            return value::bound_method_new(obj, attr.to_string());
        }
        // The `type` metaclass exposes its C-level class operations as
        // attributes; metaclasses assign them into their own namespace
        // (`__instancecheck__ = type.__instancecheck__`). `type.__dict__` is
        // the class namespace those entries live in and `__annotations__` is
        // the builtin's own annotation mapping.
        if matches!(
            &function.body,
            value::FunctionBody::Builtin(hydro_ir::Builtin::Type)
        ) {
            match attr {
                "__dict__" => return value::type_namespace(obj),
                "__annotations__" => return value::type_annotations(),
                //  `type.__flags__` describes the metatype itself.
                "__flags__" => return ops::int_result(class_flags(value::native_type_class())),
                // `type.__setattr__`/`type.__delattr__` are the metaclass's
                // unbound slot wrappers used by `abc`/`enum` and by
                // `test_class`'s `type.__setattr__(A, name, value)`.
                "__new__" | "__call__" | "__subclasscheck__" | "__instancecheck__" | "__hash__"
                | "__repr__" | "__prepare__" | "__getattribute__" | "__setattr__"
                | "__delattr__" | "mro" => return value::bound_method_new(obj, attr.to_string()),
                _ => {}
            }
        }
        // The `dict` builtin type value exposes the native mapping surface as
        // unbound functions, like CPython's type object: `dict.__getitem__(d,
        // key)` runs the native slot and `dict.fromkeys` stays a classmethod
        // bound to the class.
        if matches!(
            &function.body,
            value::FunctionBody::Builtin(hydro_ir::Builtin::Dict)
        ) {
            if let Some(method) = value::native_dict_method(attr) {
                if attr == "fromkeys" {
                    return value::partial_new(method, vec![value::dict_class()]);
                }
                return method;
            }
        }
        // `itertools.chain.from_iterable` is a classmethod on the `chain`
        // type. Hydro exposes `chain` as a function value, so serve the one
        // documented attribute explicitly.
        if matches!(
            &function.body,
            value::FunctionBody::Native {
                module: "itertools",
                name: "chain"
            }
        ) && attr == "from_iterable"
        {
            return value::native_function_new("itertools", "chain.from_iterable", 1);
        }
        // CPython's bound-method metadata: `f.__self__` is the bound receiver
        // (the class for a classmethod, the instance for a method) and
        // `f.__func__` the underlying function. pydantic compares
        // `Cls.method.__func__` with the class attribute it wraps.
        if let value::FunctionBody::BoundMethod { receiver, .. } = &function.body {
            match attr {
                "__self__" => return *receiver,
                "__func__" => {
                    return match bound_method_function_of(obj) {
                        Some(inner) => inner,
                        None => attribute_error(obj, attr),
                    }
                }
                // CPython method objects forward every other attribute to the
                // underlying function (`m.__dict__`, `m.__defaults__`,
                // `m.__closure__`, `m.known_attr`), including the abstract
                // flag `abstractclassmethod` reads. A class namespace can
                // itself hold this same bound method; never re-enter the
                // identical lookup.
                _ => {
                    if let Some(inner) = bound_method_function_of(obj) {
                        if inner != obj {
                            return getattr_named(inner, attr);
                        }
                    }
                }
            }
        }
        if let value::FunctionBody::Partial {
            function: target,
            args,
            keywords,
        } = &function.body
        {
            // CPython's `functools.partial` exposes the wrapped callable, the
            // bound positional arguments and the bound keywords.
            match attr {
                "func" => return *target,
                "args" => return value::tuple_new(args.clone()),
                // A `classmethod(...)` descriptor read binds the class as the
                // single positional argument; expose the bound-method metadata
                // so `Cls.method.__func__` works for dynamic class namespaces.
                "__self__"
                    if keywords.is_empty()
                        && args.len() == 1
                        && value::as_class(args[0]).is_some() =>
                {
                    return args[0];
                }
                "__func__"
                    if keywords.is_empty()
                        && args.len() == 1
                        && value::as_class(args[0]).is_some() =>
                {
                    return *target;
                }
                "keywords" => {
                    let mark = crate::heap::root_values(&[]);
                    let mut pairs: Vec<(i64, i64)> = Vec::with_capacity(keywords.len());
                    for (name, item) in keywords {
                        let name_value = value::str_alloc(name.clone());
                        // The key lives in native memory until `dict_new`
                        // publishes the pairs; root it before allocating the
                        // next one.
                        crate::heap::root_values(std::slice::from_ref(&name_value));
                        pairs.push((name_value, *item));
                    }
                    let result = value::dict_new(pairs);
                    crate::heap::release_roots(mark);
                    return result;
                }
                _ => {}
            }
        }
        // Every builtin type spelling is a real type object in CPython, so it
        // reports the metatype's `__flags__` and the inherited object
        // attribute-protocol slot wrappers (`object.__setattr__`).
        if let Some(native) = value::builtin_type_class(obj) {
            if attr == "__flags__" {
                return ops::int_result(class_flags(native));
            }
            if matches!(attr, "__setattr__" | "__delattr__" | "__getattribute__") {
                if let Some(value::ClassEntry::Method(_, function)) =
                    value::class_lookup(native, attr)
                {
                    return function;
                }
            }
            // `super.__init__` is the unbound native initializer slot; the
            // tests re-initialise an existing proxy through it
            // (`super.__init__(sp, int, i)`), which the method-call shortcut
            // in [`call`] accepts as well.
            if attr == "__init__" && value::class_display_name(native) == Some("super") {
                if let Some(value::ClassEntry::Method(_, function)) =
                    value::class_lookup(native, attr)
                {
                    return function;
                }
            }
        }
        // A builtin type spelling exposes its documented class methods as
        // unbound callables (`str.islower("ABC")`, `list.append(items, 1)`),
        // like CPython's method descriptors. The dedicated arms above cover
        // `int.from_bytes`/`bytes.fromhex`/`dict.*`/`type.*`; this handles the
        // remaining documented surfaces. Unknown names still raise
        // `AttributeError`.
        if let Some(type_name) = value::builtin_type_class(obj).and_then(value::class_display_name)
        {
            if builtin_type_method_names(type_name).is_some_and(|methods| methods.contains(&attr)) {
                return builtin_type_method(obj, type_name, attr);
            }
        }
        // Functions expose a code object and bound-metadata attributes.
        // Generated bodies have no first-class code value, so materialise the
        // documented metadata from the function record's signature.
        if attr == "__code__" {
            return value::function_code_value(obj);
        }
        if attr == "__repr__" {
            // Builtin type spellings (`bytes`, `str`, ...) need a distinct
            // class-level `__repr__` per type: stdlib dispatch tables (pprint)
            // key on `type(obj).__repr__` identity, and one shared function
            // would make every scalar type collide.
            if let Some(type_name) =
                value::builtin_type_class(obj).and_then(value::class_display_name)
            {
                return builtin_type_method(obj, type_name, attr);
            }
            return value::native_function_new("builtins", "repr", 1);
        }
        if attr == "__func__" {
            return obj;
        }
        // CPython's plain `function` type is a descriptor: `f.__get__(obj, C)`
        // binds `obj` as the first argument (class access passes `None` and
        // returns `f`). `inspect.getattr_static`-based lookup in pluggy/attrs
        // calls this directly instead of `getattr`.
        if attr == "__get__" && is_plain_function(obj) {
            return function_descriptor_get_value(obj);
        }
        return match attr {
            // Every function value is callable; `hasattr(f, "__call__")` and
            // `f.__call__(...)` drive `callable`-style dispatch in the
            // standard library (`unittest.mock._try_iter`).
            "__call__" => obj,
            "__name__" => value::function_name_value(obj),
            "__qualname__" => value::function_qualname_value(obj),
            // `str.__doc__`/`str.__module__` describe the type, not a plain
            // function; `inspect_namespace` reads them off `value.__class__`.
            "__doc__" => function_doc_attribute(obj),
            "__defaults__" => function_defaults(obj),
            "__kwdefaults__" => function_kwdefaults(obj),
            "__module__" => match function_module_name(obj) {
                Some(module) => module,
                None if value::builtin_type_name(obj).is_some() => {
                    value::str_alloc("builtins".to_string())
                }
                None => {
                    // A user function resolves its defining module from the
                    // live globals/class namespaces and caches the string, so
                    // classmethod/staticmethod proxies return the same object.
                    let resolved = function_owner_module(obj)
                        .or_else(|| is_python_function(obj).then(|| "__main__".to_string()));
                    match resolved {
                        Some(name) => {
                            let module = value::str_alloc(name);
                            value::function_set_module(obj, module);
                            module
                        }
                        None => attribute_error(obj, attr),
                    }
                }
            },
            // An unannotated Python function still publishes an empty mapping
            // (CPython creates it lazily); CPython's native callables and
            // `functools.partial` have no annotation slot and keep failing.
            "__annotations__" => match value::function_annotations_or_empty(obj) {
                Some(annotations) => annotations,
                // CPython 3.14 materializes an empty annotations dictionary
                // for every Python function on first access.
                None if is_python_function(obj) => value::function_annotations_value(obj),
                None => attribute_error(obj, attr),
            },
            // Argument Clinic text signature; `inspect.signature` prefers it
            // over the synthesized code object (see
            // [`function_text_signature`]).
            "__text_signature__" => match function_text_signature(obj) {
                Some(signature) => value::str_alloc(signature.to_string()),
                None => attribute_error(obj, attr),
            },
            // Captured free variables, as CPython's tuple of cells. A callable
            // without a closure reports `None`, never `AttributeError`.
            "__closure__" => value::function_closure(obj),
            // CPython's `__globals__`: the defining module's live namespace.
            // Values whose owner cannot be recovered (a function local to
            // another function) report an empty namespace instead of failing
            // the whole introspection pass, and callables CPython never gives
            // the slot (native functions, builtins, `functools.partial`,
            // operator helpers) keep raising `AttributeError`.
            "__globals__" => match function_globals_or_empty(obj) {
                Some(namespace) => namespace,
                None => attribute_error(obj, attr),
            },
            // A builtin type spelling is CPython's type object, whose
            // `__dict__` is the type namespace. `unittest.mock` reads
            // `tuple.__dict__` to classify attributes, so the mapping must be
            // a real dict with stable identity and the type's method names.
            "__dict__" => {
                if let Some(namespace) = builtin_type_namespace_of(obj) {
                    namespace
                } else if value::function_has_attributes(obj) {
                    value::function_dict(obj).unwrap_or(NONE)
                } else {
                    attribute_error(obj, attr)
                }
            }
            "__type_params__" => {
                if is_python_function(obj) {
                    value::function_type_params(obj)
                } else {
                    attribute_error(obj, attr)
                }
            }
            "__builtins__" => {
                if is_python_function(obj) {
                    function_builtins_value(obj)
                } else {
                    attribute_error(obj, attr)
                }
            }
            _ => match value::function_attribute(obj, attr) {
                Some(attribute) => attribute,
                // A builtin type spelling is a real type object in CPython,
                // so a missing name reports the type-object wording.
                None => match value::builtin_type_class(obj) {
                    Some(native) => class_attribute_error(native, attr),
                    None => attribute_error(obj, attr),
                },
            },
        };
    }
    // Built-in exception objects expose `args`, `__class__`, `__cause__`,
    // `__context__`, `__suppress_context__` and `__traceback__`. The check is
    // before the instance/class branches because exception objects are not
    // class instances.
    if let Some(attribute) = exc::exception_attr(obj, attr) {
        return attribute;
    }
    if value::as_path(obj).is_some() {
        return path_attr(obj, attr);
    }
    if value::as_file(obj).is_some() {
        return file_attr(obj, attr);
    }
    if value::as_std_stream(obj).is_some() {
        return std_stream_attr(obj, attr);
    }
    if !has_instance_container_payload(obj) && value::as_list(obj).is_some() {
        if matches!(
            attr,
            "append"
                | "extend"
                | "insert"
                | "remove"
                | "pop"
                | "clear"
                | "reverse"
                | "copy"
                | "count"
                | "index"
                | "sort"
                | "__add__"
                | "__contains__"
                | "__delitem__"
                | "__getitem__"
                | "__iadd__"
                | "__imul__"
                | "__iter__"
                | "__len__"
                | "__mul__"
                | "__rmul__"
                | "__setitem__"
        ) {
            return value::bound_method_new(obj, attr.to_string());
        }
        // A native-container subclass instance resolves remaining names
        // through its class (data descriptors, the instance dictionary,
        // `__class__`), exactly like any other instance.
        if value::instance_class_value(obj).is_none() {
            return attribute_error(obj, attr);
        }
    }
    if !has_instance_container_payload(obj)
        && value::as_dict(obj).is_some()
        && matches!(
            attr,
            "get"
                | "keys"
                | "values"
                | "items"
                | "pop"
                | "popitem"
                | "update"
                | "setdefault"
                | "clear"
                | "copy"
                | "fromkeys"
                | "__getitem__"
                | "__setitem__"
                | "__contains__"
                | "__len__"
        )
    {
        return value::bound_method_new(obj, attr.to_string());
    }
    if !has_instance_container_payload(obj) && value::as_set(obj).is_some() {
        // Native bound method values let set methods be passed as callbacks
        // (`_SINGLE_CELLS.issuperset` in rich) as well as called.
        if matches!(
            attr,
            "add"
                | "remove"
                | "discard"
                | "pop"
                | "clear"
                | "copy"
                | "update"
                | "union"
                | "intersection"
                | "difference"
                | "symmetric_difference"
                | "intersection_update"
                | "difference_update"
                | "symmetric_difference_update"
                | "issubset"
                | "issuperset"
                | "isdisjoint"
                | "__contains__"
                | "__len__"
        ) {
            return value::bound_method_new(obj, attr.to_string());
        }
        if value::instance_class_value(obj).is_none() {
            return attribute_error(obj, attr);
        }
    }
    if value::as_socket(obj).is_some() {
        // Native socket instances are not `KIND_INSTANCE`; resolve their data
        // attributes and bound methods from the socket module.
        if let Some(attribute) = crate::modules::socket::attribute(obj, attr) {
            return attribute;
        }
        return attribute_error(obj, attr);
    }
    // Native locks and events are not `KIND_INSTANCE`, so the attribute
    // surface their `*_method` dispatchers implement must be synthesized here
    // for `with lock:` and for bound-method values such as
    // `lock.locked`/`rlock._is_owned` (contextlib's LockContext protocol).
    if let Some(lock) = value::as_lock(obj) {
        if matches!(
            attr,
            "acquire" | "release" | "locked" | "__enter__" | "__exit__" | "_at_fork_reinit"
        ) || (attr == "_is_owned" && lock.is_reentrant())
        {
            return value::bound_method_new(obj, attr.to_string());
        }
        return attribute_error(obj, attr);
    }
    if value::as_event(obj).is_some() {
        if matches!(
            attr,
            "set"
                | "clear"
                | "is_set"
                | "wait"
                | "acquire"
                | "release"
                | "_is_owned"
                | "__enter__"
                | "__exit__"
                | "notify"
                | "notify_all"
        ) {
            return value::bound_method_new(obj, attr.to_string());
        }
        return attribute_error(obj, attr);
    }
    if matches!(attr, "__enter__" | "__exit__") && value::as_pool(obj).is_some() {
        // `multiprocessing.Pool` also implements the context-manager protocol.
        return value::bound_method_new(obj, attr.to_string());
    }
    if value::as_thread(obj).is_some() {
        return thread_attr(obj, attr);
    }
    if value::as_random(obj).is_some() {
        if crate::modules::random::random_has_method(attr) {
            return value::bound_method_new(obj, attr.to_string());
        }
        return attribute_error(obj, attr);
    }
    if let Some(queue) = value::as_queue(obj) {
        if matches!(
            attr,
            "put"
                | "put_nowait"
                | "get"
                | "get_nowait"
                | "qsize"
                | "empty"
                | "full"
                | "task_done"
                | "join"
        ) {
            return value::bound_method_new(obj, attr.to_string());
        }
        if attr == "unfinished_tasks" {
            return ops::int_result(queue.unfinished_tasks() as i64);
        }
        return attribute_error(obj, attr);
    }
    if value::as_process(obj).is_some() {
        return process_attr(obj, attr);
    }
    if value::as_namespace(obj).is_some() {
        let Some(pairs) = value::as_namespace(obj) else {
            return attribute_error(obj, attr);
        };
        // A source module's value is a namespace carrying its loader metadata
        // as pairs, while the module's live globals store and `globals()` view
        // hold every binding its body made (including names assigned later
        // through `setattr`, e.g. `mock.patch(..., create=True)`). Answer from
        // those first so ordinary reads, `globals()` and `__dict__` observe
        // the same bindings; the pairs stay the fallback for names no body
        // bound in the store.
        let module = crate::modules::namespace_module_name(obj);
        if attr == "__dict__" {
            if let Some(module) = module.as_deref() {
                return crate::core::globals::view(module);
            }
            return value::dict_new(
                pairs
                    .iter()
                    .map(|(name, value)| (value::str_alloc(name.clone()), *value))
                    .collect(),
            );
        }
        if let Some(module) = module.as_deref() {
            if let Some(bound) = crate::core::globals::lookup(module, attr) {
                return bound;
            }
        }
        if let Some((_, value)) = pairs.iter().find(|(name, _)| name.as_str() == attr) {
            return *value;
        }
        if let Some(module) = module.as_deref() {
            return crate::modules::namespace_module_missing_attr(module, attr);
        }
        return attribute_error(obj, attr);
    }
    if value::as_arg_parser(obj).is_some() {
        if let Some(result) = crate::modules::argparse::parser_attr(obj, attr) {
            return result;
        }
        return attribute_error(obj, attr);
    }
    if value::as_defaultdict(obj).is_some() {
        // The mapping surface of `dict` is reachable through attribute reads
        // as bound method values; the method-call path routes each name to the
        // `collections` dispatcher, so `d.keys()` works from compiled code.
        if matches!(
            attr,
            "get" | "keys" | "values" | "items" | "pop" | "update" | "clear" | "copy"
        ) {
            return value::bound_method_new(obj, attr.to_string());
        }
        if let Some(result) = crate::modules::collections::getattr(obj, attr) {
            return result;
        }
        return attribute_error(obj, attr);
    }
    if value::as_pattern(obj).is_some() {
        if matches!(
            attr,
            "search" | "match" | "fullmatch" | "findall" | "finditer" | "sub" | "split"
        ) {
            return value::bound_method_new(obj, attr.to_string());
        }
        if let Some(result) = crate::modules::re::pattern_attr(obj, attr) {
            return result;
        }
        return attribute_error(obj, attr);
    }
    if value::as_match(obj).is_some() {
        if matches!(
            attr,
            "group" | "groups" | "groupdict" | "start" | "end" | "span"
        ) {
            return value::bound_method_new(obj, attr.to_string());
        }
        // Match data attributes (`.string`, `.re`, `.pos`, `.endpos`,
        // `.lastindex`, `.lastgroup`, `.regs`) live in the native match
        // state; `calendar`/`_strptime` read `.string`.
        if let Some(result) = crate::modules::re::match_attr(obj, attr) {
            return result;
        }
        return attribute_error(obj, attr);
    }
    if let Some(class) = value::instance_class_value(obj) {
        // `type(obj).__flags__`: the flags of the instance's class. CPython
        // exposes the value on the type object; reporting it here as well
        // keeps the managed-dict/inline-values relationship observable from
        // the instance without a separate lookup.
        if attr == "__flags__" {
            // An instance attribute of the same name wins, exactly like every
            // other non-descriptor name (CPython has no instance-level
            // `__flags__`, so a plain assignment must remain visible).
            if let Some(attribute) = value::instance_attr(obj, attr) {
                return attribute;
            }
            return ops::int_result(class_flags(class));
        }
        if attr == "__dict__" {
            // An explicit `__dict__` data descriptor in the class (typically
            // `__dict__ = property(...)`) shadows the instance-dictionary
            // getset inherited from `object`, exactly like CPython's MRO
            // lookup. Without one the instance table answers.
            if let Some(entry) = value::class_lookup(class, "__dict__") {
                if is_data_descriptor(&entry) {
                    if let Some(result) = data_descriptor_get(obj, class, &entry) {
                        return result;
                    }
                }
            }
            if !class_has_instance_dict(class) {
                return attribute_error(obj, attr);
            }
            // The live mapping is materialised on first access: the attribute
            // table is the storage until Python asks for the dict.
            return match value::instance_dict(obj) {
                Some(mapping) => mapping,
                None => attribute_error(obj, attr),
            };
        }
        // `__class__` is a data descriptor on every Python object, so it wins
        // over an instance attribute of the same name. A class-body (or later
        // class-level) assignment of `__class__` shadows that descriptor, as
        // in CPython: `class X: __class__ = 413` makes `X().__class__` report
        // 413 while `type(x)` and `super()` keep using the real class.
        if attr == "__class__" {
            if let Some(item) = class_namespace_attribute(class, "__class__") {
                if let Some(result) = descriptor_get(item, obj, class) {
                    return result;
                }
                return item;
            }
            return class;
        }
        let entry = value::class_lookup(class, attr);
        // 1. A data descriptor wins over the instance dictionary.
        if let Some(entry) = entry.as_ref().filter(|entry| is_data_descriptor(entry)) {
            if let Some(result) = data_descriptor_get(obj, class, entry) {
                return result;
            }
        }
        // 2. The instance dictionary.
        if let Some(attribute) = value::instance_attr(obj, attr) {
            return attribute;
        }
        // 3. Class attributes, non-data descriptors and methods.
        let Some(entry) = entry else {
            // An instance with no `__doc__` of its own reports its type's
            // `__doc__`, exactly like CPython's type-based attribute lookup
            // (`None` when the class body has no docstring).
            if attr == "__doc__" {
                return getattr_named(class, "__doc__");
            }
            // A builtin-container subclass instance inherits the wrapped
            // container's method surface (`class L(list); L().append`), with
            // the bound method still naming the instance as its receiver.
            if let Some(type_name) = container_subclass_type_name(obj) {
                if builtin_type_method_names(type_name).is_some_and(|names| names.contains(&attr)) {
                    return value::bound_method_new(obj, attr.to_string());
                }
            }
            // A scalar subclass instance inherits the wrapped builtin's
            // attribute surface (`class S(str): pass; S('a').upper`); a
            // container subclass instance inherits the native container's
            // methods the same way (`class L(list); L().append`).
            if let Some(name) = native_builtin_base_name(obj) {
                if builtin_type_method_names(name).is_some_and(|names| names.contains(&attr)) {
                    return value::bound_method_new(obj, attr.to_string());
                }
            }
            if let Some(payload) = value::scalar_payload(obj) {
                return getattr_named(payload, attr);
            }
            // `types.CellType()` with no argument is an empty cell; reading
            // `cell_contents` raises ValueError instead of AttributeError.
            if attr == "cell_contents" && value::instance_class_name(obj) == Some("CellType") {
                return exc::raise_with_message(VALUE_ERROR, "Cell is empty");
            }
            return attribute_error(obj, attr);
        };
        return match entry {
            // A non-data descriptor resolves `__get__(instance, owner)`.
            value::ClassEntry::Attr(item) => {
                if is_descriptor_function(item) {
                    // A Python function assigned to the class binds the
                    // receiver, exactly like a class-body method, and keeps
                    // that function even if the attribute is reassigned later.
                    return value::bound_method_snapshot(obj, attr.to_string(), item);
                }
                if let Some(result) = descriptor_get(item, obj, class) {
                    return result;
                }
                item
            }
            value::ClassEntry::Method(MethodKind::Property, function) => {
                let args = [obj];
                builtins::call(function, 1, args.as_ptr())
            }
            // An ordinary method snapshots its function; `classmethod` and
            // `staticmethod` keep name dispatch so they bind the owner (or
            // nothing) rather than the instance.
            value::ClassEntry::Method(MethodKind::Normal, function) => {
                value::bound_method_snapshot(obj, attr.to_string(), function)
            }
            value::ClassEntry::Method(_, _) => value::bound_method_new(obj, attr.to_string()),
        };
    }
    // `io`'s cached base classes are class objects even when `as_class`
    // cannot describe them; `_pyio` registers each pure-Python base through
    // this spelling.
    if attr == "register"
        && value::type_name(obj) == "type"
        && value::class_display_name(obj).is_some_and(|name| name.ends_with("IOBase"))
    {
        let register = value::native_function_new("abc", "ABCMeta.register", 2);
        return value::partial_new(register, vec![obj]);
    }
    if let Some(class) = value::as_class(obj) {
        // `pprint` compares `type(object).__repr__` with `is dict.__repr__`,
        // so the cached native classes for the exposed builtin types return
        // the same wrapper as the builtin type value.
        if attr == "__repr__" {
            if let Some(name) = cached_repr_type_name(obj) {
                return builtin_type_repr(name);
            }
        }
        // Every class object knows its Python-visible name; its attributes
        // were frozen when the class statement ran and later assignments live
        // in the overlay.
        match attr {
            // `Cls.__name__`/`__qualname__` honor a runtime rename: classes
            // created by `type.__new__` are frequently renamed in place (the
            // `typing_extensions` TypedDict metaclass allocates under the
            // placeholder `Protocol` and renames immediately).
            "__name__" => {
                return value::str_alloc(
                    value::class_display_name(obj)
                        .unwrap_or_default()
                        .to_string(),
                )
            }
            "__qualname__" => {
                return value::str_alloc(value::class_qualname(obj).unwrap_or_default().to_string())
            }
            // `Cls.__module__` is stored in the class namespace by the class
            // statement. Builtin type classes (`type(1)`, `str`, ...) have no
            // module of their own and report `builtins`, like CPython.
            "__module__" => {
                if let Some(value::ClassEntry::Attr(module)) =
                    value::class_own_lookup(obj, "__module__")
                {
                    return module;
                }
                if value::is_cached_type_class(obj) {
                    return value::str_alloc("builtins".to_string());
                }
                // `complex`, `slice` and `frozendict` are cached builtin
                // classes built by the `builtins` dispatcher rather than the
                // native-class cache, so they are not `is_cached_type_class`.
                // They still belong to `builtins`, like every type defined by
                // the interpreter.
                if matches!(
                    value::class_display_name(obj),
                    Some("complex" | "slice" | "frozendict")
                ) {
                    return value::str_alloc("builtins".to_string());
                }
                // Native classes the `builtins` module registers under
                // `builtins.<name>` (`complex`, `slice`) are CPython builtin
                // types and report their module the same way.
                if let Some(name) = value::class_display_name(obj) {
                    let key = format!("builtins.{name}");
                    if crate::core::globals::registry_get(&key) == Some(obj) {
                        return value::str_alloc("builtins".to_string());
                    }
                }
                // A native class has no class-statement namespace entry, but
                // its methods name the module that owns them (`array.array`,
                // `pickle.Pickler`, ...). Report that module instead of
                // leaving `__module__` missing.
                for class in value::class_mro(obj) {
                    for (_, item) in value::class_namespace(class) {
                        if let Some(function) = value::as_function(item) {
                            if let value::FunctionBody::Native { module, .. } = &function.body {
                                return value::str_alloc(module.to_string());
                            }
                        }
                    }
                }
            }
            // Builtin type classes expose a doc string; a user class reports
            // its namespace `__doc__`, or `None` when the body has none
            // (CPython does not inherit `__doc__`).
            "__doc__" => {
                if let Some(value::ClassEntry::Attr(doc)) = value::class_own_lookup(obj, "__doc__")
                {
                    return doc;
                }
                if value::is_cached_type_class(obj) {
                    return value::str_alloc(format!(
                        "{} built-in type",
                        value::class_display_name(obj).unwrap_or("object")
                    ));
                }
                return NONE;
            }
            // `type.__annotations__`/`type.__annotate__` are getset descriptors
            // on the metatype: they report the class's *own* mapping/callable
            // (evaluating PEP 649 lazy annotations) and never inherit.
            "__annotations__" => {
                if let Some(annotations) = value::class_annotations(obj) {
                    return annotations;
                }
            }
            "__annotate__" => return value::class_annotate(obj),
            "__bases__" => return value::tuple_new(class.bases.clone()),
            "__base__" => return class.bases.first().copied().unwrap_or(NONE),
            "__mro__" => return value::tuple_new(value::class_mro(obj)),
            "__class__" => return value::type_class(obj),
            // `PyTypeObject.tp_flags`. The managed-dict/inline-values bits are
            // derived from the class layout: a heap class with an instance
            // `__dict__` manages one, and a fixed-size layout stores its
            // values inline while a variable-sized builtin base (a `tuple`
            // subclass) does not.
            "__flags__" => return ops::int_result(class_flags(obj)),
            "__dict__" => {
                let pairs = value::class_namespace(obj);
                let dict = value::dict_new(Vec::new());
                let root = crate::heap::root_values(&[dict]);
                for (name, item) in pairs {
                    let key = value::str_alloc(name);
                    container::dict_set(dict, key, item);
                }
                crate::heap::release_roots(root);
                return dict;
            }
            _ => {}
        }
        // `Cls.__new__` resolves to a bound default allocator only when no
        // class in the MRO (including `object`) overrides it. Once `object`'s
        // protocol slots are visible through `class_lookup`, an owner that is
        // `object` still means the default path.
        if attr == "__new__"
            && value::class_lookup_owner(obj, "__new__").is_none_or(value::is_object_class)
        {
            return value::bound_method_new(obj, attr.to_string());
        }
        // `types.CodeType.__init__` is a wrapper descriptor in CPython, and
        // `unittest/mock.py` reads it while the module initializes
        // (`inspect.signature(partial(CodeType.__init__, None))`). The cached
        // `code` class has no Python-level initializer, so expose a native
        // callable instead of reporting `AttributeError`. Its supplemental
        // spec (`builtins.__code_init__`) gives `inspect.signature` a
        // parameter list; constructing through it leaves the code object
        // unchanged, which is all CPython's wrapper descriptor promises for
        // the introspection mock.py performs.
        if attr == "__init__"
            && value::is_cached_type_class(obj)
            && value::class_display_name(obj) == Some("code")
        {
            return value::native_function_new("builtins", "__code_init__", 1);
        }
        // CPython resolves a data descriptor on the metatype before the class
        // namespace, so a metaclass property shadows a class-body value of the
        // same name.
        if let Some(result) = metaclass_data_descriptor(obj, attr) {
            return result;
        }
        match value::class_lookup(obj, attr) {
            Some(value::ClassEntry::Attr(item)) => {
                // A descriptor stored as a class attribute receives
                // `(None, owner)` when read from the class.
                if let Some(result) = descriptor_get(item, NONE, obj) {
                    return result;
                }
                return item;
            }
            Some(value::ClassEntry::Method(MethodKind::Property, _)) => {}
            // A scalar subclass inherits the builtin's unbound dunders
            // (`int.__str__` is a descriptor that takes the instance). Returning
            // the function itself keeps `int.__str__(x)` and enum.py's
            // `member_type.__str__` identity comparisons correct.
            Some(value::ClassEntry::Method(_, function))
                if value::native_scalar_base(obj).is_some()
                    && matches!(
                        value::function_native_name(function),
                        Some(
                            "__scalar_repr__"
                                | "__scalar_str__"
                                | "__scalar_format__"
                                | "__scalar_new__"
                        )
                    ) =>
            {
                return function;
            }
            Some(value::ClassEntry::Method(MethodKind::Normal, function))
                if value::is_native_dict_method(function) =>
            {
                // `dict`'s mapping methods are plain functions in the class
                // namespace, so `D.__getitem__(d, key)` passes the mapping
                // explicitly. `fromkeys` is the classmethod that binds `D`.
                if attr == "fromkeys" {
                    return value::partial_new(function, vec![obj]);
                }
                return function;
            }
            // A normal function read from the class is unbound in CPython:
            // `C.f` is the function object, and `C.__exit__` must accept the
            // receiver explicitly (`_enter_context` stores it that way).
            // Only a classmethod binds the class; a staticmethod stays a
            // plain function.
            Some(value::ClassEntry::Method(MethodKind::Classmethod, _)) => {
                return value::bound_method_new(obj, attr.to_string());
            }
            Some(value::ClassEntry::Method(
                MethodKind::Normal | MethodKind::Staticmethod,
                function,
            )) => {
                return function;
            }
            None => {}
        }
        // `io.IOBase` is an ABC in CPython even though the cached native class
        // carries no explicit `ABCMeta`; `_pyio` registers its pure-Python
        // `IOBase` through this method.
        if attr == "register" && value::as_class(obj).is_some_and(|class| class.name == "IOBase") {
            let register = value::native_function_new("abc", "ABCMeta.register", 2);
            return value::partial_new(register, vec![obj]);
        }
        // A name missing from the class namespace falls back to the
        // metaclass, as in CPython: this is how `ABCMeta.register`,
        // `__instancecheck__`, `__subclasscheck__` and `__abstractmethods__`
        // reach every class created with that metaclass.
        if let Some(metaclass) = metaclass_attribute(obj, attr) {
            return metaclass;
        }
        // `object.__subclasshook__` and `type.__subclasses__` are inherited by
        // every class object in CPython. The structural hook reports
        // `NotImplemented`, and nothing outside the pure-Python `_py_abc`
        // metaclass consults the subclass list (the builtin `issubclass`
        // walks the linearization), so the runtime answers natively.
        if attr == "__subclasshook__" {
            let hook = value::native_function_new("abc", "ABCMeta.__subclasshook__", 2);
            return value::partial_new(hook, vec![obj]);
        }
        if attr == "__subclasses__" {
            let subclasses = value::native_function_new("abc", "ABCMeta.__subclasses__", 1);
            return value::partial_new(subclasses, vec![obj]);
        }
        return class_attribute_error(obj, attr);
    }
    if value::as_super(obj).is_some() {
        if let Some(result) = super_getattr(obj, attr) {
            return result;
        }
        return attribute_error(obj, attr);
    }
    if let Some(state) = value::as_descriptor(obj) {
        // `classmethod`/`staticmethod` proxy their wrapped callable's
        // metadata, and `property` combines its accessors' abstract flags,
        // like CPython's descriptor types.
        if matches!(
            state.kind,
            value::DescriptorKind::Classmethod | value::DescriptorKind::Staticmethod
        ) {
            match attr {
                "__isabstractmethod__" => {
                    return abstract_flag(state.target);
                }
                "__func__" | "__wrapped__" => return state.target,
                // CPython proxies these five slots from the wrapped callable.
                "__module__" | "__qualname__" | "__name__" | "__doc__" | "__annotations__"
                | "__annotate__" => return getattr_named(state.target, attr),
                _ => {}
            }
        }
        // `property` exposes `getter`/`setter`/`deleter` returning new
        // property objects, its `fget`/`fset`/`fdel` slots, the descriptor
        // protocol (`__get__`/`__set__`/`__delete__`, `__set_name__`) and the
        // arbitrary attributes a blank `property()` object accepts
        // (`p.member = ...` in `enum`). The `type.__annotations__` getset
        // descriptor exposes only the descriptor protocol itself.
        if state.kind == value::DescriptorKind::Property {
            return match attr {
                "getter" | "setter" | "deleter" | "__get__" | "__set__" | "__delete__"
                | "__set_name__" => value::bound_method_new(obj, attr.to_string()),
                "fget" => state.fget(),
                "fset" => state.fset(),
                "fdel" => state.fdel(),
                // `property_get_doc`/`property_name`: an explicitly stored
                // value wins, otherwise both fall back to the getter.
                "__doc__" => match state.attr(attr) {
                    Some(doc) => doc,
                    None => match state.fget() {
                        NONE => NONE,
                        getter => getattr_named(getter, attr),
                    },
                },
                "__name__" => match state.attr(attr) {
                    Some(name) => name,
                    None => match state.fget() {
                        NONE => attribute_error(obj, attr),
                        getter => {
                            let name = getattr(getter, b"__name__".as_ptr(), 8);
                            if exc::pending() && exc::pending_tag() == ATTRIBUTE_ERROR as i64 {
                                exc::clear();
                                return attribute_error(obj, attr);
                            }
                            name
                        }
                    },
                },
                // `property_get___isabstractmethod__`: True when any accessor
                // is abstract; a raising truth test propagates.
                "__isabstractmethod__" => {
                    let mut result = false;
                    for accessor in [state.fget(), state.fset(), state.fdel()] {
                        if accessor == NONE {
                            continue;
                        }
                        if abstract_flag(accessor) == value::TRUE {
                            result = true;
                            break;
                        }
                        if exc::pending() {
                            return NONE;
                        }
                    }
                    value::bool_value(result)
                }
                _ => match state.attr(attr) {
                    Some(item) => item,
                    None => attribute_error(obj, attr),
                },
            };
        }
        return match attr {
            // CPython's `classmethod`/`staticmethod` objects expose the
            // callable they wrap through `__func__` (and the `__wrapped__`
            // alias). A module-level `@staticmethod def f` therefore keeps
            // `f.__func__.__code__` introspection working.
            "__func__" | "__wrapped__"
                if matches!(
                    state.kind,
                    value::DescriptorKind::Classmethod | value::DescriptorKind::Staticmethod
                ) =>
            {
                state.target
            }
            "__get__" | "__set__" if state.kind == value::DescriptorKind::TypeAnnotations => {
                value::bound_method_new(obj, attr.to_string())
            }
            _ => attribute_error(obj, attr),
        };
    }
    if value::as_bytearray(obj).is_some() {
        if matches!(
            attr,
            "append"
                | "extend"
                | "insert"
                | "pop"
                | "remove"
                | "reverse"
                | "resize"
                | "clear"
                | "copy"
                | "decode"
                | "hex"
                | "count"
                | "find"
                | "maketrans"
                | "replace"
                | "split"
                | "strip"
                | "lstrip"
                | "rstrip"
                | "join"
                | "upper"
                | "lower"
                | "startswith"
                | "endswith"
                | "__add__"
                | "__iadd__"
                | "__imul__"
                | "__mul__"
                | "__rmul__"
                | "__len__"
                | "__getitem__"
                | "__setitem__"
                | "__delitem__"
                | "__contains__"
        ) {
            return value::bound_method_new(obj, attr.to_string());
        }
        return attribute_error(obj, attr);
    }
    if let Some(view) = value::as_memoryview(obj) {
        if view.released {
            return exc::raise_with_message(exc::VALUE_ERROR, value::MEMORYVIEW_RELEASED);
        }
        return match attr {
            "format" => value::str_alloc(view.format.to_string()),
            "itemsize" => ops::int_result(memoryview_element_size(view) as i64),
            "ndim" => ops::int_result(view.ndim as i64),
            "shape" => {
                value::tuple_new(vec![ops::int_result(memoryview_element_count(view) as i64)])
            }
            "strides" => value::tuple_new(vec![ops::int_result(if view.stride == 1 {
                memoryview_element_size(view) as i64
            } else {
                view.stride as i64
            })]),
            "readonly" => value::bool_value(view.readonly),
            "nbytes" => ops::int_result(view.nbytes() as i64),
            "contiguous" => value::TRUE,
            "obj" => view.buffer,
            "tobytes" | "tolist" | "release" | "cast" | "__len__" | "__getitem__"
            | "__setitem__" | "__contains__" | "__enter__" | "__exit__" => {
                value::bound_method_new(obj, attr.to_string())
            }
            _ => attribute_error(obj, attr),
        };
    }
    if let Some(view) = value::as_dict_view(obj) {
        return match attr {
            "mapping" => view.dict,
            "__len__" | "__iter__" | "__contains__" | "isdisjoint" | "__reduce__"
            | "__reduce_ex__" => value::bound_method_new(obj, attr.to_string()),
            _ => attribute_error(obj, attr),
        };
    }
    if value::as_iter(obj).is_some() {
        return match attr {
            "__next__" | "__iter__" | "__length_hint__" | "__setstate__" | "__reduce__" => {
                value::bound_method_new(obj, attr.to_string())
            }
            _ => attribute_error(obj, attr),
        };
    }
    if value::as_float(obj).is_some() {
        return match attr {
            "real" => obj,
            "imag" => value::float_new(0.0),
            "__round__" | "__getnewargs__" | "conjugate" | "is_integer" | "hex" | "__float__" => {
                value::bound_method_new(obj, attr.to_string())
            }
            _ => attribute_error(obj, attr),
        };
    }
    if let Some(bounds) = value::range_bounds(obj) {
        // `range.start`/`stop`/`step` are read-only data attributes on
        // CPython's range type; assignment falls through to AttributeError.
        // They keep their exact value, so a big range exposes big ints.
        match attr {
            "start" => return value::bigint_new(bounds.start()),
            "stop" => return value::bigint_new(bounds.stop()),
            "step" => return value::bigint_new(bounds.step()),
            "__class__" => return value::type_class(obj),
            "count" | "index" | "__contains__" | "__getitem__" | "__iter__" | "__len__" => {
                return value::bound_method_new(obj, attr.to_string())
            }
            _ => return attribute_error(obj, attr),
        }
    }
    // Every Python object answers `__class__`, including immediate
    // singletons such as `NotImplemented`, `None` and booleans.
    if attr == "__class__" {
        return value::type_class(obj);
    }
    // Integer values expose their bytes-conversion, bit-length and
    // `__index__` methods as bound-method values (`f = (255).to_bytes`), and
    // the `numbers.Integral` attribute surface. `bool` answers with plain
    // `int` values for the numeric slots, like CPython.
    if is_integer_value(obj) {
        let normalized = || {
            if obj == value::TRUE || obj == value::FALSE {
                ops::int_result(value::as_integer(obj).unwrap_or(0))
            } else {
                obj
            }
        };
        match attr {
            "real" | "numerator" => return normalized(),
            "denominator" => return ops::int_result(1),
            "imag" => return ops::int_result(0),
            "to_bytes" | "bit_length" | "__index__" | "__round__" | "__float__" | "conjugate"
            | "is_integer" => return value::bound_method_new(obj, attr.to_string()),
            _ => {}
        }
    }
    attribute_error(obj, attr)
}

/// `hasattr(obj, name)`: whether the attribute exists.
///
/// It runs the regular attribute lookup and swallows only `AttributeError`;
/// any other failure (a property raising a different exception) propagates
/// with its own tag. A non-string name is rejected by the builtin itself.
pub(crate) fn hasattr(obj: i64, name: *const u8, name_len: usize) -> i64 {
    let _value = getattr(obj, name, name_len);
    if !exc::pending() {
        return value::TRUE;
    }
    if exc::pending_tag() == ATTRIBUTE_ERROR as i64 {
        exc::clear();
        return value::FALSE;
    }
    NONE
}

/// The `(__name__, __qualname__)` a generator reports.
///
/// CPython copies both from the creating function at call time; Hydro records
/// them on the code object attached to the fiber (see
/// [`crate::core::builtins::attach_generator_code`]), so the generator keeps
/// the values it was born with even after the function is renamed. A fiber
/// without an attached code object (a raw generated fiber) falls back to its
/// bare name for both.
fn fiber_names(obj: i64) -> (String, String) {
    let code = crate::fiber::code(obj);
    if code != NONE {
        if let Some(state) = value::as_code(code) {
            return (state.name.clone(), state.qualname.clone());
        }
    }
    let name = value::as_fiber(obj)
        .map(|fiber| fiber.name.clone())
        .unwrap_or_default();
    (name.clone(), name)
}

/// `gen.__name__ = value` / `gen.__qualname__ = value`.
///
/// The generator owns its copies (CPython's `gi_name`/`gi_qualname`), so the
/// assignment never touches the creating function's code object. Hydro stores
/// them on the fiber's code object instead of adding fields to `FiberState`;
/// replacing it keeps both values across later reads and leaves `gi_code`
/// truthful about everything else.
fn fiber_rename(obj: i64, attr: &str, text: &str) -> i64 {
    let code = crate::fiber::code_value(obj);
    let Some(base) = value::as_code(code) else {
        return attribute_error(obj, attr);
    };
    let mut state = base.clone();
    if attr == "__name__" {
        state.name = text.to_string();
    } else {
        state.qualname = text.to_string();
    }
    let fresh = value::code_new(state);
    let Some(fiber) = value::fiber_state_mut(obj) else {
        return attribute_error(obj, attr);
    };
    fiber.code = fresh;
    if attr == "__name__" {
        fiber.name = text.to_string();
    }
    NONE
}

/// `obj.name = value` for modules, class instances and classes.
///
/// Module assignment stores an override keyed by module name (the native spec
/// and the user globals store still supply the defaults). Instance wiring
/// follows Python's data-descriptor rule: a data descriptor
/// (property, or an object whose class implements `__set__`) receives the
/// assignment; otherwise the instance dictionary stores it, subject to
/// `__slots__` restrictions. Class assignment writes the runtime overlay, so
/// it never mutates the frozen class body.
///
/// A class-defined `__setattr__` runs first for class instances; the
/// `object.__setattr__(...)` slot is the default assignment below, so it
/// bypasses the override exactly like CPython.
pub(crate) fn setattr(obj: i64, name: *const u8, name_len: usize, new_value: i64) -> i64 {
    let Some(attr) = decode_name(name, name_len) else {
        return attribute_error(obj, "");
    };
    if let Some(class) = value::instance_class_value(obj) {
        if let Some(entry) = instance_attribute_hook(class, "__setattr__") {
            let name_value = value::str_alloc(attr);
            let roots = crate::heap::root_values(&[name_value, new_value]);
            let result = call_bound_entry(
                obj,
                class,
                entry,
                "__setattr__",
                &[name_value, new_value],
                &[],
            );
            crate::heap::release_roots(roots);
            return result;
        }
    }
    setattr_named(obj, &attr, new_value)
}

/// The default `obj.name = value` assignment (see [`setattr`]).
fn setattr_named(obj: i64, attr: &str, new_value: i64) -> i64 {
    if let Some(result) = crate::modules::argparse::handle_setattr(obj, attr, new_value) {
        return result;
    }
    if value::is_cell(obj) {
        if attr == "cell_contents" {
            value::cell_set(obj, new_value);
            return NONE;
        }
        return attribute_error(obj, attr);
    }
    // Generators copy their name slots from the creating function and allow
    // rewriting them; the introspection slots are read-only getsets.
    if let Some(fiber) = value::as_fiber(obj) {
        if fiber.kind == crate::fiber::FiberKind::Generator {
            match attr {
                "__name__" | "__qualname__" => {
                    let Some(text) = value::as_str(new_value) else {
                        return type_error(format!("{attr} must be set to a string object"));
                    };
                    return fiber_rename(obj, attr, text);
                }
                "gi_running" | "gi_suspended" | "gi_code" | "gi_frame" | "gi_yieldfrom" => {
                    return exc::raise_with_message(
                        ATTRIBUTE_ERROR,
                        &format!("attribute '{attr}' of 'generator' objects is not writable"),
                    );
                }
                _ => {
                    return exc::raise_with_message(
                        ATTRIBUTE_ERROR,
                        &format!(
                            "'generator' object has no attribute '{attr}' and no __dict__ for \
                             setting new attributes"
                        ),
                    )
                }
            }
        }
        // Coroutines and async generators expose the writable
        // `__name__`/`__qualname__` pair too (CPython 3.11+ for async
        // generators). The runtime stores one bare name, so both spellings
        // update it.
        if matches!(attr, "__name__" | "__qualname__") {
            let Some(text) = value::as_str(new_value) else {
                return type_error(format!("{attr} must be a string"));
            };
            if let Some(state) = value::fiber_state_mut(obj) {
                state.name = text.to_string();
            }
            return NONE;
        }
    }
    // `collections.defaultdict.default_factory` is a C-level getset slot, not
    // an instance-dict entry: it lives in the native payload. CPython accepts
    // any value (validated when the factory is used) and `del` resets it to
    // `None`.
    if attr == "default_factory" {
        if let Some(mut state) = value::defaultdict_state_mut(obj) {
            state.factory = new_value;
            crate::heap::write_barrier_edge(obj, new_value);
            return NONE;
        }
    }
    // Exception members (`StopIteration.value`, `__context__`, `__cause__`,
    // `__suppress_context__`) are writable C-level slots, not instance-dict
    // entries; they are resolved before the generic instance path.
    if let Some(result) = exc::exception_setattr(obj, attr, new_value) {
        return result;
    }
    // Extension functions keep writable metadata in the shim slot; opaque
    // handles use a metadata overlay for the four dunder slots and delegate
    // every other assignment to the extension's `tp_setattro`.
    if let Some(result) = modules::extension::ext_function_setattr(obj, attr, new_value) {
        return result;
    }
    if value::as_ext_function(obj).is_some() {
        return exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("'builtin_function_or_method' object has no attribute '{attr}'"),
        );
    }
    if value::as_ext_object(obj).is_some() {
        if let Some(result) = modules::extension::ext_object_metadata_setattr(obj, attr, new_value)
        {
            return result;
        }
        return modules::extension::ext_object_setattr(obj, attr, new_value);
    }
    // Reified frames have exactly one writable slot (`f_trace`); the rest of
    // their attribute surface reports CPython's typo or read-only error.
    if value::as_frame(obj).is_some() {
        if let Some(result) = exc::frame_setattr(obj, attr, new_value) {
            return result;
        }
        return attribute_error(obj, attr);
    }
    // A source module discovered at runtime is a namespace value whose body
    // runs against the live `globals()` view; the assignment has to reach that
    // view, the runtime global store and the namespace pairs, like writing a
    // module's `__dict__`. Every namespace that does not name a module keeps
    // its own attribute protocol.
    if value::as_namespace(obj).is_some()
        && modules::namespace_module_set_attr(obj, attr, new_value)
    {
        return NONE;
    }
    // Module attributes are writable: a native module keeps its spec as the
    // default resolution and stores the assignment as an override, while a
    // user module also mirrors it into the globals store behind its namespace.
    if let Some(module) = value::as_module(obj) {
        return modules::module_set_attr(module, attr, new_value);
    }
    // Python-level functions and partial objects have CPython's writable
    // attribute surface: the `__name__`/`__qualname__`/`__doc__`/`__module__`/
    // `__annotations__` slots plus a `__dict__` of arbitrary attributes.
    // Native module functions and builtins are C-level callables and reject
    // assignment, exactly like CPython's `builtin_function_or_method`.
    if let Some(function) = value::as_function(obj) {
        // `functools.partial`'s `func`/`args`/`keywords` are read-only slots,
        // like CPython; every other name uses the function attribute surface.
        if matches!(&function.body, value::FunctionBody::Partial { .. })
            && matches!(attr, "func" | "args" | "keywords")
        {
            return attribute_error(obj, attr);
        }
        match attr {
            "__name__" | "__qualname__" if value::as_str(new_value).is_none() => {
                return type_error(format!("{attr} must be set to a string object"));
            }
            "__dict__" if value::as_dict(new_value).is_none() => {
                return type_error(format!(
                    "__dict__ must be set to a dictionary, not a '{}'",
                    value::type_name(new_value)
                ));
            }
            "__defaults__" if new_value != NONE && value::as_tuple(new_value).is_none() => {
                return type_error("__defaults__ must be set to a tuple object".to_string());
            }
            "__kwdefaults__" if new_value != NONE && value::as_dict(new_value).is_none() => {
                return type_error("__kwdefaults__ must be set to a dict object".to_string());
            }
            "__code__" if value::as_code(new_value).is_none() => {
                return type_error("__code__ must be set to a code object".to_string());
            }
            "__type_params__" if value::as_tuple(new_value).is_none() => {
                return type_error("__type_params__ must be set to a tuple".to_string());
            }
            _ => {}
        }
        match attr {
            "__defaults__" => {
                if value::function_set_defaults(obj, new_value) {
                    crate::modules::testinternalcapi::note_rare_func_modification();
                    return NONE;
                }
                return attribute_error(obj, attr);
            }
            "__kwdefaults__" => {
                if value::function_set_kwdefaults(obj, new_value) {
                    crate::modules::testinternalcapi::note_rare_func_modification();
                    return NONE;
                }
                return attribute_error(obj, attr);
            }
            "__code__" => {
                let freevars = value::code_freevars(new_value);
                if let Some(freevars) = freevars {
                    let closure = value::function_freevar_count(obj);
                    if freevars != closure {
                        return exc::raise_with_message(
                            VALUE_ERROR,
                            &format!(
                                "{}() requires a code object with {closure} free vars, not {freevars}",
                                value::function_name(obj)
                            ),
                        );
                    }
                }
                // CPython 3.14 warns (but still installs) when the new code
                // object changes the function kind: generator, coroutine or
                // async generator. The bits are `code.co_flags`'
                // CO_GENERATOR/CO_COROUTINE/CO_ASYNC_GENERATOR.
                const CODE_KIND_MASK: u32 = 0x0020 | 0x0080 | 0x0200;
                let old_flags = value::function_code_state(obj).flags;
                let new_flags = value::as_code(new_value).map_or(old_flags, |code| code.flags);
                if old_flags & CODE_KIND_MASK != new_flags & CODE_KIND_MASK {
                    crate::modules::warnings::warn_category(
                        "Assigning a code object of non-matching type is deprecated \
                         (e.g., from a generator to a plain function)",
                        exc::DEPRECATION_WARNING,
                    );
                    if exc::pending() {
                        return NONE;
                    }
                }
                if value::function_set_code(obj, new_value) {
                    crate::modules::testinternalcapi::note_rare_func_modification();
                    return NONE;
                }
                return attribute_error(obj, attr);
            }
            "__type_params__" => {
                if value::function_set_type_params(obj, new_value) {
                    return NONE;
                }
                return attribute_error(obj, attr);
            }
            // CPython exposes these as read-only getset slots.
            "__builtins__" | "__globals__" | "__closure__" => return attribute_error(obj, attr),
            "__class__" => {
                if matches!(&function.body, value::FunctionBody::BoundMethod { .. }) {
                    return type_error(
                        "__class__ assignment only supported for mutable types or ModuleType subclasses"
                            .to_string(),
                    );
                }
                return attribute_error(obj, attr);
            }
            _ => {}
        }
        // The `type` builtin carries the class annotations slot that every
        // other builtin does not have: `type.__annotations__ = {...}`.
        if is_builtin_type_type(obj) && attr == "__annotations__" {
            if value::as_dict(new_value).is_none() {
                return type_error(format!(
                    "__annotations__ must be set to a dictionary, not a '{}'",
                    value::type_name(new_value)
                ));
            }
            value::set_type_annotations(new_value);
            return NONE;
        }
        if value::function_setattr(obj, attr, new_value) {
            if matches!(attr, "__code__" | "__defaults__" | "__kwdefaults__") {
                crate::modules::testinternalcapi::note_rare_func_modification();
            }
            return NONE;
        }
        return attribute_error(obj, attr);
    }
    // A built-in `property` object has a writable attribute table: `enum`
    // redirects descriptors by assigning `member`, `fget`, `_get`, ... .
    // Dunder slots keep their fixed meaning and stay read-only here.
    if let Some(state) = value::as_descriptor(obj) {
        if state.kind == value::DescriptorKind::Property
            && (!(attr.starts_with("__") && attr.ends_with("__") && attr.len() > 4)
                || matches!(attr, "__name__" | "__doc__"))
        {
            state.set_attr(obj, attr.to_string(), new_value);
            return NONE;
        }
        return attribute_error(obj, attr);
    }
    if let Some(thread) = value::as_thread(obj) {
        // `Thread.daemon = value`: writable until the thread starts, exactly
        // like CPython's property setter.
        if attr == "daemon" {
            if thread.started.load(Ordering::Acquire) {
                return exc::raise_with_message(
                    RUNTIME_ERROR,
                    "cannot set daemon status of active thread",
                );
            }
            thread
                .daemon
                .store(value::truthy(new_value), Ordering::Release);
            return NONE;
        }
        return attribute_error(obj, attr);
    }
    if let Some(class) = value::instance_class_value(obj) {
        // `__class__` is a data descriptor on every object: assignment rebinds
        // the instance's class (CPython's `compatible_for_assignment` rules)
        // or reports `TypeError`, and never lands in the instance dictionary.
        if attr == "__class__" {
            return assign_instance_class(obj, class, new_value);
        }
        if attr == "__dict__" {
            if value::instance_set_dict(obj, new_value) {
                return NONE;
            }
            return type_error("__dict__ must be set to a dict".to_string());
        }
        if let Some(entry) = value::class_lookup(class, attr).filter(is_data_descriptor) {
            match &entry {
                value::ClassEntry::Method(MethodKind::Property, _) => {
                    // A `@property`-decorated read-only method has no separate
                    // descriptor payload; the owning class supplies the name.
                    let qualname = value::class_qualname(class).map(str::to_string);
                    let message = match qualname {
                        Some(qualname) => format!(
                            "property {} of {} object has no setter",
                            value::quote_str(attr),
                            value::quote_str(&qualname)
                        ),
                        None => format!("property {} has no setter", value::quote_str(attr)),
                    };
                    return exc::raise_with_message(ATTRIBUTE_ERROR, &message);
                }
                value::ClassEntry::Attr(descriptor) => {
                    if let Some(state) = value::as_descriptor(*descriptor) {
                        if state.kind == value::DescriptorKind::Property {
                            let setter = state.fset();
                            if setter == NONE {
                                return property_missing_accessor(class, state, "setter");
                            }
                            return call_receiver_callable(
                                setter,
                                obj,
                                class,
                                "property",
                                &[new_value],
                            );
                        }
                    }
                    if let Some(result) = descriptor_set(*descriptor, obj, class, new_value) {
                        return result;
                    }
                    let name = value::instance_class_name(obj).unwrap_or("object");
                    return exc::raise_with_message(
                        ATTRIBUTE_ERROR,
                        &format!("can't set attribute '{attr}' of '{name}' object"),
                    );
                }
                value::ClassEntry::Method(_, _) => {}
            }
        }
        if !class_allows_instance_attr(class, attr) {
            return instance_setattr_missing(obj, class, attr);
        }
        if !class_has_instance_dict(class) && !class_defines_slot(class, attr) {
            // A slots-only class cannot shadow a class-body attribute: there
            // is no instance dictionary to hold the value, so CPython reports
            // the existing class attribute as read-only.
            if class_defines_attribute(class, attr) {
                return instance_read_only_attribute(obj, attr);
            }
            return instance_setattr_missing(obj, class, attr);
        }
        value::instance_setattr(obj, attr.to_string(), new_value);
        return NONE;
    }
    if value::as_class(obj).is_some() {
        // `Cls.__class__` is the metatype's descriptor; CPython only rebinds
        // the class of mutable heap instances, never of a type object.
        if attr == "__class__" {
            return immutable_class_error();
        }
        // `type.__flags__` is a read-only getset descriptor on the metatype.
        if attr == "__flags__" {
            return exc::raise_with_message(ATTRIBUTE_ERROR, "readonly attribute");
        }
        // The cached native type objects (`int`, `object`, ...) have an
        // immutable namespace in CPython.
        if value::is_cached_type_class(obj) {
            return immutable_type_attribute_error(obj, attr);
        }
        // `Cls.__name__`/`Cls.__qualname__` accept only strings, like
        // `type.__name__`'s setter.
        if matches!(attr, "__name__" | "__qualname__") && value::as_str(new_value).is_none() {
            return type_error(format!("{attr} must be set to a string object"));
        }
        if value::class_set_attr(obj, attr.to_string(), new_value) {
            if attr == "__bases__" {
                crate::modules::testinternalcapi::note_rare_set_bases();
            }
            return NONE;
        }
        return class_attribute_error(obj, attr);
    }
    attribute_error(obj, attr)
}

/// CPython's `Py_TPFLAGS_INLINE_VALUES`: the type stores instance attribute
/// values inline in the object (a fixed-size layout with a managed dict).
const PY_TPFLAGS_INLINE_VALUES: i64 = 1 << 2;
/// CPython's `Py_TPFLAGS_MANAGED_DICT`: the type has a managed instance
/// dictionary rather than a `tp_dictoffset` slot.
const PY_TPFLAGS_MANAGED_DICT: i64 = 1 << 4;
/// CPython's `Py_TPFLAGS_HEAPTYPE`: the type object itself is heap-allocated.
const PY_TPFLAGS_HEAPTYPE: i64 = 1 << 9;

/// `type.__flags__` for `class`.
///
/// The managed-dict bit follows the instance layout, and inline values need
/// both a managed dict and a fixed-size instance layout: a subclass of a
/// variable-sized builtin (`class T(tuple)`) manages a dict but cannot store
/// its values inline.
fn class_flags(class: i64) -> i64 {
    let mut flags = if value::is_cached_type_class(class) {
        0
    } else {
        PY_TPFLAGS_HEAPTYPE
    };
    if class_has_instance_dict(class) {
        flags |= PY_TPFLAGS_MANAGED_DICT;
        if !class_has_variable_size_base(class) {
            flags |= PY_TPFLAGS_INLINE_VALUES;
        }
    }
    flags
}

/// Whether a variable-sized builtin type appears in the class's base chain.
///
/// Inline attribute values live in a fixed-size object tail, so a subclass of
/// a variable-sized builtin (`tuple`, `str`, `int`, ...) cannot use them.
fn class_has_variable_size_base(class: i64) -> bool {
    value::class_mro(class).iter().any(|&ancestor| {
        value::is_cached_type_class(ancestor)
            && value::class_display_name(ancestor).is_some_and(|name| {
                matches!(
                    name,
                    "dict"
                        | "list"
                        | "tuple"
                        | "set"
                        | "frozenset"
                        | "str"
                        | "bytes"
                        | "bytearray"
                        | "memoryview"
                        | "range"
                        | "int"
                )
            })
    })
}

/// The value `class` (or an ancestor) stores as a plain class attribute.
///
/// Only a `ClassEntry::Attr` counts: a method of the same name keeps its
/// method semantics. The cached native `object` is skipped, so its protocol
/// descriptors never shadow a class-body value.
fn class_namespace_attribute(class: i64, name: &str) -> Option<i64> {
    for &ancestor in value::class_mro(class).iter() {
        if value::is_object_class(ancestor) {
            continue;
        }
        if let Some(value::ClassEntry::Attr(item)) = value::class_own_lookup(ancestor, name) {
            return Some(item);
        }
    }
    None
}

/// Whether `class` or an ancestor declares `name` in `__slots__`.
fn class_defines_slot(class: i64, name: &str) -> bool {
    value::class_mro(class).iter().any(|&ancestor| {
        value::as_class(ancestor).is_some_and(|state| state.slots.iter().any(|slot| slot == name))
    })
}

/// Whether a class-body attribute or method of a slots-only class owns `name`.
///
/// Such a name is a read-only class attribute for instances: without an
/// instance dictionary there is nowhere to store the shadowing value.
fn class_defines_attribute(class: i64, name: &str) -> bool {
    value::class_mro(class).iter().any(|&ancestor| {
        !value::is_object_class(ancestor) && value::class_own_lookup(ancestor, name).is_some()
    })
}

/// Whether `class` or a non-`object` ancestor gives instances an attribute
/// table (`__dict__`).
///
/// Hydro builds the cached native `object` class without a `__slots__`
/// declaration, so its `has_dict` bit is set even though CPython's `object`
/// has no instance dictionary. Ignoring that ancestor keeps a slots-only
/// subclass of `object` (every class, via the implicit base) dictionary-free.
fn class_has_instance_dict(class: i64) -> bool {
    value::class_mro(class).iter().any(|&ancestor| {
        !value::is_object_class(ancestor)
            && value::as_class(ancestor)
                .map(|state| state.has_dict)
                .unwrap_or(true)
    })
}

/// Whether a class instance accepts `name` as an attribute.
///
/// Mirrors [`value::class_allows_attr`], but ignores the cached native
/// `object` ancestor for the same reason as [`class_has_instance_dict`]: its
/// `has_dict` bit is not a CPython instance dictionary.
fn class_allows_instance_attr(class: i64, name: &str) -> bool {
    if value::as_class(class).is_none() {
        return true;
    }
    for &ancestor in value::class_mro(class).iter() {
        let Some(current) = value::as_class(ancestor) else {
            continue;
        };
        if value::is_object_class(ancestor) {
            continue;
        }
        if current.has_dict {
            return true;
        }
        if current.slots.iter().any(|slot| slot == name) {
            return true;
        }
        if current.attrs.iter().any(|(existing, _)| existing == name)
            || current
                .methods
                .iter()
                .any(|(existing, _, _)| existing == name)
            || current.overlay.get(name).is_some()
        {
            return true;
        }
    }
    false
}

/// `TypeError` for a `__class__` assignment CPython reserves for mutable heap
/// instances.
fn immutable_class_error() -> i64 {
    type_error(
        "__class__ assignment only supported for mutable types or ModuleType subclasses"
            .to_string(),
    )
}

/// The layout components CPython's `compatible_for_assignment` compares: the
/// presence of an instance `__dict__` and the names pinned by `__slots__`
/// across the MRO.
fn class_layout(class: i64) -> Option<(bool, Vec<String>)> {
    let state = value::as_class(class)?;
    let mut slots = Vec::new();
    for current in std::iter::once(class).chain(state.mro.iter().copied()) {
        if let Some(ancestor) = value::as_class(current) {
            slots.extend(ancestor.slots.iter().cloned());
        }
    }
    slots.sort_unstable();
    slots.dedup();
    Some((value::class_has_dict(class), slots))
}

/// `obj.__class__ = new_value` for a class instance (ordinary or exception).
///
/// The target must be a class, both classes must be mutable heap classes with
/// the same layout, and the rebind applies to the live object, so
/// `type(obj)`, `isinstance` and later attribute lookups all observe the new
/// class. Anything else reports CPython's `TypeError` instead of writing a
/// dead `__class__` entry into the instance dictionary.
fn assign_instance_class(obj: i64, old: i64, new_value: i64) -> i64 {
    let new = value::normalize_class_base(new_value);
    if value::as_class(new).is_none() {
        return type_error(format!(
            "__class__ must be set to a class, not '{}' object",
            value::type_name(new_value)
        ));
    }
    // Cached native classes (`int`, `object`, `type`, the container types) are
    // CPython's static types: their instances have a fixed layout and cannot be
    // rebound.
    if value::is_cached_type_class(new) || value::is_cached_type_class(old) {
        return immutable_class_error();
    }
    // A built-in exception instance keeps the C-level layout of its static
    // exception class, so even a Python-class target is rejected.
    if let Some(state) = value::as_exc_instance(obj) {
        if exc::exception_class(state.data.tag) == old {
            return immutable_class_error();
        }
    }
    let (Some(old_layout), Some(new_layout)) = (class_layout(old), class_layout(new)) else {
        return immutable_class_error();
    };
    if old_layout != new_layout {
        let new_name = value::class_display_name(new).unwrap_or("object");
        let old_name = value::class_display_name(old).unwrap_or("object");
        return type_error(format!(
            "__class__ assignment: '{new_name}' object layout differs from '{old_name}'"
        ));
    }
    if rebind_instance_class(obj, new) {
        crate::modules::testinternalcapi::note_rare_set_class();
        NONE
    } else {
        immutable_class_error()
    }
}

/// Rebinds the class edge of a live instance-like value.
///
/// The collector marks the class edge while holding the attribute lock, so the
/// write takes the same lock to keep a concurrent marker from observing a
/// half-published switch.
fn rebind_instance_class(obj: i64, class: i64) -> bool {
    if !value::is_heap(obj) {
        return false;
    }
    let addr = obj & !value::TAG_MASK;
    if addr == 0 {
        return false;
    }
    // SAFETY: the caller resolved `obj` through `instance_class_value`, so it
    // is a live, runtime-owned instance-like value; the kind match below keeps
    // the payload cast type-correct.
    let object = unsafe { &mut *(addr as *mut value::HydroObj) };
    match object.data_mut() {
        value::ObjDataMut::Instance(state) => {
            let state = state as *mut value::InstanceState;
            // SAFETY: `state` points into the payload borrowed above.
            let _guard = unsafe { (*state).lock_attrs() };
            unsafe { (*state).class = class };
            true
        }
        value::ObjDataMut::ExcInstance(state) => {
            let state = state as *mut value::ExcInstanceState;
            // SAFETY: as above.
            let _guard = unsafe { (*state).lock_attrs() };
            unsafe { (*state).class = class };
            true
        }
        _ => false,
    }
}

/// `del obj.name` for modules, class instances and classes.
///
/// Module deletion drops the override (restoring the spec default) or the
/// user module's globals binding. A data descriptor with `__delete__` receives
/// the deletion; otherwise the instance attribute is removed. Class deletion
/// tombstones the name (or drops a runtime assignment). Every other receiver
/// reports `AttributeError`.
///
/// A class-defined `__delattr__` runs first for class instances;
/// `object.__delattr__(...)` is the default deletion below.
pub(crate) fn delete_attr(obj: i64, name: *const u8, name_len: usize) -> i64 {
    let Some(attr) = decode_name(name, name_len) else {
        return attribute_error(obj, "");
    };
    if let Some(class) = value::instance_class_value(obj) {
        if let Some(entry) = instance_attribute_hook(class, "__delattr__") {
            let name_value = value::str_alloc(attr);
            let roots = crate::heap::root_values(&[name_value]);
            let result = call_bound_entry(obj, class, entry, "__delattr__", &[name_value], &[]);
            crate::heap::release_roots(roots);
            return result;
        }
    }
    delete_attr_named(obj, &attr)
}

/// The default `del obj.name` deletion (see [`delete_attr`]).
fn delete_attr_named(obj: i64, attr: &str) -> i64 {
    // Deleting an attribute of a namespace-backed source module drops the
    // binding from the runtime global store, the live `globals()` view and the
    // namespace pairs, exactly like deleting from a module's `__dict__`.
    if value::as_namespace(obj).is_some() {
        if let Some(result) = modules::namespace_module_del_attr(obj, attr) {
            return result;
        }
    }
    // Deleting `defaultdict.default_factory` resets the slot to `None`, like
    // CPython's getset deleter.
    if attr == "default_factory" {
        if let Some(mut state) = value::defaultdict_state_mut(obj) {
            state.factory = NONE;
            return NONE;
        }
    }
    // Deleting a module attribute drops the override (restoring the spec
    // default) or the user module's global binding.
    if let Some(module) = value::as_module(obj) {
        return modules::module_del_attr(module, attr);
    }
    if let Some(result) = exc::exception_delattr(obj, attr) {
        return result;
    }
    // A generator's name slots cannot be deleted; CPython reports the same
    // TypeError its setter uses for a non-string assignment.
    if value::as_fiber(obj).is_some_and(|fiber| fiber.kind == crate::fiber::FiberKind::Generator) {
        if matches!(attr, "__name__" | "__qualname__") {
            return type_error(format!("{attr} must be set to a string object"));
        }
        if matches!(
            attr,
            "gi_running" | "gi_suspended" | "gi_code" | "gi_frame" | "gi_yieldfrom"
        ) {
            return exc::raise_with_message(
                ATTRIBUTE_ERROR,
                &format!("attribute '{attr}' of 'generator' objects is not writable"),
            );
        }
        return exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!(
                "'generator' object has no attribute '{attr}' and no __dict__ for setting new \
                 attributes"
            ),
        );
    }
    if let Some(function) = value::as_function(obj) {
        if matches!(&function.body, value::FunctionBody::BoundMethod { .. }) {
            if attr == "__class__" {
                return type_error(
                    "__class__ assignment only supported for mutable types or ModuleType subclasses"
                        .to_string(),
                );
            }
            return attribute_error(obj, attr);
        }
        if !value::function_has_attributes(obj) {
            return attribute_error(obj, attr);
        }
        return match attr {
            "__name__" | "__qualname__" => {
                type_error(format!("{attr} must be set to a string object"))
            }
            "__type_params__" => type_error("__type_params__ must be set to a tuple".to_string()),
            "__doc__" => {
                value::function_clear_doc(obj);
                NONE
            }
            "__defaults__" => {
                value::function_clear_defaults(obj);
                NONE
            }
            "__kwdefaults__" => {
                value::function_clear_kwdefaults(obj);
                NONE
            }
            "__annotations__" => {
                value::function_clear_annotations(obj);
                NONE
            }
            "__module__" => {
                value::function_clear_module(obj);
                NONE
            }
            "__code__" => type_error("__code__ must be set to a code object".to_string()),
            "__dict__" => type_error("cannot delete __dict__".to_string()),
            _ => {
                if value::function_delattr(obj, attr) {
                    NONE
                } else {
                    attribute_error(obj, attr)
                }
            }
        };
    }
    if value::is_cell(obj) {
        if attr == "cell_contents" {
            value::cell_set(obj, NONE);
            return NONE;
        }
        return attribute_error(obj, attr);
    }
    if let Some(class) = value::instance_class_value(obj) {
        // `del obj.__class__` names a data descriptor's getset; CPython
        // reports `TypeError` rather than `AttributeError` for it.
        if attr == "__class__" {
            return type_error("can't delete __class__ attribute".to_string());
        }
        // `del obj.__dict__` detaches the managed dictionary: the visible
        // attributes are discarded and a later access materialises a fresh
        // empty mapping (CPython's lookup then misses every prior name).
        if attr == "__dict__" {
            if !class_has_instance_dict(class) || !value::instance_delete_dict(obj) {
                return attribute_error(obj, attr);
            }
            return NONE;
        }
        if let Some(entry) = value::class_lookup(class, attr) {
            match &entry {
                value::ClassEntry::Attr(descriptor) => {
                    if let Some(state) = value::as_descriptor(*descriptor) {
                        if state.kind == value::DescriptorKind::Property {
                            let deleter = state.fdel();
                            if deleter == NONE {
                                return property_missing_accessor(class, state, "deleter");
                            }
                            return call_receiver_callable(deleter, obj, class, "property", &[]);
                        }
                    }
                    if descriptor_method(*descriptor, "__delete__").is_some() {
                        if let Some(result) = descriptor_delete(*descriptor, obj, class) {
                            return result;
                        }
                    }
                }
                value::ClassEntry::Method(MethodKind::Property, _) => {
                    // A `@property`-decorated read-only method has no separate
                    // descriptor payload; the owning class supplies the name.
                    let qualname = value::class_qualname(class).map(str::to_string);
                    let message = match qualname {
                        Some(qualname) => format!(
                            "property {} of {} object has no deleter",
                            value::quote_str(attr),
                            value::quote_str(&qualname)
                        ),
                        None => format!("property {} has no deleter", value::quote_str(attr)),
                    };
                    return exc::raise_with_message(ATTRIBUTE_ERROR, &message);
                }
                value::ClassEntry::Method(_, _) => {}
            }
        }
        if value::instance_remove_attr(obj, attr).is_some() {
            return NONE;
        }
        // `del cell.cell_contents` empties a `types.CellType` cell; deleting
        // an already-empty cell is accepted.
        if attr == "cell_contents" && value::instance_class_name(obj) == Some("CellType") {
            return NONE;
        }
        // A class-body name on a slots-only class has no instance storage to
        // delete: CPython reports it as a read-only class attribute.
        if !class_has_instance_dict(class)
            && !class_defines_slot(class, attr)
            && class_defines_attribute(class, attr)
        {
            return instance_read_only_attribute(obj, attr);
        }
        return attribute_error(obj, attr);
    }
    if value::as_class(obj).is_some() {
        if attr == "__flags__" {
            return exc::raise_with_message(ATTRIBUTE_ERROR, "readonly attribute");
        }
        if value::is_cached_type_class(obj) {
            return immutable_type_attribute_error(obj, attr);
        }
        // CPython keeps a deleted abstract name in `__abstractmethods__`
        // until `update_abstractmethods` recomputes the class.
        crate::modules::abc::note_class_deletion(obj, attr);
        if value::class_delete_attr(obj, attr) {
            return NONE;
        }
        return class_attribute_error(obj, attr);
    }
    attribute_error(obj, attr)
}

/// Data attributes and bound methods of `pathlib.Path`.
///
/// Attribute reads of the method names return real bound methods so
/// `getattr(p, "resolve")`, `hasattr` and source evaluated by the runtime
/// compiler (dynamically imported modules) observe CPython's surface; the
/// direct `p.resolve()` call path answers them through [`path_method`].
fn path_attr(obj: i64, attr: &str) -> i64 {
    let Some(state) = value::as_path(obj) else {
        return attribute_error(obj, attr);
    };
    // Copy the receiver's path before any allocation: a reference into a heap
    // object must not be read after an allocation that may collect.
    let path = state.path().to_string();
    match attr {
        "name" | "stem" | "suffix" => {
            let name = path_name(&path);
            let text = match attr {
                "name" => name,
                "stem" => path_stem(&name),
                _ => path_suffix(&name),
            };
            value::str_alloc(text)
        }
        "suffixes" => {
            let names = path_suffixes(&path_name(&path));
            let list = value::list_new(Vec::new());
            let roots = crate::heap::root_values(std::slice::from_ref(&list));
            for name in names {
                let item = value::str_alloc(name);
                container::list_append(list, item);
            }
            crate::heap::release_roots(roots);
            list
        }
        "parent" => value::path_new(path_parent(&path)),
        "path" => value::str_alloc(path),
        // CPython exposes the path methods as bound method attributes. The
        // direct `receiver.method()` call path answers these already, but
        // source evaluated by the runtime compiler (dynamically imported
        // modules) reads the attribute first, so the surface must exist.
        "exists" | "is_file" | "is_dir" | "joinpath" | "as_posix" | "as_uri" | "__fspath__"
        | "absolute" | "resolve" | "stat" | "relative_to" | "rglob" | "glob" | "touch"
        | "read_text" | "write_text" | "read_bytes" | "write_bytes" | "open" | "mkdir"
        | "iterdir" => value::bound_method_new(obj, attr.to_string()),
        _ => attribute_error(obj, attr),
    }
}

/// Data attributes and native methods of `sys.stdin`/`sys.stdout`/`sys.stderr`.
///
/// Method values are real bound methods so `hasattr`, `getattr` and callbacks
/// observe the same surface the direct-call lowering uses. `encoding` is the
/// fixed UTF-8 of Hydro's standard streams; `errors` reflects the last
/// `reconfigure(errors=...)`.
fn std_stream_attr(obj: i64, attr: &str) -> i64 {
    let Some(stream) = value::as_std_stream(obj) else {
        return attribute_error(obj, attr);
    };
    match attr {
        "write" | "flush" | "isatty" | "fileno" | "readline" | "read" | "reconfigure" => {
            value::bound_method_new(obj, attr.to_string())
        }
        "encoding" => value::str_alloc("utf-8".to_string()),
        "errors" => value::str_alloc(stream.errors()),
        "line_buffering" => value::bool_value(false),
        "buffer" => std_stream_buffer(stream.fd()),
        _ => attribute_error(obj, attr),
    }
}

/// Binary buffer behind a standard stream (`sys.stdout.buffer`).
///
/// CPython's standard streams are text wrappers over a binary buffer; tests
/// and libraries write encoded bytes through `sys.stdout.buffer` /
/// `sys.stdin.buffer`. Hydro's standard streams write directly to the
/// descriptor, so the buffer is a binary file over a duplicated descriptor
/// (writes reach the same stream). The object is cached per descriptor, like
/// `sys.stdout` itself, so repeated reads return the same value.
fn std_stream_buffer(fd: i32) -> i64 {
    let (key, path) = match fd {
        0 => ("sys.stdin.buffer", "<stdin>"),
        1 => ("sys.stdout.buffer", "<stdout>"),
        _ => ("sys.stderr.buffer", "<stderr>"),
    };
    if let Some(cached) = crate::core::globals::registry_get(key) {
        return cached;
    }
    #[cfg(unix)]
    {
        // SAFETY: `dup` has no memory-safety preconditions; a failure returns
        // -1, which is reported instead of constructing an invalid file.
        let duplicated = unsafe { libc::dup(fd) };
        if duplicated < 0 {
            return exc::raise_with_message(
                OS_ERROR,
                "buffer: cannot duplicate the standard stream descriptor",
            );
        }
        let buffer = if fd == 0 {
            value::file_new_fd_read(
                path.to_string(),
                duplicated,
                'r',
                true,
                value::FileEncoding::Utf8,
                true,
            )
        } else {
            value::file_new_fd_write(
                path.to_string(),
                duplicated,
                'w',
                true,
                value::FileEncoding::Utf8,
            )
        };
        crate::core::globals::registry_set(key, buffer);
        buffer
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        exc::raise_with_message(
            exc::NOT_IMPLEMENTED_ERROR,
            "standard stream buffers are not available on this platform",
        )
    }
}

/// Data attributes of an open file object.
fn file_attr(obj: i64, attr: &str) -> i64 {
    let Some(file) = value::as_file(obj) else {
        return attribute_error(obj, attr);
    };
    // Snapshot the state before allocating the result.
    let path = file.path().to_string();
    let mode = file.mode();
    let binary = file.binary();
    let closed = file.closed();
    // File methods are real bound attributes, not only entries in the native
    // call dispatch; `getattr(fp, "read")` and `xml.parsers.expat.ParseFile`
    // both read them.
    if matches!(
        attr,
        "close"
            | "read"
            | "readline"
            | "readlines"
            | "write"
            | "writelines"
            | "flush"
            | "tell"
            | "seek"
            | "fileno"
            | "isatty"
            | "__enter__"
            | "__exit__"
    ) || (attr == "readall" && binary)
    {
        return value::bound_method_new(obj, attr.to_string());
    }
    match attr {
        "name" => value::str_alloc(path),
        "mode" => value::str_alloc(format!("{mode}{}", if binary { "b" } else { "" })),
        "closed" => value::bool_value(closed),
        "encoding" => {
            if binary {
                NONE
            } else {
                value::str_alloc("UTF-8".to_string())
            }
        }
        _ => attribute_error(obj, attr),
    }
}

/// Data attributes of a `threading.Thread`.
fn thread_attr(obj: i64, attr: &str) -> i64 {
    let Some(thread) = value::as_thread(obj) else {
        return attribute_error(obj, attr);
    };
    match attr {
        "name" => {
            let name = thread.name.clone();
            value::str_alloc(name)
        }
        "ident" => {
            let id = thread.id.load(Ordering::Acquire);
            if id == 0 {
                NONE
            } else {
                ops::int_result(id)
            }
        }
        // `Thread.daemon`: the flag the constructor or a later assignment
        // stored (`False` by default, inherited from the creating thread when
        // the constructor receives no explicit value).
        "daemon" => value::bool_value(thread.daemon.load(Ordering::Acquire)),
        _ => attribute_error(obj, attr),
    }
}

/// Data attributes of a `multiprocessing.Process`.
fn process_attr(obj: i64, attr: &str) -> i64 {
    let Some(process) = value::as_process(obj) else {
        return attribute_error(obj, attr);
    };
    match attr {
        "name" => {
            let name = process.name.clone();
            value::str_alloc(name)
        }
        "pid" => ops::int_result(process.pid.load(Ordering::Acquire)),
        "exitcode" => match process::process_exitcode(process) {
            Some(code) => ops::int_result(code),
            None => NONE,
        },
        // The runtime always spawns non-daemon processes.
        "daemon" => value::FALSE,
        _ => attribute_error(obj, attr),
    }
}

/// Decodes the method name. `None` covers `NULL`, empty and non-UTF-8 names,
/// all of which surface as an `AttributeError` on the receiver.
fn decode_name(ptr: *const u8, len: usize) -> Option<String> {
    if ptr.is_null() || len == 0 || len > isize::MAX as usize {
        return None;
    }
    // SAFETY: ABI contract: `ptr..ptr+len` is readable; length checked above.
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    std::str::from_utf8(bytes).ok().map(str::to_owned)
}

/// Copies the argument vector, rejecting `argc > 0` with a `NULL` buffer
/// instead of dereferencing it.
fn copy_args(argc: usize, argv: *const i64) -> Option<Vec<i64>> {
    if argc == 0 {
        return Some(Vec::new());
    }
    if argv.is_null() || argc > isize::MAX as usize / std::mem::size_of::<i64>() {
        return None;
    }
    // SAFETY: the ABI contract requires `argc` readable tagged values.
    Some(unsafe { std::slice::from_raw_parts(argv, argc) }.to_vec())
}

fn type_error(message: String) -> i64 {
    exc::raise_with_message(TYPE_ERROR, &message)
}

fn attribute_error(obj: i64, method: &str) -> i64 {
    exc::raise_with_message(
        ATTRIBUTE_ERROR,
        &format!(
            "'{}' object has no attribute '{}'",
            value::type_name_of(obj),
            method
        ),
    )
}

/// `AttributeError` for a missing attribute of a class object.
///
/// CPython reports the receiver as `type object 'A'`; the instance wording
/// (`'A' object ...`) belongs to an instance of the class.
fn class_attribute_error(class: i64, attr: &str) -> i64 {
    exc::raise_with_message(
        ATTRIBUTE_ERROR,
        &format!(
            "type object '{}' has no attribute '{}'",
            value::class_display_name(class).unwrap_or("type"),
            attr
        ),
    )
}

/// `AttributeError` for a missing instance attribute of a slots-only class.
///
/// CPython appends the "no `__dict__`" clause only when the receiver's type
/// uses the generic `tp_setattro`; a class that overrides `__setattr__` (so
/// the receiver type's slot is the generic dispatcher) reports the plain
/// wording even when the assignment reaches `object.__setattr__` through
/// `super()`.
fn instance_setattr_missing(obj: i64, class: i64, attr: &str) -> i64 {
    let name = value::instance_class_name(obj).unwrap_or("object");
    let generic_setattr =
        value::class_lookup_owner(class, "__setattr__").is_none_or(value::is_object_class);
    if !class_has_instance_dict(class) && generic_setattr {
        return exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!(
                "'{name}' object has no attribute '{attr}' and no __dict__ for setting new attributes"
            ),
        );
    }
    exc::raise_with_message(
        ATTRIBUTE_ERROR,
        &format!("'{name}' object has no attribute '{attr}'"),
    )
}

/// `AttributeError` for a class-body attribute a slots-only instance cannot
/// shadow (`'B' object attribute 'y' is read-only`).
fn instance_read_only_attribute(obj: i64, attr: &str) -> i64 {
    let name = value::instance_class_name(obj).unwrap_or("object");
    exc::raise_with_message(
        ATTRIBUTE_ERROR,
        &format!("'{name}' object attribute '{attr}' is read-only"),
    )
}

/// `PyObject_IsTrue` for a value: runs a user instance's `__bool__`, then
/// `__len__`, and leaves a raised exception pending instead of falling back to
/// the infallible [`value::truthy`] used for internal dispatch decisions.
pub(crate) fn truth_test(v: i64) -> bool {
    if value::as_instance(v).is_some() {
        if let Some(result) = ops::instance_method_call(v, "__bool__", &[v]) {
            if exc::pending() {
                return false;
            }
            return match result {
                value::TRUE => true,
                value::FALSE => false,
                other => {
                    type_error(format!(
                        "__bool__ should return bool, returned {}",
                        value::type_name(other)
                    ));
                    false
                }
            };
        }
        if let Some(result) = ops::instance_method_call(v, "__len__", &[v]) {
            if exc::pending() {
                return false;
            }
            if let Some(length) = value::as_integer(result) {
                return length != 0;
            }
            if let Some(length) = value::as_bigint(result) {
                return length.sign() != Sign::NoSign;
            }
            type_error(format!(
                "'{}' object cannot be interpreted as an integer",
                value::type_name(result)
            ));
            return false;
        }
    }
    value::truthy(v)
}

/// `_PyObject_IsAbstract`: the boolean `obj.__isabstractmethod__`, with a
/// missing attribute read as `False` and a raising truth test propagated.
pub(crate) fn abstract_flag(obj: i64) -> i64 {
    let flag = getattr_named(obj, "__isabstractmethod__");
    if exc::pending() {
        if exc::pending_tag() != ATTRIBUTE_ERROR as i64 {
            return NONE;
        }
        exc::clear();
        return value::FALSE;
    }
    let result = truth_test(flag);
    if exc::pending() {
        return NONE;
    }
    value::bool_value(result)
}

/// Checks `argc` against `min..=max`.
///
/// The exact-arity form uses the receiver prefix (`list.append() takes
/// exactly one argument (0 given)`); the optional range form follows
/// CPython's unprefixed wording (`pop() takes at most 1 argument (2 given)`).
fn check_arity(recv: &str, method: &str, argc: usize, min: usize, max: usize) -> Option<i64> {
    if argc >= min && argc <= max {
        return None;
    }
    if min == max {
        let message = match min {
            0 => format!("{recv}.{method}() takes no arguments ({argc} given)"),
            1 => format!("{recv}.{method}() takes exactly one argument ({argc} given)"),
            n => format!("{recv}.{method}() takes exactly {n} arguments ({argc} given)"),
        };
        return Some(type_error(message));
    }
    if argc < min {
        Some(type_error(format!(
            "{method}() takes at least {min} {} ({argc} given)",
            plural(min)
        )))
    } else {
        Some(type_error(format!(
            "{method}() takes at most {max} {} ({argc} given)",
            plural(max)
        )))
    }
}

fn plural(n: usize) -> &'static str {
    if n == 1 {
        "argument"
    } else {
        "arguments"
    }
}

/// Clones a string argument, reporting a `TypeError` naming the 1-based
/// argument position otherwise.
fn str_arg(method: &str, position: usize, v: i64) -> Result<String, i64> {
    match value::as_str(v) {
        Some(s) => Ok(s.to_string()),
        None => Err(type_error(format!(
            "{method}() argument {position} must be str, not {}",
            value::type_name(v)
        ))),
    }
}

/// Resolves a `str.startswith`/`str.endswith` prefix argument: one `str` or a
/// tuple of `str`s (CPython's `PyUnicode_Tailmatch` surface).
fn str_prefixes(method: &str, v: i64) -> Result<Vec<String>, i64> {
    if let Some(text) = value::as_str(v) {
        return Ok(vec![text.to_string()]);
    }
    if let Some(items) = value::as_tuple(v) {
        let mut prefixes = Vec::with_capacity(items.len());
        for &item in items {
            let Some(text) = value::as_str(item) else {
                return Err(type_error(format!(
                    "tuple for {method} must only contain str, not {}",
                    value::type_name(item)
                )));
            };
            prefixes.push(text.to_string());
        }
        return Ok(prefixes);
    }
    Err(type_error(format!(
        "{method} first arg must be str or a tuple of str, not {}",
        value::type_name(v)
    )))
}

/// Decodes an integer argument, rejecting non-integers like CPython.
fn int_arg(v: i64) -> Result<i64, i64> {
    value::as_integer(v).ok_or_else(|| {
        type_error(format!(
            "'{}' object cannot be interpreted as an integer",
            value::type_name(v)
        ))
    })
}

/// Converts a `seek` offset or whence: a heap `BigInt` is a real integer but
/// cannot fit the OS position type, so it raises `OverflowError` (which
/// `plistlib` wraps in `InvalidFileException`) rather than `TypeError`.
fn seek_int_arg(v: i64) -> Result<i64, i64> {
    if let Some(integer) = value::as_integer(v) {
        return Ok(integer);
    }
    if value::as_bigint(v).is_some() {
        return Err(exc::raise_with_message(
            OVERFLOW_ERROR,
            "Python int too large to convert to C ssize_t",
        ));
    }
    int_arg(v)
}

/// Resolves an optional `start`/`end` bound of a searching method to an
/// offset in `0..=length`.
///
/// `NONE` means "omitted" and yields `default`; integers follow
/// `slice.indices` semantics, counting negative values from the end and
/// clamping out-of-range values instead of raising. Every other value raises
/// the same `TypeError` as CPython.
fn slice_bound(arg: i64, length: usize, default: usize) -> Result<usize, i64> {
    if arg == NONE {
        return Ok(default);
    }
    let Some(index) = value::as_integer(arg) else {
        // CPython clips huge `__index__` results instead of rejecting them.
        if let Some(big) = value::as_bigint(arg) {
            return Ok(if big.sign() == Sign::Minus { 0 } else { length });
        }
        return Err(type_error(
            "slice indices must be integers or None or have an __index__ method".to_string(),
        ));
    };
    let limit = i64::try_from(length).unwrap_or(i64::MAX);
    let index = if index < 0 {
        index.saturating_add(limit)
    } else {
        index
    };
    // `clamp` leaves a non-negative value that always fits `usize`.
    Ok(index.clamp(0, limit) as usize)
}

/// Result of `str.find`/`rfind`/`index`/`rindex`: a 1-based-style position or
/// `-1` for the search methods, `ValueError` for the raising ones.
fn str_search_result(method: &str, position: i64) -> i64 {
    if position < 0 && matches!(method, "index" | "rindex") {
        return exc::raise_with_message(VALUE_ERROR, "substring not found");
    }
    ops::int_result(position)
}

/// Returns the byte offset of the `index`-th character of `text`, or the
/// byte length when `index` is past the end.
fn char_offset(text: &str, index: usize) -> usize {
    text.char_indices()
        .nth(index)
        .map_or(text.len(), |(byte, _)| byte)
}

// int

/// Whether `obj` is the `int` builtin *type* value.
///
/// Builtin types are plain builtin function values at runtime (`int` is the
/// `Builtin::Int` function), so `int.from_bytes(...)` reaches [`call`] with a
/// function receiver instead of a class object. The class-level method table
/// here covers `int`; `type` has its own table in [`type_class_method`], and
/// every other builtin function value keeps the plain function attribute
/// surface.
fn is_builtin_int_type(obj: i64) -> bool {
    let Some(function) = value::as_function(obj) else {
        return false;
    };
    matches!(
        &function.body,
        value::FunctionBody::Builtin(hydro_ir::Builtin::Int)
    )
}

/// Canonical compiler builtin value of a `builtins`-module type spelling.
///
/// `builtins.str` is a native module function value while the compiler
/// spelling `str` is a `Builtin` function value; both name the same type. The
/// type-level dispatchers only recognise the latter, so the module spelling is
/// mapped to it before dispatch. Every other receiver is returned unchanged.
fn canonical_builtin_type(obj: i64) -> i64 {
    let Some(function) = value::as_function(obj) else {
        return obj;
    };
    let value::FunctionBody::Native {
        module: "builtins",
        name,
    } = &function.body
    else {
        return obj;
    };
    let Some(builtin) = hydro_ir::Builtin::from_name(name) else {
        return obj;
    };
    if value::is_builtin_type(&builtin) {
        value::builtin_function_new(builtin)
    } else {
        obj
    }
}

/// Whether `obj` is the `bytes` builtin *type* value.
///
/// Like `int`, `bytes` is a builtin function value at runtime, so
/// `bytes.fromhex(...)` reaches [`call`] with the function as the receiver.
fn is_builtin_bytes_type(obj: i64) -> bool {
    let Some(function) = value::as_function(obj) else {
        return false;
    };
    matches!(
        &function.body,
        value::FunctionBody::Builtin(hydro_ir::Builtin::Bytes)
    )
}

/// Whether `obj` is the `super` builtin type value.
fn is_builtin_super(obj: i64) -> bool {
    let Some(function) = value::as_function(obj) else {
        return false;
    };
    matches!(
        &function.body,
        value::FunctionBody::Builtin(hydro_ir::Builtin::Super)
            | value::FunctionBody::Native {
                module: "builtins",
                name: "super"
            }
    )
}

/// Whether `obj` is the `float` builtin *type* value.
///
/// Like `int` and `bytes`, `float` is a builtin function value at runtime, so
/// `float.fromhex(...)` reaches [`call`] with the function as the receiver.
fn is_builtin_float_type(obj: i64) -> bool {
    let Some(function) = value::as_function(obj) else {
        return false;
    };
    matches!(
        &function.body,
        value::FunctionBody::Builtin(hydro_ir::Builtin::Float)
    )
}

/// Whether `obj` is the `dict` builtin *type* value.
///
/// `dict` is a builtin function value at runtime, so `dict.__getitem__(m, k)`
/// reaches [`call`] with the function as the receiver; the mapping operand is
/// the explicit first argument.
fn is_builtin_dict_type(obj: i64) -> bool {
    let Some(function) = value::as_function(obj) else {
        return false;
    };
    matches!(
        &function.body,
        value::FunctionBody::Builtin(hydro_ir::Builtin::Dict)
    )
}

/// Class-level methods reached through the `type` builtin value.
///
/// `type` is both the metaclass of every class and a builtin function value at
/// runtime, so a metaclass calling `type.__new__(...)` or a typing stub calling
/// `type.__subclasscheck__(...)` arrives here. The operations are the C-level
/// type checks and constructors: class creation with an explicit metaclass,
/// `issubclass`/`isinstance`, hashing and the MRO.
fn type_class_method(obj: i64, method: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    match method {
        "__new__" => {
            // `type.__new__` is a static method: its first argument is the
            // metatype, followed by exactly `name`, `bases` and `namespace`.
            // CPython counts the three class arguments, not the metatype, so
            // the diagnostic reports the supplied count minus one.
            if args.is_empty() {
                return type_error("type.__new__(): not enough arguments".to_string());
            }
            if args.len() != 4 {
                return type_error(format!(
                    "type.__new__() takes exactly 3 arguments ({} given)",
                    args.len().saturating_sub(1)
                ));
            }
            // Class-header keywords belong to the new class's
            // `__init_subclass__`: CPython's `type.__new__` calls that hook
            // with `**kwds` after `__set_name__`. A metaclass written in
            // Python (`abc.ABCMeta.__new__`) forwards the header through
            // `super().__new__(mcls, name, bases, ns, **kwds)`, so dropping
            // them here would lose the class statement's keywords.
            value::type_new_with_keywords(args[0], args[1], args[2], args[3], keywords)
        }
        "__call__" => {
            let Some(&callable) = args.first() else {
                return type_error(
                    "descriptor '__call__' of 'type' object needs an argument".to_string(),
                );
            };
            // The slot wrapper requires the receiver to be a type object; the
            // call itself then uses the original spelling (`int`, not the
            // native class object that `normalize_class_base` returns).
            if value::as_class(value::normalize_class_base(callable)).is_none() {
                return type_error(format!(
                    "descriptor '__call__' requires a 'type' object but received a '{}'",
                    value::type_name(callable)
                ));
            }
            // `type.__call__` is `type_call`: it constructs the class through
            // `__new__`/`__init__` and never re-enters a metaclass `__call__`
            // override. `super().__call__()` resolves to this entry too.
            let _bypass = TypeCallBypass::enter(callable);
            let rest = &args[1..];
            if keywords.is_empty() {
                builtins::call(callable, rest.len(), rest.as_ptr())
            } else {
                let roots_source: Vec<i64> = keywords.iter().map(|(_, item)| *item).collect();
                let roots = crate::heap::root_values(&roots_source);
                let mut pairs: Vec<i64> = Vec::with_capacity(keywords.len() * 2);
                for (name, item) in keywords {
                    pairs.push(value::str_alloc(name.clone()));
                    pairs.push(*item);
                }
                let result = builtins::call_kw(
                    callable,
                    rest.len(),
                    rest.as_ptr(),
                    keywords.len(),
                    pairs.as_ptr(),
                );
                crate::heap::release_roots(roots);
                result
            }
        }
        "__subclasscheck__" => {
            if let Some(err) = check_arity("type", method, args.len(), 2, 2) {
                return err;
            }
            if let Some(err) = reject_method_keywords(method, keywords) {
                return err;
            }
            let Some(class) = type_class_operand(args[0], method) else {
                return NONE;
            };
            let subclass = value::normalize_class_base(args[1]);
            builtins::issubclass(subclass, class)
        }
        "__instancecheck__" => {
            if let Some(err) = check_arity("type", method, args.len(), 2, 2) {
                return err;
            }
            if let Some(err) = reject_method_keywords(method, keywords) {
                return err;
            }
            let Some(class) = type_class_operand(args[0], method) else {
                return NONE;
            };
            let instance = args[1];
            builtins::isinstance(instance, class)
        }
        "__hash__" => {
            if let Some(err) = check_arity("type", method, args.len(), 1, 1) {
                return err;
            }
            if let Some(err) = reject_slot_keywords(method, keywords) {
                return err;
            }
            // `type.__hash__` is `object.__hash__`: the generic identity hash
            // of any operand, bypassing a type-specific `__hash__` and never
            // rejecting an unhashable value.
            ops::int_result((container::identity_hash(args[0]) >> 4) as i64)
        }
        "mro" => {
            if let Some(err) = check_arity("type", method, args.len(), 1, 1) {
                return err;
            }
            if let Some(err) = reject_method_keywords(method, keywords) {
                return err;
            }
            let Some(class) = type_class_operand(args[0], method) else {
                return NONE;
            };
            value::list_new(value::class_mro(class))
        }
        "__repr__" => {
            if let Some(err) = check_arity("type", method, args.len(), 1, 1) {
                return err;
            }
            if let Some(err) = reject_slot_keywords(method, keywords) {
                return err;
            }
            let Some(class) = type_slot_operand(args[0], method) else {
                return NONE;
            };
            value::str_alloc(value::repr(class))
        }
        "__prepare__" => {
            // `type.__prepare__` is a classmethod that ignores its arguments;
            // CPython returns an empty dict for any header.
            let _ = (args, keywords);
            value::dict_new(Vec::new())
        }
        "__getattribute__" => {
            if let Some(err) = check_arity("type", method, args.len(), 2, 2) {
                return err;
            }
            if let Some(err) = reject_slot_keywords(method, keywords) {
                return err;
            }
            let Some(class) = type_slot_operand(args[0], method) else {
                return NONE;
            };
            let Some(name) = value::as_str(args[1]) else {
                return type_error(format!(
                    "attribute name must be string, not '{}'",
                    value::type_name(args[1])
                ));
            };
            getattr(class, name.as_ptr(), name.len())
        }
        // `type.__setattr__(cls, name, value)`: the metaclass's assignment
        // slot. A heap class stores the value in its runtime overlay; the
        // cached native type objects are immutable in CPython.
        "__setattr__" => {
            if args.len() != 3 {
                return type_error(format!(
                    "__setattr__ expected 2 arguments, got {}",
                    args.len().saturating_sub(1)
                ));
            }
            if let Some(err) = reject_slot_keywords(method, keywords) {
                return err;
            }
            let Some(class) = type_slot_operand(args[0], method) else {
                return NONE;
            };
            let Some(name) = value::as_str(args[1]) else {
                return type_error(format!(
                    "attribute name must be string, not '{}'",
                    value::type_name(args[1])
                ));
            };
            if value::is_cached_type_class(class) {
                return immutable_type_attribute_error(class, name);
            }
            setattr_named(class, name, args[2])
        }
        // `type.__delattr__(cls, name)`: CPython reports the immutable-type
        // error with "set" wording for both operations.
        "__delattr__" => {
            if args.len() != 2 {
                return type_error(format!(
                    "expected 1 argument, got {}",
                    args.len().saturating_sub(1)
                ));
            }
            if let Some(err) = reject_slot_keywords(method, keywords) {
                return err;
            }
            let Some(class) = type_slot_operand(args[0], method) else {
                return NONE;
            };
            let Some(name) = value::as_str(args[1]) else {
                return type_error(format!(
                    "attribute name must be string, not '{}'",
                    value::type_name(args[1])
                ));
            };
            if value::is_cached_type_class(class) {
                return immutable_type_attribute_error(class, name);
            }
            delete_attr_named(class, name)
        }
        _ => attribute_error(obj, method),
    }
}

/// `TypeError` for an assignment to a cached native type object, whose
/// attributes are immutable in CPython.
fn immutable_type_attribute_error(class: i64, name: &str) -> i64 {
    type_error(format!(
        "cannot set '{name}' attribute of immutable type '{}'",
        value::class_display_name(class).unwrap_or("type")
    ))
}

/// Resolves a `type` class-method operand to a class, reporting CPython's
/// descriptor error for non-class values.
fn type_class_operand(operand: i64, method: &str) -> Option<i64> {
    let class = value::normalize_class_base(operand);
    if value::as_class(class).is_some() {
        Some(class)
    } else {
        type_error(format!(
            "descriptor '{method}' for 'type' objects doesn't apply to a '{}' object",
            value::type_name(operand)
        ));
        None
    }
}

/// Resolves the operand of a `type` slot wrapper (`__repr__`,
/// `__getattribute__`), which reports the missing receiver with the slot
/// wrapper wording rather than the method-descriptor one.
fn type_slot_operand(operand: i64, method: &str) -> Option<i64> {
    let class = value::normalize_class_base(operand);
    if value::as_class(class).is_some() {
        Some(class)
    } else {
        type_error(format!(
            "descriptor '{method}' requires a 'type' object but received a '{}'",
            value::type_name(operand)
        ));
        None
    }
}

/// Rejects keyword arguments for a `type` method that declares none.
fn reject_method_keywords(method: &str, keywords: &[(String, i64)]) -> Option<i64> {
    (!keywords.is_empty())
        .then(|| type_error(format!("type.{method}() takes no keyword arguments")))
}

/// Rejects keyword arguments for a `type` slot wrapper, which reports the
/// wrapper rather than the `type` method in its diagnostic.
fn reject_slot_keywords(method: &str, keywords: &[(String, i64)]) -> Option<i64> {
    (!keywords.is_empty())
        .then(|| type_error(format!("wrapper {method}() takes no keyword arguments")))
}

/// Whether `obj` is the `type` builtin value.
fn is_builtin_type_type(obj: i64) -> bool {
    let Some(function) = value::as_function(obj) else {
        return false;
    };
    matches!(
        &function.body,
        value::FunctionBody::Builtin(hydro_ir::Builtin::Type)
    )
}

/// Whether `obj` is an integer value (`int`, `bool` or a heap `BigInt`).
fn is_integer_value(obj: i64) -> bool {
    value::as_integer(obj).is_some() || value::is_bigint(obj)
}

/// CPython's accepted `byteorder` spellings.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ByteOrder {
    Big,
    Little,
}

/// Validates the `byteorder` argument shared by `int.from_bytes` and
/// `int.to_bytes`. A missing argument defaults to `'big'`; a non-string is a
/// `TypeError`, an unknown spelling a `ValueError`, exactly like CPython.
fn byte_order(method: &str, argument: Option<i64>) -> Result<ByteOrder, i64> {
    let Some(argument) = argument else {
        return Ok(ByteOrder::Big);
    };
    let Some(text) = value::as_str(argument) else {
        return Err(type_error(format!(
            "{method}() argument 'byteorder' must be str, not {}",
            value::type_name(argument)
        )));
    };
    match text {
        "big" => Ok(ByteOrder::Big),
        "little" => Ok(ByteOrder::Little),
        _ => Err(exc::raise_with_message(
            VALUE_ERROR,
            "byteorder must be either 'little' or 'big'",
        )),
    }
}

/// Binds the positional-or-keyword prefix (`params`) and the keyword-only
/// `signed` flag shared by `int.from_bytes` and `int.to_bytes`.
///
/// Returns the slots in parameter order (missing slots stay `None`) and the
/// truthiness of `signed`.
fn int_bytes_arguments(
    method: &str,
    params: &[&str],
    args: &[i64],
    keywords: &[(String, i64)],
) -> Result<(Vec<Option<i64>>, bool), i64> {
    if args.len() > params.len() {
        return Err(type_error(format!(
            "{method}() takes at most {} positional {} ({} given)",
            params.len(),
            plural(params.len()),
            args.len()
        )));
    }
    let mut slots = vec![None; params.len()];
    for (index, argument) in args.iter().enumerate() {
        slots[index] = Some(*argument);
    }
    let mut signed = None;
    for (name, argument) in keywords {
        if name.as_str() == "signed" {
            if signed.is_some() {
                return Err(type_error(format!(
                    "{method}() got multiple values for argument 'signed'"
                )));
            }
            signed = Some(*argument);
            continue;
        }
        let Some(index) = params.iter().position(|param| *param == name.as_str()) else {
            return Err(type_error(format!(
                "{method}() got an unexpected keyword argument '{name}'"
            )));
        };
        if slots[index].is_some() {
            return Err(type_error(format!(
                "{method}() got multiple values for argument '{name}'"
            )));
        }
        slots[index] = Some(*argument);
    }
    Ok((slots, signed.is_some_and(value::truthy)))
}

/// Copies the payload of an `int.from_bytes` operand.
///
/// CPython accepts any buffer-protocol value (`bytes`, `bytearray`,
/// `memoryview`) *or* an iterable of integers; a `str` is explicitly not a
/// byte source even though it is iterable. Elements are converted like
/// `bytes(...)` and must fit one byte.
fn buffer_bytes(object: i64) -> Result<Vec<u8>, i64> {
    if let Some(bytes) = value::as_bytes(object) {
        return Ok(bytes.to_vec());
    }
    if let Some(view) = value::as_memoryview(object) {
        return value::memoryview_bytes(view)
            .map_err(|message| exc::raise_with_message(VALUE_ERROR, message));
    }
    if value::as_str(object).is_some() {
        return Err(type_error(
            "cannot convert 'str' object to bytes".to_string(),
        ));
    }
    let iterator = crate::iter::iter_new(object);
    if exc::pending() {
        // Replace the iterator protocol's diagnostic with the constructor's
        // wording, exactly like `bytes(non_iterable)`.
        exc::clear();
        return Err(type_error(format!(
            "cannot convert '{}' object to bytes",
            value::type_name(object)
        )));
    }
    let mut data = Vec::new();
    loop {
        let mut item = NONE;
        let produced = crate::iter::iter_next(iterator, &mut item);
        if exc::pending() {
            return Err(NONE);
        }
        if produced == 0 {
            break;
        }
        let Some(byte) = value::as_integer(item) else {
            if value::is_bigint(item) {
                // A magnitude outside the tagged width is definitely not a
                // byte value.
                return Err(exc::raise_with_message(
                    VALUE_ERROR,
                    "bytes must be in range(0, 256)",
                ));
            }
            return Err(type_error(format!(
                "'{}' object cannot be interpreted as an integer",
                value::type_name(item)
            )));
        };
        if !(0..=255).contains(&byte) {
            return Err(exc::raise_with_message(
                VALUE_ERROR,
                "bytes must be in range(0, 256)",
            ));
        }
        if data.len() >= builtins::MAX_BYTES_ALLOC {
            return Err(exc::raise_with_message(
                VALUE_ERROR,
                "bytes length exceeds the runtime allocation limit",
            ));
        }
        data.push(byte as u8);
    }
    Ok(data)
}

/// `int.from_bytes(bytes_like | iterable, byteorder='big', *, signed=False)`.
///
/// The operand is either a buffer-protocol value or any iterable of
/// byte-valued integers (a mapping contributes its keys), matching CPython.
/// The result keeps Python's arbitrary precision: the bytes are decoded as a
/// `BigInt` and allocated through [`value::bigint_new`], which tags the value
/// when it fits. `signed` selects two's-complement sign extension.
fn int_from_bytes(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let (slots, signed) =
        match int_bytes_arguments("from_bytes", &["bytes", "byteorder"], args, keywords) {
            Ok(bound) => bound,
            Err(err) => return err,
        };
    let Some(data) = slots[0] else {
        return type_error("from_bytes() missing required argument 'bytes' (pos 1)".to_string());
    };
    let order = match byte_order("from_bytes", slots[1]) {
        Ok(order) => order,
        Err(err) => return err,
    };
    let data = match buffer_bytes(data) {
        Ok(data) => data,
        Err(err) => return err,
    };
    let number = match (order, signed) {
        (ByteOrder::Big, false) => BigInt::from_bytes_be(Sign::Plus, &data),
        (ByteOrder::Little, false) => BigInt::from_bytes_le(Sign::Plus, &data),
        (ByteOrder::Big, true) => BigInt::from_signed_bytes_be(&data),
        (ByteOrder::Little, true) => BigInt::from_signed_bytes_le(&data),
    };
    value::bigint_new(number)
}

/// `int.to_bytes(length=1, byteorder='big', *, signed=False)`.
///
/// The magnitude is encoded big-endian, two's-complemented for negative
/// numbers and reversed for `'little'`. Values that do not fit `length` bytes
/// report `OverflowError`, matching CPython's range rules.
fn int_to_bytes(obj: i64, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let (slots, signed) =
        match int_bytes_arguments("to_bytes", &["length", "byteorder"], args, keywords) {
            Ok(bound) => bound,
            Err(err) => return err,
        };
    let length = match slots[0] {
        None => 1,
        Some(argument) => match value::to_bigint(argument) {
            Some(number) => match i64::try_from(&number) {
                Ok(length) => length,
                Err(_) => {
                    return exc::raise_with_message(
                        OVERFLOW_ERROR,
                        "Python int too large to convert to C ssize_t",
                    )
                }
            },
            None => {
                return type_error(format!(
                    "'{}' object cannot be interpreted as an integer",
                    value::type_name(argument)
                ))
            }
        },
    };
    if length < 0 {
        return exc::raise_with_message(VALUE_ERROR, "length argument must be non-negative");
    }
    if length > builtins::MAX_BYTES_ALLOC as i64 {
        return exc::raise_with_message(
            VALUE_ERROR,
            "bytes length exceeds the runtime allocation limit",
        );
    }
    let length = length as usize;
    let order = match byte_order("to_bytes", slots[1]) {
        Ok(order) => order,
        Err(err) => return err,
    };
    let Some(number) = value::to_bigint(obj) else {
        return type_error("descriptor 'to_bytes' requires an 'int' object".to_string());
    };
    let sign = number.sign();
    // `BigUint::to_bytes_be` pads zero to `[0]`; an empty magnitude is the
    // correct starting point for the zero value.
    let magnitude = if sign == Sign::NoSign {
        Vec::new()
    } else {
        number.magnitude().to_bytes_be()
    };
    let top = magnitude.first().copied().unwrap_or(0);
    // Zero fits every length, including zero.
    if sign != Sign::NoSign {
        if signed {
            let fits = if sign == Sign::Minus {
                // The most negative representable value is `-2^(8*length-1)`,
                // whose magnitude is `0x80` followed by zeros.
                magnitude.len() < length
                    || (magnitude.len() == length
                        && (top < 0x80
                            || (top == 0x80 && magnitude[1..].iter().all(|&byte| byte == 0))))
            } else {
                magnitude.len() < length || (magnitude.len() == length && top < 0x80)
            };
            if !fits {
                return exc::raise_with_message(OVERFLOW_ERROR, "int too big to convert");
            }
        } else if sign == Sign::Minus {
            return exc::raise_with_message(
                OVERFLOW_ERROR,
                "can't convert negative int to unsigned",
            );
        } else if magnitude.len() > length {
            return exc::raise_with_message(OVERFLOW_ERROR, "int too big to convert");
        }
    }
    let mut encoded = vec![0u8; length];
    let pad = length - magnitude.len();
    encoded[pad..].copy_from_slice(&magnitude);
    if sign == Sign::Minus {
        // Two's complement of the zero-padded magnitude: `0xFF` padding above
        // the magnitude becomes the sign extension.
        for byte in encoded.iter_mut() {
            *byte = !*byte;
        }
        let mut carry = true;
        for byte in encoded.iter_mut().rev() {
            if !carry {
                break;
            }
            let (sum, overflow) = byte.overflowing_add(1);
            *byte = sum;
            carry = overflow;
        }
    }
    if order == ByteOrder::Little {
        encoded.reverse();
    }
    value::bytes_new(encoded)
}

/// `(n).bit_length()`: the number of bits needed for the absolute value; `0`
/// for zero. Works for tagged integers, `bool` and heap `BigInt` values.
fn int_bit_length(obj: i64, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if let Some(err) = check_arity("int", "bit_length", args.len(), 0, 0) {
        return err;
    }
    if !keywords.is_empty() {
        return type_error("bit_length() takes no keyword arguments".to_string());
    }
    match value::to_bigint(obj) {
        Some(number) => ops::int_result(number.bits() as i64),
        None => type_error("descriptor 'bit_length' requires an 'int' object".to_string()),
    }
}

/// Class-level methods reached through the `int` builtin type value.
///
/// `from_bytes` is the classmethod CPython exposes on the type; `to_bytes` and
/// `bit_length` are additionally callable unbound (`int.to_bytes(n, ...)`), so
/// the first positional argument supplies the receiver.
fn int_class_method(obj: i64, method: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    match method {
        "from_bytes" => int_from_bytes(args, keywords),
        "to_bytes" | "bit_length" | "__index__" => {
            let Some((receiver, rest)) = args.split_first() else {
                return type_error(format!("unbound method int.{method}() needs an argument"));
            };
            int_method(*receiver, method, rest, keywords)
        }
        // `int.__lt__(a, b)` is a slot wrapper: it compares the operands with
        // *int's* semantics, ignoring a subclass's own `__lt__`.
        "__lt__" | "__le__" | "__gt__" | "__ge__" | "__eq__" | "__ne__" => {
            crate::core::sort::int_comparison_descriptor(method, args, keywords)
        }
        // Every other slot is the unbound descriptor: `int.__abs__(n)`,
        // `int.__add__(a, b)`. The first positional argument is the receiver.
        _ => {
            if builtin_type_method_names("int").is_some_and(|names| names.contains(&method)) {
                let Some((&receiver, rest)) = args.split_first() else {
                    return type_error(format!(
                        "descriptor '{method}' of 'int' object needs an argument"
                    ));
                };
                return int_method(receiver, method, rest, keywords);
            }
            attribute_error(obj, method)
        }
    }
}

/// Instance methods of integer values.
fn int_method(obj: i64, method: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    match method {
        // `(2).__float__()`: an explicit conversion to the nearest `f64`; a
        // magnitude beyond the `f64` range raises `OverflowError`.
        "__float__" => {
            if let Some(err) = check_arity("int", method, args.len(), 0, 0) {
                return err;
            }
            if !keywords.is_empty() {
                return type_error("__float__() takes no keyword arguments".to_string());
            }
            if let Some(number) = value::as_integer(obj) {
                return value::float_new(number as f64);
            }
            match value::to_bigint(obj).and_then(|n| value::bigint_to_f64(&n)) {
                Some(number) => value::float_new(number),
                None => crate::exc::raise_with_message(
                    crate::exc::OVERFLOW_ERROR,
                    "int too large to convert to float",
                ),
            }
        }
        "to_bytes" => int_to_bytes(obj, args, keywords),
        "bit_length" => int_bit_length(obj, args, keywords),
        "__index__" => int_index(obj, args, keywords),
        "__round__" => int_round(obj, args, keywords),
        // `(1).__lt__(2)` binds the receiver and delegates to the same slot
        // wrapper as the type-level spelling.
        "__lt__" | "__le__" | "__gt__" | "__ge__" | "__eq__" | "__ne__" => {
            crate::core::sort::int_comparison_instance(method, obj, args, keywords)
        }
        // `numbers.Integral.conjugate()`: an integer is its own conjugate;
        // `bool` answers the plain `int` value, like CPython.
        "conjugate" => {
            if let Some(err) = check_arity("int", method, args.len(), 0, 0) {
                return err;
            }
            if !keywords.is_empty() {
                return type_error("conjugate() takes no keyword arguments".to_string());
            }
            if obj == value::TRUE || obj == value::FALSE {
                ops::int_result(value::as_integer(obj).unwrap_or(0))
            } else {
                obj
            }
        }
        // Every integer (including `bool`) is integral.
        "is_integer" => {
            if let Some(err) = check_arity("int", method, args.len(), 0, 0) {
                return err;
            }
            if !keywords.is_empty() {
                return type_error("is_integer() takes no keyword arguments".to_string());
            }
            value::TRUE
        }
        "__abs__" => {
            if let Some(err) = check_arity("int", method, args.len(), 0, 0) {
                return err;
            }
            builtins::call_builtin(hydro_ir::Builtin::Abs, 1, &obj as *const i64)
        }
        "__neg__" | "__pos__" | "__invert__" => {
            if let Some(err) = check_arity("int", method, args.len(), 0, 0) {
                return err;
            }
            let op = match method {
                "__neg__" => ops::OP_NEG,
                "__pos__" => ops::OP_POS,
                _ => ops::OP_INVERT,
            };
            ops::unop(op, obj)
        }
        "__trunc__" | "__floor__" | "__ceil__" => {
            if let Some(err) = check_arity("int", method, args.len(), 0, 0) {
                return err;
            }
            obj
        }
        "__add__" | "__sub__" | "__mul__" | "__truediv__" | "__floordiv__" | "__mod__"
        | "__pow__" | "__and__" | "__or__" | "__xor__" | "__lshift__" | "__rshift__" => {
            if let Some(err) = check_arity("int", method, args.len(), 1, 2) {
                return err;
            }
            ops::binop(int_binop_code(method), obj, args[0])
        }
        "__radd__" | "__rsub__" | "__rmul__" | "__rtruediv__" | "__rfloordiv__" | "__rmod__"
        | "__rpow__" | "__rand__" | "__ror__" | "__rxor__" | "__rlshift__" | "__rrshift__" => {
            if let Some(err) = check_arity("int", method, args.len(), 1, 1) {
                return err;
            }
            let name = format!("__{}", &method[3..]);
            ops::binop(int_binop_code(&name), args[0], obj)
        }
        _ => attribute_error(obj, method),
    }
}

/// `int.__round__([ndigits])`: rounds to `ndigits` decimal places, returning an
/// exact `int` for every `ndigits` (CPython's `int.__round__` never produces a
/// float). An omitted or `None` `ndigits` returns the integer unchanged.
fn int_round(obj: i64, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let mut ndigits = NONE;
    if args.len() > 1 {
        return type_error(format!(
            "__round__() takes at most 1 argument ({} given)",
            args.len()
        ));
    }
    if let Some(&first) = args.first() {
        ndigits = first;
    }
    for (name, item) in keywords {
        if name != "ndigits" {
            return type_error(format!(
                "__round__() got an unexpected keyword argument '{name}'"
            ));
        }
        if !args.is_empty() {
            return type_error(
                "__round__() got multiple values for argument 'ndigits'".to_string(),
            );
        }
        ndigits = *item;
    }
    builtins::round_value(obj, ndigits)
}

/// `int.__index__()`: an exact integer is its own index, but `bool` is not an
/// `int` object for this protocol, so `True.__index__()` answers the plain
/// `int` `1` (that is what `operator.index` returns from a slice bound).
fn int_index(obj: i64, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if let Some(err) = check_arity("int", "__index__", args.len(), 0, 0) {
        return err;
    }
    if !keywords.is_empty() {
        return type_error("__index__() takes no keyword arguments".to_string());
    }
    if let Some(n) = value::as_integer(obj) {
        return ops::int_result(n);
    }
    // A heap `BigInt` is already an exact integer; hand the same immutable
    // value back instead of re-allocating it.
    if value::is_bigint(obj) {
        return obj;
    }
    type_error(format!(
        "descriptor '__index__' requires an 'int' object but received a '{}'",
        value::type_name(obj)
    ))
}

// str

/// Converts the `width` argument of the padding methods to a character count.
///
/// CPython converts through `Py_ssize_t`, so integers outside that range raise
/// `OverflowError` rather than `TypeError`.
fn padding_width(v: i64) -> Result<i64, i64> {
    if let Some(width) = value::as_integer(v) {
        return Ok(width);
    }
    match value::as_bigint(v) {
        Some(number) => i64::try_from(number).map_err(|_| {
            exc::raise_with_message(
                OVERFLOW_ERROR,
                "Python int too large to convert to C ssize_t",
            )
        }),
        None => Err(type_error(format!(
            "'{}' object cannot be interpreted as an integer",
            value::type_name(v)
        ))),
    }
}

/// Resolves the optional `fillchar` argument of the padding methods.
///
/// CPython requires a single-character string; the default is a space.
fn padding_fill(argument: Option<i64>) -> Result<char, i64> {
    let Some(argument) = argument else {
        return Ok(' ');
    };
    let Some(text) = value::as_str(argument) else {
        return Err(type_error(format!(
            "The fill character must be a unicode character, not {}",
            value::type_name(argument)
        )));
    };
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (Some(fill), None) => Ok(fill),
        _ => Err(type_error(
            "The fill character must be exactly one character long".to_string(),
        )),
    }
}

/// `str.maketrans(x[, y[, z]])`: builds a `str.translate` table.
///
/// This is a static method on the type (and reachable through instances, as
/// in CPython), so the receiver is ignored by every caller. One argument must
/// be an exact dict whose string keys of length one become ordinals; two
/// arguments are equal-length strings mapping character by character; a third
/// string lists characters that translate to `None`. Values in the input dict
/// are copied unchanged.
fn str_maketrans(args: &[i64]) -> i64 {
    if let Some(err) = check_arity("str", "maketrans", args.len(), 1, 3) {
        return err;
    }
    // CPython's clinic signature parses `y` and `z` as strings before the
    // table operand is examined, so their type errors come first.
    let first = args[0];
    let y = match args.get(1) {
        Some(&argument) => match str_arg("maketrans", 2, argument) {
            Ok(text) => Some(text),
            Err(err) => return err,
        },
        None => None,
    };
    let z = match args.get(2) {
        Some(&argument) => match str_arg("maketrans", 3, argument) {
            Ok(text) => Some(text),
            Err(err) => return err,
        },
        None => None,
    };
    let mut pairs: Vec<(i64, i64)> = Vec::new();
    match y {
        Some(y) => {
            let Some(x) = value::as_str(first) else {
                return type_error(
                    "first maketrans argument must be a string if there is a second argument"
                        .to_string(),
                );
            };
            let x_chars: Vec<char> = x.chars().collect();
            let y_chars: Vec<char> = y.chars().collect();
            if x_chars.len() != y_chars.len() {
                return exc::raise_with_message(
                    VALUE_ERROR,
                    "the first two maketrans arguments must have equal length",
                );
            }
            for (from, to) in x_chars.iter().zip(y_chars.iter()) {
                // Every Unicode scalar fits the tagged integer range.
                if let (Some(from), Some(to)) = (
                    value::encode_int(*from as i64),
                    value::encode_int(*to as i64),
                ) {
                    pairs.push((from, to));
                }
            }
            if let Some(z) = z {
                for deleted in z.chars() {
                    if let Some(ordinal) = value::encode_int(deleted as i64) {
                        pairs.push((ordinal, NONE));
                    }
                }
            }
        }
        None => {
            let Some(source) = value::as_dict_data(first) else {
                return type_error(
                    "if you give only one argument to maketrans it must be a dict".to_string(),
                );
            };
            for &(key, item) in source.entries() {
                if let Some(text) = value::as_str(key) {
                    let mut chars = text.chars();
                    let (Some(character), None) = (chars.next(), chars.next()) else {
                        return exc::raise_with_message(
                            VALUE_ERROR,
                            "string keys in translatetable must be of length 1",
                        );
                    };
                    let Some(ordinal) = value::encode_int(character as i64) else {
                        continue;
                    };
                    pairs.push((ordinal, item));
                } else if value::as_integer(key).is_some() {
                    pairs.push((key, item));
                } else {
                    return type_error(
                        "keys in translate table mustbe strings or integers".to_string(),
                    );
                }
            }
        }
    }
    // The converted keys are immediates, but the copied values may be heap
    // objects that only the source dict and the pending pairs keep alive.
    let mut rooted: Vec<i64> = Vec::with_capacity(2 * pairs.len() + args.len() + 1);
    rooted.extend_from_slice(args);
    for &(key, item) in &pairs {
        rooted.push(key);
        rooted.push(item);
    }
    let roots = crate::heap::root_values(&rooted);
    let table = value::dict_new(Vec::new());
    crate::heap::push_scoped_root(table);
    for (key, item) in pairs {
        container::dict_set(table, key, item);
    }
    crate::heap::release_roots(roots);
    table
}

/// Full case-folding exceptions (`Unicode 16.0` `CaseFolding.txt`, statuses
/// `C` and `F`) relative to the lowercase mapping `char::to_lowercase`
/// already applies.
///
/// `str.casefold` differs from `str.lower` only for the entries listed here:
/// the German sharp s (`ß` → `ss`), the ligatures (`ﬁ` → `fi`), the Greek
/// final sigma (`ς` → `σ`), the micro sign (`µ` → `μ`), the ypogegrammeni
/// expansions, and the Cherokee syllabary, whose fold is the *uppercase*
/// letter so it must be pinned to keep the lowercase mapping from running.
/// Every other character folds exactly like `lower` (the two mappings agree
/// for simple case pairs), which keeps the table small.
static CASEFOLD_EXCEPTIONS: &[(char, &str)] = &[
    ('\u{b5}', "\u{3bc}"),
    ('\u{df}', "ss"),
    ('\u{149}', "\u{2bc}n"),
    ('\u{17f}', "s"),
    ('\u{1f0}', "j\u{30c}"),
    ('\u{345}', "\u{3b9}"),
    ('\u{390}', "\u{3b9}\u{308}\u{301}"),
    ('\u{3b0}', "\u{3c5}\u{308}\u{301}"),
    ('\u{3c2}', "\u{3c3}"),
    ('\u{3d0}', "\u{3b2}"),
    ('\u{3d1}', "\u{3b8}"),
    ('\u{3d5}', "\u{3c6}"),
    ('\u{3d6}', "\u{3c0}"),
    ('\u{3f0}', "\u{3ba}"),
    ('\u{3f1}', "\u{3c1}"),
    ('\u{3f5}', "\u{3b5}"),
    ('\u{587}', "\u{565}\u{582}"),
    ('\u{13a0}', "\u{13a0}"),
    ('\u{13a1}', "\u{13a1}"),
    ('\u{13a2}', "\u{13a2}"),
    ('\u{13a3}', "\u{13a3}"),
    ('\u{13a4}', "\u{13a4}"),
    ('\u{13a5}', "\u{13a5}"),
    ('\u{13a6}', "\u{13a6}"),
    ('\u{13a7}', "\u{13a7}"),
    ('\u{13a8}', "\u{13a8}"),
    ('\u{13a9}', "\u{13a9}"),
    ('\u{13aa}', "\u{13aa}"),
    ('\u{13ab}', "\u{13ab}"),
    ('\u{13ac}', "\u{13ac}"),
    ('\u{13ad}', "\u{13ad}"),
    ('\u{13ae}', "\u{13ae}"),
    ('\u{13af}', "\u{13af}"),
    ('\u{13b0}', "\u{13b0}"),
    ('\u{13b1}', "\u{13b1}"),
    ('\u{13b2}', "\u{13b2}"),
    ('\u{13b3}', "\u{13b3}"),
    ('\u{13b4}', "\u{13b4}"),
    ('\u{13b5}', "\u{13b5}"),
    ('\u{13b6}', "\u{13b6}"),
    ('\u{13b7}', "\u{13b7}"),
    ('\u{13b8}', "\u{13b8}"),
    ('\u{13b9}', "\u{13b9}"),
    ('\u{13ba}', "\u{13ba}"),
    ('\u{13bb}', "\u{13bb}"),
    ('\u{13bc}', "\u{13bc}"),
    ('\u{13bd}', "\u{13bd}"),
    ('\u{13be}', "\u{13be}"),
    ('\u{13bf}', "\u{13bf}"),
    ('\u{13c0}', "\u{13c0}"),
    ('\u{13c1}', "\u{13c1}"),
    ('\u{13c2}', "\u{13c2}"),
    ('\u{13c3}', "\u{13c3}"),
    ('\u{13c4}', "\u{13c4}"),
    ('\u{13c5}', "\u{13c5}"),
    ('\u{13c6}', "\u{13c6}"),
    ('\u{13c7}', "\u{13c7}"),
    ('\u{13c8}', "\u{13c8}"),
    ('\u{13c9}', "\u{13c9}"),
    ('\u{13ca}', "\u{13ca}"),
    ('\u{13cb}', "\u{13cb}"),
    ('\u{13cc}', "\u{13cc}"),
    ('\u{13cd}', "\u{13cd}"),
    ('\u{13ce}', "\u{13ce}"),
    ('\u{13cf}', "\u{13cf}"),
    ('\u{13d0}', "\u{13d0}"),
    ('\u{13d1}', "\u{13d1}"),
    ('\u{13d2}', "\u{13d2}"),
    ('\u{13d3}', "\u{13d3}"),
    ('\u{13d4}', "\u{13d4}"),
    ('\u{13d5}', "\u{13d5}"),
    ('\u{13d6}', "\u{13d6}"),
    ('\u{13d7}', "\u{13d7}"),
    ('\u{13d8}', "\u{13d8}"),
    ('\u{13d9}', "\u{13d9}"),
    ('\u{13da}', "\u{13da}"),
    ('\u{13db}', "\u{13db}"),
    ('\u{13dc}', "\u{13dc}"),
    ('\u{13dd}', "\u{13dd}"),
    ('\u{13de}', "\u{13de}"),
    ('\u{13df}', "\u{13df}"),
    ('\u{13e0}', "\u{13e0}"),
    ('\u{13e1}', "\u{13e1}"),
    ('\u{13e2}', "\u{13e2}"),
    ('\u{13e3}', "\u{13e3}"),
    ('\u{13e4}', "\u{13e4}"),
    ('\u{13e5}', "\u{13e5}"),
    ('\u{13e6}', "\u{13e6}"),
    ('\u{13e7}', "\u{13e7}"),
    ('\u{13e8}', "\u{13e8}"),
    ('\u{13e9}', "\u{13e9}"),
    ('\u{13ea}', "\u{13ea}"),
    ('\u{13eb}', "\u{13eb}"),
    ('\u{13ec}', "\u{13ec}"),
    ('\u{13ed}', "\u{13ed}"),
    ('\u{13ee}', "\u{13ee}"),
    ('\u{13ef}', "\u{13ef}"),
    ('\u{13f0}', "\u{13f0}"),
    ('\u{13f1}', "\u{13f1}"),
    ('\u{13f2}', "\u{13f2}"),
    ('\u{13f3}', "\u{13f3}"),
    ('\u{13f4}', "\u{13f4}"),
    ('\u{13f5}', "\u{13f5}"),
    ('\u{13f8}', "\u{13f0}"),
    ('\u{13f9}', "\u{13f1}"),
    ('\u{13fa}', "\u{13f2}"),
    ('\u{13fb}', "\u{13f3}"),
    ('\u{13fc}', "\u{13f4}"),
    ('\u{13fd}', "\u{13f5}"),
    ('\u{1c80}', "\u{432}"),
    ('\u{1c81}', "\u{434}"),
    ('\u{1c82}', "\u{43e}"),
    ('\u{1c83}', "\u{441}"),
    ('\u{1c84}', "\u{442}"),
    ('\u{1c85}', "\u{442}"),
    ('\u{1c86}', "\u{44a}"),
    ('\u{1c87}', "\u{463}"),
    ('\u{1c88}', "\u{a64b}"),
    ('\u{1e96}', "h\u{331}"),
    ('\u{1e97}', "t\u{308}"),
    ('\u{1e98}', "w\u{30a}"),
    ('\u{1e99}', "y\u{30a}"),
    ('\u{1e9a}', "a\u{2be}"),
    ('\u{1e9b}', "\u{1e61}"),
    ('\u{1e9e}', "ss"),
    ('\u{1f50}', "\u{3c5}\u{313}"),
    ('\u{1f52}', "\u{3c5}\u{313}\u{300}"),
    ('\u{1f54}', "\u{3c5}\u{313}\u{301}"),
    ('\u{1f56}', "\u{3c5}\u{313}\u{342}"),
    ('\u{1f80}', "\u{1f00}\u{3b9}"),
    ('\u{1f81}', "\u{1f01}\u{3b9}"),
    ('\u{1f82}', "\u{1f02}\u{3b9}"),
    ('\u{1f83}', "\u{1f03}\u{3b9}"),
    ('\u{1f84}', "\u{1f04}\u{3b9}"),
    ('\u{1f85}', "\u{1f05}\u{3b9}"),
    ('\u{1f86}', "\u{1f06}\u{3b9}"),
    ('\u{1f87}', "\u{1f07}\u{3b9}"),
    ('\u{1f88}', "\u{1f00}\u{3b9}"),
    ('\u{1f89}', "\u{1f01}\u{3b9}"),
    ('\u{1f8a}', "\u{1f02}\u{3b9}"),
    ('\u{1f8b}', "\u{1f03}\u{3b9}"),
    ('\u{1f8c}', "\u{1f04}\u{3b9}"),
    ('\u{1f8d}', "\u{1f05}\u{3b9}"),
    ('\u{1f8e}', "\u{1f06}\u{3b9}"),
    ('\u{1f8f}', "\u{1f07}\u{3b9}"),
    ('\u{1f90}', "\u{1f20}\u{3b9}"),
    ('\u{1f91}', "\u{1f21}\u{3b9}"),
    ('\u{1f92}', "\u{1f22}\u{3b9}"),
    ('\u{1f93}', "\u{1f23}\u{3b9}"),
    ('\u{1f94}', "\u{1f24}\u{3b9}"),
    ('\u{1f95}', "\u{1f25}\u{3b9}"),
    ('\u{1f96}', "\u{1f26}\u{3b9}"),
    ('\u{1f97}', "\u{1f27}\u{3b9}"),
    ('\u{1f98}', "\u{1f20}\u{3b9}"),
    ('\u{1f99}', "\u{1f21}\u{3b9}"),
    ('\u{1f9a}', "\u{1f22}\u{3b9}"),
    ('\u{1f9b}', "\u{1f23}\u{3b9}"),
    ('\u{1f9c}', "\u{1f24}\u{3b9}"),
    ('\u{1f9d}', "\u{1f25}\u{3b9}"),
    ('\u{1f9e}', "\u{1f26}\u{3b9}"),
    ('\u{1f9f}', "\u{1f27}\u{3b9}"),
    ('\u{1fa0}', "\u{1f60}\u{3b9}"),
    ('\u{1fa1}', "\u{1f61}\u{3b9}"),
    ('\u{1fa2}', "\u{1f62}\u{3b9}"),
    ('\u{1fa3}', "\u{1f63}\u{3b9}"),
    ('\u{1fa4}', "\u{1f64}\u{3b9}"),
    ('\u{1fa5}', "\u{1f65}\u{3b9}"),
    ('\u{1fa6}', "\u{1f66}\u{3b9}"),
    ('\u{1fa7}', "\u{1f67}\u{3b9}"),
    ('\u{1fa8}', "\u{1f60}\u{3b9}"),
    ('\u{1fa9}', "\u{1f61}\u{3b9}"),
    ('\u{1faa}', "\u{1f62}\u{3b9}"),
    ('\u{1fab}', "\u{1f63}\u{3b9}"),
    ('\u{1fac}', "\u{1f64}\u{3b9}"),
    ('\u{1fad}', "\u{1f65}\u{3b9}"),
    ('\u{1fae}', "\u{1f66}\u{3b9}"),
    ('\u{1faf}', "\u{1f67}\u{3b9}"),
    ('\u{1fb2}', "\u{1f70}\u{3b9}"),
    ('\u{1fb3}', "\u{3b1}\u{3b9}"),
    ('\u{1fb4}', "\u{3ac}\u{3b9}"),
    ('\u{1fb6}', "\u{3b1}\u{342}"),
    ('\u{1fb7}', "\u{3b1}\u{342}\u{3b9}"),
    ('\u{1fbc}', "\u{3b1}\u{3b9}"),
    ('\u{1fbe}', "\u{3b9}"),
    ('\u{1fc2}', "\u{1f74}\u{3b9}"),
    ('\u{1fc3}', "\u{3b7}\u{3b9}"),
    ('\u{1fc4}', "\u{3ae}\u{3b9}"),
    ('\u{1fc6}', "\u{3b7}\u{342}"),
    ('\u{1fc7}', "\u{3b7}\u{342}\u{3b9}"),
    ('\u{1fcc}', "\u{3b7}\u{3b9}"),
    ('\u{1fd2}', "\u{3b9}\u{308}\u{300}"),
    ('\u{1fd3}', "\u{3b9}\u{308}\u{301}"),
    ('\u{1fd6}', "\u{3b9}\u{342}"),
    ('\u{1fd7}', "\u{3b9}\u{308}\u{342}"),
    ('\u{1fe2}', "\u{3c5}\u{308}\u{300}"),
    ('\u{1fe3}', "\u{3c5}\u{308}\u{301}"),
    ('\u{1fe4}', "\u{3c1}\u{313}"),
    ('\u{1fe6}', "\u{3c5}\u{342}"),
    ('\u{1fe7}', "\u{3c5}\u{308}\u{342}"),
    ('\u{1ff2}', "\u{1f7c}\u{3b9}"),
    ('\u{1ff3}', "\u{3c9}\u{3b9}"),
    ('\u{1ff4}', "\u{3ce}\u{3b9}"),
    ('\u{1ff6}', "\u{3c9}\u{342}"),
    ('\u{1ff7}', "\u{3c9}\u{342}\u{3b9}"),
    ('\u{1ffc}', "\u{3c9}\u{3b9}"),
    ('\u{ab70}', "\u{13a0}"),
    ('\u{ab71}', "\u{13a1}"),
    ('\u{ab72}', "\u{13a2}"),
    ('\u{ab73}', "\u{13a3}"),
    ('\u{ab74}', "\u{13a4}"),
    ('\u{ab75}', "\u{13a5}"),
    ('\u{ab76}', "\u{13a6}"),
    ('\u{ab77}', "\u{13a7}"),
    ('\u{ab78}', "\u{13a8}"),
    ('\u{ab79}', "\u{13a9}"),
    ('\u{ab7a}', "\u{13aa}"),
    ('\u{ab7b}', "\u{13ab}"),
    ('\u{ab7c}', "\u{13ac}"),
    ('\u{ab7d}', "\u{13ad}"),
    ('\u{ab7e}', "\u{13ae}"),
    ('\u{ab7f}', "\u{13af}"),
    ('\u{ab80}', "\u{13b0}"),
    ('\u{ab81}', "\u{13b1}"),
    ('\u{ab82}', "\u{13b2}"),
    ('\u{ab83}', "\u{13b3}"),
    ('\u{ab84}', "\u{13b4}"),
    ('\u{ab85}', "\u{13b5}"),
    ('\u{ab86}', "\u{13b6}"),
    ('\u{ab87}', "\u{13b7}"),
    ('\u{ab88}', "\u{13b8}"),
    ('\u{ab89}', "\u{13b9}"),
    ('\u{ab8a}', "\u{13ba}"),
    ('\u{ab8b}', "\u{13bb}"),
    ('\u{ab8c}', "\u{13bc}"),
    ('\u{ab8d}', "\u{13bd}"),
    ('\u{ab8e}', "\u{13be}"),
    ('\u{ab8f}', "\u{13bf}"),
    ('\u{ab90}', "\u{13c0}"),
    ('\u{ab91}', "\u{13c1}"),
    ('\u{ab92}', "\u{13c2}"),
    ('\u{ab93}', "\u{13c3}"),
    ('\u{ab94}', "\u{13c4}"),
    ('\u{ab95}', "\u{13c5}"),
    ('\u{ab96}', "\u{13c6}"),
    ('\u{ab97}', "\u{13c7}"),
    ('\u{ab98}', "\u{13c8}"),
    ('\u{ab99}', "\u{13c9}"),
    ('\u{ab9a}', "\u{13ca}"),
    ('\u{ab9b}', "\u{13cb}"),
    ('\u{ab9c}', "\u{13cc}"),
    ('\u{ab9d}', "\u{13cd}"),
    ('\u{ab9e}', "\u{13ce}"),
    ('\u{ab9f}', "\u{13cf}"),
    ('\u{aba0}', "\u{13d0}"),
    ('\u{aba1}', "\u{13d1}"),
    ('\u{aba2}', "\u{13d2}"),
    ('\u{aba3}', "\u{13d3}"),
    ('\u{aba4}', "\u{13d4}"),
    ('\u{aba5}', "\u{13d5}"),
    ('\u{aba6}', "\u{13d6}"),
    ('\u{aba7}', "\u{13d7}"),
    ('\u{aba8}', "\u{13d8}"),
    ('\u{aba9}', "\u{13d9}"),
    ('\u{abaa}', "\u{13da}"),
    ('\u{abab}', "\u{13db}"),
    ('\u{abac}', "\u{13dc}"),
    ('\u{abad}', "\u{13dd}"),
    ('\u{abae}', "\u{13de}"),
    ('\u{abaf}', "\u{13df}"),
    ('\u{abb0}', "\u{13e0}"),
    ('\u{abb1}', "\u{13e1}"),
    ('\u{abb2}', "\u{13e2}"),
    ('\u{abb3}', "\u{13e3}"),
    ('\u{abb4}', "\u{13e4}"),
    ('\u{abb5}', "\u{13e5}"),
    ('\u{abb6}', "\u{13e6}"),
    ('\u{abb7}', "\u{13e7}"),
    ('\u{abb8}', "\u{13e8}"),
    ('\u{abb9}', "\u{13e9}"),
    ('\u{abba}', "\u{13ea}"),
    ('\u{abbb}', "\u{13eb}"),
    ('\u{abbc}', "\u{13ec}"),
    ('\u{abbd}', "\u{13ed}"),
    ('\u{abbe}', "\u{13ee}"),
    ('\u{abbf}', "\u{13ef}"),
    ('\u{fb00}', "ff"),
    ('\u{fb01}', "fi"),
    ('\u{fb02}', "fl"),
    ('\u{fb03}', "ffi"),
    ('\u{fb04}', "ffl"),
    ('\u{fb05}', "st"),
    ('\u{fb06}', "st"),
    ('\u{fb13}', "\u{574}\u{576}"),
    ('\u{fb14}', "\u{574}\u{565}"),
    ('\u{fb15}', "\u{574}\u{56b}"),
    ('\u{fb16}', "\u{57e}\u{576}"),
    ('\u{fb17}', "\u{574}\u{56d}"),
];

/// Appends the Unicode full case folding of `ch` to `out`.
fn push_casefolded(out: &mut String, ch: char) {
    // ASCII folds exactly like ASCII lowercase; the table only describes the
    // non-ASCII exceptions to the lowercase mapping.
    if ch.is_ascii() {
        out.push(ch.to_ascii_lowercase());
        return;
    }
    if let Ok(index) = CASEFOLD_EXCEPTIONS.binary_search_by_key(&ch, |(key, _)| *key) {
        out.push_str(CASEFOLD_EXCEPTIONS[index].1);
    } else {
        out.extend(ch.to_lowercase());
    }
}

/// CPython's `str.isidentifier`: an XID_Start (or underscore) followed by
/// XID_Continue characters. Rust's `char::is_alphanumeric` covers the
/// alphabetic and decimal classes Python's identifier grammar uses.
fn is_python_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    match chars.next() {
        Some(ch) if ch == '_' || ch.is_alphabetic() => {}
        _ => return false,
    }
    chars.all(|ch| ch == '_' || ch.is_alphanumeric())
}

/// CPython's `str.istitle`: at least one cased character, every uppercase
/// followed by an uncased character or the start, every lowercase preceded by
/// a cased character.
fn is_title_case(text: &str) -> bool {
    let mut cased = false;
    let mut previous_cased = false;
    for ch in text.chars() {
        let upper = ch.is_uppercase();
        let lower = ch.is_lowercase();
        if upper || lower {
            if previous_cased {
                if upper {
                    return false;
                }
            } else if lower {
                return false;
            }
            previous_cased = true;
            cased = true;
        } else {
            previous_cased = false;
        }
    }
    cased
}

/// CPython's `float.hex()` spelling: sign, `0x`, the lead digit, the 13
/// mantissa hex digits, and a signed decimal exponent.
fn float_hex_text(number: f64) -> String {
    if number.is_nan() {
        return "nan".to_string();
    }
    if number.is_infinite() {
        return if number < 0.0 { "-inf" } else { "inf" }.to_string();
    }
    let sign = if number.is_sign_negative() { "-" } else { "" };
    if number == 0.0 {
        return format!("{sign}0x0.0p+0");
    }
    let bits = number.to_bits();
    let exponent_field = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1u64 << 52) - 1);
    let (lead, exponent) = if exponent_field == 0 {
        (0u64, -1022)
    } else {
        (1u64, exponent_field - 1023)
    };
    let mantissa = format!("{fraction:013x}");
    let exponent_sign = if exponent < 0 { '-' } else { '+' };
    format!(
        "{sign}0x{lead}.{mantissa}p{exponent_sign}{}",
        exponent.abs()
    )
}

/// Methods of native `float` values: rounding, conjugation, integrality and
/// pickling support.
fn float_method(obj: i64, method: &str, args: &[i64]) -> i64 {
    match method {
        "hex" => {
            if let Some(err) = check_arity("float", method, args.len(), 0, 0) {
                return err;
            }
            let Some(number) = value::as_float(obj) else {
                return type_error("descriptor 'hex' requires a 'float' object".to_string());
            };
            value::str_alloc(float_hex_text(number))
        }
        "__float__" => {
            if let Some(err) = check_arity("float", method, args.len(), 0, 0) {
                return err;
            }
            obj
        }
        "__round__" => {
            if let Some(err) = check_arity("float", method, args.len(), 0, 1) {
                return err;
            }
            builtins::round_value(obj, args.first().copied().unwrap_or(NONE))
        }
        "__getnewargs__" => {
            if let Some(err) = check_arity("float", method, args.len(), 0, 0) {
                return err;
            }
            value::tuple_new(vec![obj])
        }
        "conjugate" => {
            if let Some(err) = check_arity("float", method, args.len(), 0, 0) {
                return err;
            }
            obj
        }
        "is_integer" => {
            if let Some(err) = check_arity("float", method, args.len(), 0, 0) {
                return err;
            }
            let finite = value::as_float(obj).is_some_and(|f| f.is_finite() && f.fract() == 0.0);
            value::bool_value(finite)
        }
        "as_integer_ratio" => {
            if let Some(err) = check_arity("float", method, args.len(), 0, 0) {
                return err;
            }
            match value::as_float(obj) {
                Some(number) if number.is_finite() => {
                    let (numerator, denominator) = float_integer_ratio(number);
                    value::tuple_new(vec![
                        value::bigint_new(numerator),
                        value::bigint_new(denominator),
                    ])
                }
                Some(_) => crate::exc::raise_with_message(
                    crate::exc::VALUE_ERROR,
                    "cannot convert NaN or Infinity to integer ratio",
                ),
                None => type_error("descriptor is_integer requires a 'float' object".to_string()),
            }
        }
        "__hash__" => builtins::call_builtin(hydro_ir::Builtin::Hash, 1, &obj as *const i64),
        // Rich comparison slot wrappers: `(1.0).__lt__(2)` and the type-level
        // `float.__lt__(1.0, 2)` both compare numerically.
        "__lt__" | "__le__" | "__gt__" | "__ge__" | "__eq__" | "__ne__" => {
            if let Some(err) = check_arity("float", method, args.len(), 1, 1) {
                return err;
            }
            float_comparison(method, obj, args[0])
        }
        "__add__" | "__sub__" | "__mul__" | "__truediv__" | "__floordiv__" | "__mod__"
        | "__pow__" => {
            if let Some(err) = check_arity("float", method, args.len(), 1, 2) {
                return err;
            }
            let op = float_binop_code(method);
            ops::binop(op, obj, args[0])
        }
        "__radd__" | "__rsub__" | "__rmul__" | "__rtruediv__" | "__rfloordiv__" | "__rmod__"
        | "__rpow__" => {
            if let Some(err) = check_arity("float", method, args.len(), 1, 1) {
                return err;
            }
            let name = format!("__{}", &method[3..]);
            let op = float_binop_code(&name);
            ops::binop(op, args[0], obj)
        }
        "__neg__" | "__pos__" => {
            if let Some(err) = check_arity("float", method, args.len(), 0, 0) {
                return err;
            }
            let op = if method == "__neg__" {
                ops::OP_NEG
            } else {
                ops::OP_POS
            };
            ops::unop(op, obj)
        }
        "__abs__" => {
            if let Some(err) = check_arity("float", method, args.len(), 0, 0) {
                return err;
            }
            builtins::call_builtin(hydro_ir::Builtin::Abs, 1, &obj as *const i64)
        }
        "__trunc__" | "__floor__" | "__ceil__" => {
            if let Some(err) = check_arity("float", method, args.len(), 0, 0) {
                return err;
            }
            let Some(number) = value::as_float(obj) else {
                return type_error(format!("descriptor '{method}' requires a 'float' object"));
            };
            if !number.is_finite() {
                return crate::exc::raise_with_message(
                    crate::exc::VALUE_ERROR,
                    "cannot convert float NaN or infinity to integer",
                );
            }
            let rounded = match method {
                "__trunc__" => number.trunc(),
                "__floor__" => number.floor(),
                _ => number.ceil(),
            };
            match value::bigint_from_f64_trunc(rounded) {
                Some(integer) => value::bigint_new(integer),
                None => type_error(format!("cannot convert {rounded} to integer")),
            }
        }
        _ => attribute_error(obj, method),
    }
}

/// Numeric result of one unbound float comparison slot.
fn float_comparison(method: &str, left: i64, right: i64) -> i64 {
    let (Some(left), Some(right)) = (value::num_of(left), value::num_of(right)) else {
        return value::NOT_IMPLEMENTED;
    };
    let ordering = ops::cmp_num(left, right);
    use std::cmp::Ordering as CmpOrdering;
    let result = match method {
        "__eq__" => matches!(ordering, Some(CmpOrdering::Equal)),
        "__ne__" => !matches!(ordering, Some(CmpOrdering::Equal)),
        "__lt__" => matches!(ordering, Some(CmpOrdering::Less)),
        "__le__" => matches!(ordering, Some(CmpOrdering::Less | CmpOrdering::Equal)),
        "__gt__" => matches!(ordering, Some(CmpOrdering::Greater)),
        "__ge__" => matches!(ordering, Some(CmpOrdering::Greater | CmpOrdering::Equal)),
        _ => false,
    };
    value::bool_value(result)
}

/// Operator code of one binary integer dunder name.
fn int_binop_code(method: &str) -> u32 {
    match method {
        "__add__" => ops::OP_ADD,
        "__sub__" => ops::OP_SUB,
        "__mul__" => ops::OP_MUL,
        "__truediv__" => ops::OP_DIV,
        "__floordiv__" => ops::OP_FLOOR_DIV,
        "__mod__" => ops::OP_MOD,
        "__pow__" => ops::OP_POW,
        "__and__" => ops::OP_BIT_AND,
        "__or__" => ops::OP_BIT_OR,
        "__xor__" => ops::OP_BIT_XOR,
        "__lshift__" => ops::OP_SHL,
        _ => ops::OP_SHR,
    }
}

/// Operator code of one binary float dunder name.
fn float_binop_code(method: &str) -> u32 {
    match method {
        "__add__" => ops::OP_ADD,
        "__sub__" => ops::OP_SUB,
        "__mul__" => ops::OP_MUL,
        "__truediv__" => ops::OP_DIV,
        "__floordiv__" => ops::OP_FLOOR_DIV,
        "__mod__" => ops::OP_MOD,
        _ => ops::OP_POW,
    }
}

/// Exact numerator/denominator of a finite float.
fn float_integer_ratio(number: f64) -> (BigInt, BigInt) {
    if number == 0.0 {
        return (BigInt::from(0), BigInt::from(1));
    }
    let bits = number.to_bits();
    let sign = if bits >> 63 == 0 { 1i64 } else { -1i64 };
    let exponent_bits = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1u64 << 52) - 1);
    let (mantissa, exponent) = if exponent_bits == 0 {
        (fraction, -1074)
    } else {
        (fraction | (1u64 << 52), exponent_bits - 1075)
    };
    let mut numerator = BigInt::from(mantissa) * sign;
    let mut denominator = BigInt::from(1);
    if exponent >= 0 {
        numerator <<= exponent as u32;
    } else {
        denominator <<= (-exponent) as u32;
    }
    (numerator, denominator)
}

/// Methods of builtin iterator objects: `__next__`, `__iter__`,
/// `__length_hint__` (the remaining-item count) and pickle's
/// `__setstate__`/`__reduce__`.
fn iter_method(obj: i64, method: &str, args: &[i64]) -> i64 {
    match method {
        "__next__" => {
            if let Some(err) = check_arity("iterator", method, args.len(), 0, 0) {
                return err;
            }
            crate::core::iter::next_value(obj, NONE, false)
        }
        "__iter__" => {
            if let Some(err) = check_arity("iterator", method, args.len(), 0, 0) {
                return err;
            }
            obj
        }
        "__length_hint__" => {
            if let Some(err) = check_arity("iterator", method, args.len(), 0, 0) {
                return err;
            }
            // A hint may exceed `Py_ssize_t` (a reversed range over
            // `range(i64::MIN, i64::MAX)` reports up to `2^64 - 1`), so spill
            // to a heap `BigInt` instead of wrapping the tagged integer.
            let hint = crate::core::iter::length_hint(obj);
            // `reversed(sequence)` re-reads `__len__` for its hint, so a user
            // `__len__` error surfaces from `operator.length_hint` too.
            if exc::pending() {
                return NONE;
            }
            let hint = hint.unwrap_or(0);
            match i64::try_from(hint) {
                Ok(hint) => ops::int_result(hint),
                Err(_) => value::bigint_new(BigInt::from(hint as u128)),
            }
        }
        "__setstate__" => {
            if let Some(err) = check_arity("iterator", method, args.len(), 1, 1) {
                return err;
            }
            // CPython has three iterator kinds here. The legacy sequence and
            // `i64`-bounded range iterators convert through `PyLong_AsSsize_t`
            // (`PyLong_AsLong` for a fast range iterator), so a value beyond
            // the machine word raises OverflowError; the arbitrary-precision
            // range iterator accepts any exact int and clips to the length.
            let target = value::as_iter(obj).map(|state| state.target);
            let reversed_range = crate::core::iter::reversed_range_source(obj);
            let range_source = reversed_range
                .or_else(|| target.filter(|target| value::range_bounds(*target).is_some()));
            let big_range = range_source.is_some_and(|range| value::as_range(range).is_none());
            let index = if big_range {
                match value::to_bigint(args[0]) {
                    Some(n) if n.sign() == Sign::Minus => 0,
                    Some(n) => u128::try_from(&n).unwrap_or(u128::MAX),
                    None => {
                        return type_error(format!(
                            "state must be an int, not {}",
                            value::type_name(args[0])
                        ))
                    }
                }
            } else {
                let Some(n) = value::to_bigint(args[0]) else {
                    return type_error(format!(
                        "'{}' object cannot be interpreted as an integer",
                        value::type_name(args[0])
                    ));
                };
                let Ok(n) = i64::try_from(&n) else {
                    let message = if range_source.is_some() {
                        "Python int too large to convert to C long"
                    } else {
                        "Python int too large to convert to C ssize_t"
                    };
                    return exc::raise_with_message(OVERFLOW_ERROR, message);
                };
                n.max(0) as u128
            };
            // CPython's `iterobject.c` clamps negative indices to 0 and
            // leaves an exhausted iterator exhausted: `setstate` is a no-op
            // once the iterator reported StopIteration.
            match value::iter_state_mut(obj) {
                Some(state) => {
                    if !state.exhausted {
                        state.index = index;
                    }
                    NONE
                }
                None => type_error("object is not an iterator".to_string()),
            }
        }
        "__reduce__" => {
            if let Some(err) = check_arity("iterator", method, args.len(), 0, 0) {
                return err;
            }
            // The iterator reducer lives with the iterator state: it uses the
            // canonical `iter`/`reversed` builtin values and honours the
            // exhausted/completed state, like CPython's C reducers.
            crate::core::iter::reduce_value(obj)
        }
        _ => attribute_error(obj, method),
    }
}

/// Evaluates the zero-argument `str` predicates on borrowed text.
///
/// Returns `None` for any other method so callers can fall through to the
/// full dispatcher. The results must stay byte-for-byte identical to the
/// corresponding arms of [`str_method`]; the unit tests compare both paths.
fn str_zero_arg_predicate(s: &str, method: &str) -> Option<i64> {
    let result = match method {
        "isdigit" => !s.is_empty() && s.chars().all(char::is_numeric),
        "isalpha" => !s.is_empty() && s.chars().all(char::is_alphabetic),
        "isalnum" => !s.is_empty() && s.chars().all(char::is_alphanumeric),
        "isspace" => !s.is_empty() && s.chars().all(char::is_whitespace),
        "isascii" => s.is_ascii(),
        "isdecimal" => !s.is_empty() && s.chars().all(|ch| ch.is_ascii_digit()),
        "isnumeric" => !s.is_empty() && s.chars().all(char::is_numeric),
        "istitle" => is_title_case(s),
        "isupper" | "islower" => {
            let upper = method == "isupper";
            let mut cased = false;
            let mut matched = true;
            for ch in s.chars() {
                let wrong_case = if upper {
                    ch.is_lowercase()
                } else {
                    ch.is_uppercase()
                };
                if wrong_case {
                    matched = false;
                    break;
                }
                if ch.is_uppercase() || ch.is_lowercase() {
                    cased = true;
                }
            }
            matched && cased
        }
        _ => return None,
    };
    Some(value::bool_value(result))
}

fn str_method(obj: i64, s: String, method: &str, args: &[i64]) -> i64 {
    match method {
        "__len__" => {
            if let Some(err) = check_arity("str", method, args.len(), 0, 0) {
                return err;
            }
            ops::int_result(s.chars().count() as i64)
        }
        "__getitem__" => {
            if let Some(err) = check_arity("str", method, args.len(), 1, 1) {
                return err;
            }
            container::subscript(obj, args[0])
        }
        "__contains__" => {
            if let Some(err) = check_arity("str", method, args.len(), 1, 1) {
                return err;
            }
            ops::binop(ops::OP_IN, args[0], obj)
        }
        "__add__" | "__mul__" | "__rmul__" => {
            if let Some(err) = check_arity("str", method, args.len(), 1, 1) {
                return err;
            }
            let op = if method == "__add__" {
                ops::OP_ADD
            } else {
                ops::OP_MUL
            };
            ops::binop(op, obj, args[0])
        }
        // `str.expandtabs(tabsize=8)`: tabs advance the column to the next
        // multiple of `tabsize`; a non-positive size removes them, and every
        // other character (newlines included) advances one column with `\n`
        // and `\r` resetting it.
        "expandtabs" => {
            if let Some(err) = check_arity("str", method, args.len(), 0, 1) {
                return err;
            }
            let tabsize = match args.first() {
                Some(argument) => match int_arg(*argument) {
                    Ok(size) => size,
                    Err(err) => return err,
                },
                None => 8,
            };
            let mut out = String::with_capacity(s.len());
            let mut column: i64 = 0;
            for ch in s.chars() {
                if ch == '\t' {
                    if tabsize > 0 {
                        let width = tabsize - column % tabsize;
                        for _ in 0..width {
                            out.push(' ');
                        }
                        column += width;
                    }
                    continue;
                }
                out.push(ch);
                if ch == '\n' || ch == '\r' {
                    column = 0;
                } else {
                    column += 1;
                }
            }
            value::str_alloc(out)
        }
        // `str.maketrans` is a static method, so instances reach it too; the
        // receiver is ignored.
        "maketrans" => str_maketrans(args),
        "upper" => {
            if let Some(err) = check_arity("str", method, args.len(), 0, 0) {
                return err;
            }
            value::str_alloc(s.to_uppercase())
        }
        "lower" => {
            if let Some(err) = check_arity("str", method, args.len(), 0, 0) {
                return err;
            }
            value::str_alloc(s.to_lowercase())
        }
        // `casefold` is the aggressive fold used for caseless comparison: it
        // expands `ß`/`ﬁ` and strips case distinctions `lower` keeps (`ς`,
        // `µ`, the Greek iota subscript). See [`CASEFOLD_EXCEPTIONS`].
        "casefold" => {
            if let Some(err) = check_arity("str", method, args.len(), 0, 0) {
                return err;
            }
            let mut out = String::with_capacity(s.len());
            for ch in s.chars() {
                push_casefolded(&mut out, ch);
            }
            value::str_alloc(out)
        }
        "title" => {
            if let Some(err) = check_arity("str", method, args.len(), 0, 0) {
                return err;
            }
            let mut out = String::with_capacity(s.len());
            let mut previous_cased = false;
            for ch in s.chars() {
                if ch.is_alphabetic() {
                    if previous_cased {
                        out.extend(ch.to_lowercase());
                    } else {
                        out.extend(ch.to_uppercase());
                    }
                    previous_cased = true;
                } else {
                    out.push(ch);
                    previous_cased = false;
                }
            }
            value::str_alloc(out)
        }
        "capitalize" => {
            if let Some(err) = check_arity("str", method, args.len(), 0, 0) {
                return err;
            }
            let mut chars = s.chars();
            let mut out = String::with_capacity(s.len());
            if let Some(first) = chars.next() {
                out.extend(first.to_uppercase());
                for ch in chars {
                    out.extend(ch.to_lowercase());
                }
            }
            value::str_alloc(out)
        }
        "swapcase" => {
            if let Some(err) = check_arity("str", method, args.len(), 0, 0) {
                return err;
            }
            let mut out = String::with_capacity(s.len());
            for ch in s.chars() {
                if ch.is_uppercase() {
                    out.extend(ch.to_lowercase());
                } else if ch.is_lowercase() {
                    out.extend(ch.to_uppercase());
                } else {
                    out.push(ch);
                }
            }
            value::str_alloc(out)
        }
        "strip" | "lstrip" | "rstrip" => {
            if let Some(err) = check_arity("str", method, args.len(), 0, 1) {
                return err;
            }
            // `None` means "strip whitespace", mirroring CPython; a str is a
            // set of characters, not a substring. The set is copied because a
            // heap reference must not survive the allocation below.
            let chars = if args.is_empty() || args[0] == NONE {
                None
            } else {
                match value::as_str(args[0]) {
                    Some(chars) => Some(chars.to_string()),
                    None => {
                        return type_error(format!("{method} arg must be None or str"));
                    }
                }
            };
            let (left, right) = match method {
                "lstrip" => (true, false),
                "rstrip" => (false, true),
                _ => (true, true),
            };
            value::str_alloc(strip_str(&s, chars.as_deref(), left, right))
        }
        "rjust" | "ljust" | "center" => {
            if let Some(err) = check_arity("str", method, args.len(), 1, 2) {
                return err;
            }
            let width = match padding_width(args[0]) {
                Ok(width) => width,
                Err(err) => return err,
            };
            let fill = match padding_fill(args.get(1).copied()) {
                Ok(fill) => fill,
                Err(err) => return err,
            };
            // The padding methods count code points, so `width` is compared
            // against the character length rather than the byte length.
            let length = s.chars().count();
            let total = match usize::try_from(width) {
                Ok(total) if total > length => total,
                _ => return value::str_alloc(s),
            };
            let padding = total - length;
            let (left, right) = match method {
                "rjust" => (padding, 0),
                "ljust" => (0, padding),
                _ => {
                    // CPython places the extra fill character on the right
                    // when the width is odd; `marg & width & 1` encodes that.
                    let left = padding / 2 + (padding & total & 1);
                    (left, padding - left)
                }
            };
            let mut out = String::new();
            for _ in 0..left {
                out.push(fill);
            }
            out.push_str(&s);
            for _ in 0..right {
                out.push(fill);
            }
            value::str_alloc(out)
        }
        "zfill" => {
            if let Some(err) = check_arity("str", method, args.len(), 1, 1) {
                return err;
            }
            let width = match padding_width(args[0]) {
                Ok(width) => width,
                Err(err) => return err,
            };
            let length = s.chars().count();
            let padding = match usize::try_from(width) {
                Ok(width) if width > length => width - length,
                _ => return value::str_alloc(s),
            };
            // Zeros go after a leading sign, so `'-42'.zfill(5)` is `'-0042'`.
            let (sign, rest) = match s.chars().next() {
                Some(sign @ ('+' | '-')) => (Some(sign), &s[sign.len_utf8()..]),
                _ => (None, s.as_str()),
            };
            let mut out = String::new();
            if let Some(sign) = sign {
                out.push(sign);
            }
            for _ in 0..padding {
                out.push('0');
            }
            out.push_str(rest);
            value::str_alloc(out)
        }
        "split" => {
            if let Some(err) = check_arity("str", method, args.len(), 0, 2) {
                return err;
            }
            let maxsplit = match args.get(1).copied() {
                None => -1,
                Some(arg) => match int_arg(arg) {
                    Ok(n) => n,
                    Err(err) => return err,
                },
            };
            let parts: Vec<String> = if args.is_empty() || args[0] == NONE {
                // Python's whitespace split drops empty fields; an explicit
                // `None` separator selects the same form.
                split_whitespace_limit(&s, maxsplit)
            } else {
                let Some(sep) = value::as_str(args[0]) else {
                    return type_error(format!(
                        "must be str or None, not {}",
                        value::type_name(args[0])
                    ));
                };
                let sep = sep.to_string();
                if sep.is_empty() {
                    return exc::raise_with_message(VALUE_ERROR, "empty separator");
                }
                // Explicit separators keep empty fields, like CPython.
                if maxsplit < 0 {
                    s.split(sep.as_str()).map(str::to_owned).collect()
                } else {
                    let limit = usize::try_from(maxsplit)
                        .unwrap_or(usize::MAX - 1)
                        .saturating_add(1);
                    s.splitn(limit, sep.as_str()).map(str::to_owned).collect()
                }
            };
            str_list(parts)
        }
        "rsplit" => {
            if let Some(err) = check_arity("str", method, args.len(), 0, 2) {
                return err;
            }
            let maxsplit = match args.get(1).copied() {
                None => -1,
                Some(arg) => match int_arg(arg) {
                    Ok(n) => n,
                    Err(err) => return err,
                },
            };
            let parts: Vec<String> = if args.is_empty() || args[0] == NONE {
                split_whitespace_limit(&s, maxsplit)
            } else {
                let Some(sep) = value::as_str(args[0]) else {
                    return type_error(format!(
                        "must be str or None, not {}",
                        value::type_name(args[0])
                    ));
                };
                let sep = sep.to_string();
                if sep.is_empty() {
                    return exc::raise_with_message(VALUE_ERROR, "empty separator");
                }
                if maxsplit < 0 {
                    s.rsplit(sep.as_str()).map(str::to_owned).collect()
                } else {
                    let limit = usize::try_from(maxsplit)
                        .unwrap_or(usize::MAX - 1)
                        .saturating_add(1);
                    let mut parts: Vec<String> =
                        s.rsplitn(limit, sep.as_str()).map(str::to_owned).collect();
                    parts.reverse();
                    parts
                }
            };
            str_list(parts)
        }
        "join" => {
            if let Some(err) = check_arity("str", method, args.len(), 1, 1) {
                return err;
            }
            let items = match crate::core::builtins::star_sequence(args[0]) {
                Ok(items) => items,
                Err(_) => {
                    // An iterator that raised mid-iteration keeps its own
                    // exception (difflib.restore raises ValueError); only a
                    // non-iterable argument is a `str.join` type error.
                    if exc::pending() {
                        return NONE;
                    }
                    return type_error("can only join an iterable".to_string());
                }
            };
            let mut out = String::new();
            for (index, item) in items.iter().enumerate() {
                let Some(part) = value::as_str(*item) else {
                    return type_error(format!(
                        "sequence item {}: expected str instance, {} found",
                        index,
                        value::type_name(*item)
                    ));
                };
                if index > 0 {
                    out.push_str(&s);
                }
                out.push_str(part);
            }
            value::str_alloc(out)
        }
        "partition" | "rpartition" => {
            if let Some(err) = check_arity("str", method, args.len(), 1, 1) {
                return err;
            }
            let Some(sep) = value::as_str(args[0]) else {
                return type_error(format!("must be str, not {}", value::type_name(args[0])));
            };
            if sep.is_empty() {
                return exc::raise_with_message(VALUE_ERROR, "empty separator");
            }
            let split = if method == "partition" {
                s.find(sep)
            } else {
                s.rfind(sep)
            };
            match split {
                Some(index) => value::tuple_new(vec![
                    value::str_alloc(s[..index].to_string()),
                    value::str_alloc(sep.to_string()),
                    value::str_alloc(s[index + sep.len()..].to_string()),
                ]),
                None if method == "partition" => value::tuple_new(vec![
                    value::str_alloc(s),
                    value::str_alloc(String::new()),
                    value::str_alloc(String::new()),
                ]),
                None => value::tuple_new(vec![
                    value::str_alloc(String::new()),
                    value::str_alloc(String::new()),
                    value::str_alloc(s),
                ]),
            }
        }
        "splitlines" => {
            if let Some(err) = check_arity("str", method, args.len(), 0, 1) {
                return err;
            }
            let keepends = args
                .first()
                .filter(|arg| **arg != NONE)
                .map(|arg| value::truthy(*arg))
                .unwrap_or(false);
            let result = value::list_new(Vec::new());
            let root = crate::heap::root_values(&[result]);
            let mut start = 0usize;
            let mut chars = s.char_indices().peekable();
            while let Some((index, ch)) = chars.next() {
                let mut width = ch.len_utf8();
                let is_break = matches!(
                    ch,
                    '\n' | '\r'
                        | '\x0b'
                        | '\x0c'
                        | '\x1c'
                        | '\x1d'
                        | '\x1e'
                        | '\u{85}'
                        | '\u{2028}'
                        | '\u{2029}'
                );
                if ch == '\r' {
                    if let Some(&(_, '\n')) = chars.peek() {
                        chars.next();
                        width += 1;
                    }
                }
                if is_break {
                    let end = if keepends { index + width } else { index };
                    let part = value::str_alloc(s[start..end].to_string());
                    container::list_append(result, part);
                    start = index + width;
                }
            }
            if start < s.len() {
                let part = value::str_alloc(s[start..].to_string());
                container::list_append(result, part);
            }
            crate::heap::release_roots(root);
            result
        }
        "translate" => {
            if let Some(err) = check_arity("str", method, args.len(), 1, 1) {
                return err;
            }
            if args[0] == NONE {
                return value::str_alloc(s);
            }
            let Some(table) = value::as_dict_data(args[0]) else {
                return type_error(format!(
                    "translate() argument must be a dict or None, not '{}'",
                    value::type_name(args[0])
                ));
            };
            let mut out = String::with_capacity(s.len());
            for ch in s.chars() {
                let Some(key) = value::encode_int(ch as i64) else {
                    out.push(ch);
                    continue;
                };
                if let Some(position) = table.find(key) {
                    let replacement = table.entries()[position].1;
                    if replacement == NONE {
                        continue;
                    }
                    if let Some(text) = value::as_str(replacement) {
                        out.push_str(text);
                    } else if let Some(ordinal) = value::as_integer(replacement) {
                        // Integer values name a replacement code point.
                        match u32::try_from(ordinal).ok().and_then(char::from_u32) {
                            Some(mapped) => out.push(mapped),
                            None => {
                                return exc::raise_with_message(
                                    VALUE_ERROR,
                                    "character mapping must be in range(0x110000)",
                                )
                            }
                        }
                    } else if value::is_bigint(replacement) {
                        return exc::raise_with_message(
                            VALUE_ERROR,
                            "character mapping must be in range(0x110000)",
                        );
                    } else {
                        return type_error(format!(
                            "character mapping must return integer, None or str, not '{}'",
                            value::type_name(replacement)
                        ));
                    }
                } else {
                    out.push(ch);
                }
            }
            value::str_alloc(out)
        }
        "replace" => {
            if let Some(err) = check_arity("str", method, args.len(), 2, 3) {
                return err;
            }
            let old = match str_arg(method, 1, args[0]) {
                Ok(s) => s,
                Err(err) => return err,
            };
            let new = match str_arg(method, 2, args[1]) {
                Ok(s) => s,
                Err(err) => return err,
            };
            let count = if args.len() == 3 {
                match int_arg(args[2]) {
                    Ok(n) => n,
                    Err(err) => return err,
                }
            } else {
                -1
            };
            let replaced = if count < 0 {
                s.replace(old.as_str(), new.as_str())
            } else {
                s.replacen(old.as_str(), new.as_str(), count as usize)
            };
            value::str_alloc(replaced)
        }
        "startswith" | "endswith" => {
            if let Some(err) = check_arity("str", method, args.len(), 1, 3) {
                return err;
            }
            // `start`/`end` are slice indices over characters, like `find`.
            let length = s.chars().count();
            let start = match args.get(1) {
                Some(arg) => match slice_bound(*arg, length, 0) {
                    Ok(index) => index,
                    Err(err) => return err,
                },
                None => 0,
            };
            let end = match args.get(2) {
                Some(arg) => match slice_bound(*arg, length, length) {
                    Ok(index) => index,
                    Err(err) => return err,
                },
                None => length,
            };
            let prefixes = match str_prefixes(method, args[0]) {
                Ok(prefixes) => prefixes,
                Err(err) => return err,
            };
            if start > end {
                return value::FALSE;
            }
            let window = &s[char_offset(&s, start)..char_offset(&s, end)];
            let matched = prefixes.iter().any(|prefix| {
                if method == "startswith" {
                    window.starts_with(prefix.as_str())
                } else {
                    window.ends_with(prefix.as_str())
                }
            });
            value::bool_value(matched)
        }
        "find" | "index" => {
            if let Some(err) = check_arity("str", method, args.len(), 1, 3) {
                return err;
            }
            let pat = match str_arg(method, 1, args[0]) {
                Ok(s) => s,
                Err(err) => return err,
            };
            let chars: Vec<char> = s.chars().collect();
            let length = chars.len() as i64;
            let mut start = match args.get(1).copied() {
                Some(argument) => match value::as_integer(argument) {
                    Some(index) => index,
                    None => {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            "find() index must be an integer",
                        )
                    }
                },
                None => 0,
            };
            if start < 0 {
                start += length;
            }
            start = start.clamp(0, length);
            let mut end = match args.get(2).copied() {
                Some(argument) => match value::as_integer(argument) {
                    Some(index) => index,
                    None => {
                        return exc::raise_with_message(TYPE_ERROR, "find() end must be an integer")
                    }
                },
                None => length,
            };
            if end < 0 {
                end += length;
            }
            end = end.clamp(0, length);
            if start > end {
                return str_search_result(method, -1);
            }
            let window: String = chars[start as usize..end as usize].iter().collect();
            let position = match window.find(pat.as_str()) {
                Some(byte) => start + window[..byte].chars().count() as i64,
                None => -1,
            };
            str_search_result(method, position)
        }
        "rfind" | "rindex" => {
            if let Some(err) = check_arity("str", method, args.len(), 1, 3) {
                return err;
            }
            let pat = match str_arg(method, 1, args[0]) {
                Ok(s) => s,
                Err(err) => return err,
            };
            let chars: Vec<char> = s.chars().collect();
            let length = chars.len() as i64;
            let start = match args.get(1).copied() {
                Some(argument) => match value::as_integer(argument) {
                    Some(index) => index,
                    None => {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            "rfind() index must be an integer",
                        )
                    }
                },
                None => 0,
            };
            let start = if start < 0 { start + length } else { start }.clamp(0, length);
            let end = match args.get(2).copied() {
                Some(argument) => match value::as_integer(argument) {
                    Some(index) => index,
                    None => {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            "rfind() end must be an integer",
                        )
                    }
                },
                None => length,
            };
            let end = if end < 0 { end + length } else { end }.clamp(0, length);
            if start > end {
                return str_search_result(method, -1);
            }
            let window: String = chars[start as usize..end as usize].iter().collect();
            let position = match window.rfind(pat.as_str()) {
                Some(byte) => start + window[..byte].chars().count() as i64,
                None => -1,
            };
            str_search_result(method, position)
        }
        // CPython only strips the affix when it is actually there; an empty
        // affix always matches, so those calls return the receiver unchanged.
        "removeprefix" | "removesuffix" => {
            if let Some(err) = check_arity("str", method, args.len(), 1, 1) {
                return err;
            }
            let affix = match str_arg(method, 1, args[0]) {
                Ok(s) => s,
                Err(err) => return err,
            };
            let stripped = if method == "removeprefix" {
                s.strip_prefix(affix.as_str())
            } else {
                s.strip_suffix(affix.as_str())
            };
            value::str_alloc(stripped.unwrap_or(s.as_str()).to_string())
        }
        "count" => {
            if let Some(err) = check_arity("str", method, args.len(), 1, 3) {
                return err;
            }
            let pat = match str_arg(method, 1, args[0]) {
                Ok(s) => s,
                Err(err) => return err,
            };
            // `start`/`end` are slice indices over characters, not bytes.
            let length = s.chars().count();
            let start = match args.get(1) {
                Some(arg) => match slice_bound(*arg, length, 0) {
                    Ok(index) => index,
                    Err(err) => return err,
                },
                None => 0,
            };
            let end = match args.get(2) {
                Some(arg) => match slice_bound(*arg, length, length) {
                    Ok(index) => index,
                    Err(err) => return err,
                },
                None => length,
            };
            let n = if start > end {
                // `start` past `end` selects no characters, so no pattern
                // (not even the empty one) can match.
                0
            } else {
                let hay = &s[char_offset(&s, start)..char_offset(&s, end)];
                if pat.is_empty() {
                    hay.chars().count() + 1
                } else {
                    hay.matches(pat.as_str()).count()
                }
            };
            ops::int_result(n as i64)
        }
        "encode" => {
            if let Some(err) = check_arity("str", method, args.len(), 0, 2) {
                return err;
            }
            // Route through the codec module so encoding names, aliases and
            // error handlers behave exactly like `str.encode` in CPython.
            let mut call_args = Vec::with_capacity(1 + args.len());
            call_args.push(obj);
            for (position, argument) in args.iter().enumerate() {
                if value::as_str(*argument).is_none() {
                    return type_error(format!(
                        "{method}() argument {} must be str, not {}",
                        position + 1,
                        value::type_name(*argument)
                    ));
                }
                call_args.push(*argument);
            }
            // A registered error handler runs Python code and may trigger a
            // collection, so the receiver and the codec arguments must
            // survive the call.
            let roots = crate::heap::root_values(&call_args);
            let result = crate::modules::codecs::call("encode", &call_args);
            crate::heap::release_roots(roots);
            result
        }
        "format" => match crate::format::call_format(&s, args) {
            Ok(text) => value::str_alloc(text),
            Err(error) => exc::raise_with_message(error.tag, &error.message),
        },
        "format_map" => {
            if args.len() != 1 {
                return type_error(format!(
                    "format_map() takes exactly one argument ({} given)",
                    args.len()
                ));
            }
            let mapping = args[0];
            let pairs = if value::as_match(mapping).is_some() {
                let dictionary = crate::modules::re::match_method(mapping, "groupdict", &[]);
                if exc::pending() {
                    return NONE;
                }
                value::mapping_pairs(dictionary)
                    .map(|pairs| pairs.to_vec())
                    .unwrap_or_default()
            } else {
                value::mapping_pairs(mapping)
                    .map(|pairs| pairs.to_vec())
                    .unwrap_or_default()
            };
            let mut positional = Vec::new();
            let mut named = Vec::new();
            for (key, item) in pairs {
                if let Some(name) = value::as_str(key) {
                    named.push((name.to_string(), item));
                } else if let Some(index) = value::as_integer(key) {
                    if index >= 0 {
                        let index = usize::try_from(index).unwrap_or(usize::MAX);
                        if positional.len() <= index {
                            positional.resize(index + 1, NONE);
                        }
                        positional[index] = item;
                    }
                }
            }
            match crate::format::call_format_kw(&s, &positional, &named) {
                Ok(text) => value::str_alloc(text),
                Err(error) => exc::raise_with_message(error.tag, &error.message),
            }
        }
        "isdigit" | "isalpha" | "isalnum" | "isspace" => {
            if let Some(err) = check_arity("str", method, args.len(), 0, 0) {
                return err;
            }
            let matches = |f: fn(char) -> bool| !s.is_empty() && s.chars().all(f);
            value::bool_value(match method {
                "isdigit" => matches(char::is_numeric),
                "isalpha" => matches(char::is_alphabetic),
                "isalnum" => matches(char::is_alphanumeric),
                _ => matches(char::is_whitespace),
            })
        }
        "isascii" => {
            if let Some(err) = check_arity("str", method, args.len(), 0, 0) {
                return err;
            }
            // CPython semantics: every character is at most U+007F. The empty
            // string is ASCII.
            value::bool_value(s.is_ascii())
        }
        "isidentifier" => {
            if let Some(err) = check_arity("str", method, args.len(), 0, 0) {
                return err;
            }
            value::bool_value(is_python_identifier(&s))
        }
        "isdecimal" | "isnumeric" => {
            if let Some(err) = check_arity("str", method, args.len(), 0, 0) {
                return err;
            }
            let decimal = method == "isdecimal";
            value::bool_value(
                !s.is_empty()
                    && s.chars().all(|ch| {
                        if decimal {
                            ch.is_ascii_digit()
                        } else {
                            ch.is_numeric()
                        }
                    }),
            )
        }
        "isprintable" => {
            if let Some(err) = check_arity("str", method, args.len(), 0, 0) {
                return err;
            }
            // CPython excludes control characters, separators other than the
            // ASCII space, and unassigned code points.
            value::bool_value(
                s.chars()
                    .all(|ch| ch == ' ' || (!ch.is_control() && ch != '\u{00A0}')),
            )
        }
        "istitle" => {
            if let Some(err) = check_arity("str", method, args.len(), 0, 0) {
                return err;
            }
            value::bool_value(is_title_case(&s))
        }
        // CPython semantics: at least one cased character, and no character
        // of the opposite case. Uncased characters (digits, punctuation) are
        // ignored, so `"ABC1"` is upper and `"abc1"` is lower.
        "isupper" | "islower" => {
            if let Some(err) = check_arity("str", method, args.len(), 0, 0) {
                return err;
            }
            let upper = method == "isupper";
            let mut cased = false;
            let mut matched = true;
            for ch in s.chars() {
                let wrong_case = if upper {
                    ch.is_lowercase()
                } else {
                    ch.is_uppercase()
                };
                if wrong_case {
                    matched = false;
                    break;
                }
                if ch.is_uppercase() || ch.is_lowercase() {
                    cased = true;
                }
            }
            value::bool_value(matched && cased)
        }
        _ => attribute_error(obj, method),
    }
}

/// `str.split(None, maxsplit)` semantics: leading whitespace is skipped,
/// fields are separated by whitespace runs, and the remainder after
/// `maxsplit` splits keeps its trailing whitespace.
fn split_whitespace_limit(text: &str, maxsplit: i64) -> Vec<String> {
    if maxsplit < 0 {
        return text.split_whitespace().map(str::to_owned).collect();
    }
    let mut parts = Vec::new();
    let mut rest = text;
    for _ in 0..maxsplit {
        let trimmed = rest.trim_start();
        if trimmed.is_empty() {
            return parts;
        }
        let end = trimmed.find(char::is_whitespace).unwrap_or(trimmed.len());
        parts.push(trimmed[..end].to_string());
        rest = &trimmed[end..];
    }
    let remainder = rest.trim_start();
    if !remainder.is_empty() {
        parts.push(remainder.to_string());
    }
    parts
}

/// Builds a list of freshly allocated strings.
///
/// GC: the list is allocated first and held in a tagged local, so the
/// conservative collector can see it across the per-item allocations; items
/// are pushed into the registered list incrementally instead of collecting
/// them in an unregistered `Vec` that a collection could not trace.
fn str_list(parts: Vec<String>) -> i64 {
    let result = value::list_new(Vec::new());
    for part in parts {
        let item = value::str_alloc(part);
        if let Some(mut items) = value::list_items_mut(result) {
            items.push(item);
            crate::heap::write_barrier_edge(result, item);
        }
    }
    result
}

// bytes

/// Copies a `bytes` argument, reporting a `TypeError` naming the 1-based
/// argument position otherwise.
fn bytes_arg(method: &str, position: usize, v: i64) -> Result<Vec<u8>, i64> {
    match value::as_bytes(v) {
        Some(bytes) => Ok(bytes.to_vec()),
        None => Err(type_error(format!(
            "{method}() argument {position} must be bytes, not {}",
            value::type_name(v)
        ))),
    }
}

/// Resolves a `bytes.startswith`/`bytes.endswith` prefix argument: a
/// bytes-like value or a tuple containing only `bytes`.
///
/// CPython accepts a `bytearray` as the single prefix (buffer protocol) but
/// tuple elements must be real `bytes` objects.
fn bytes_prefixes(method: &str, v: i64) -> Result<Vec<Vec<u8>>, i64> {
    if let Some(bytes) = value::as_bytes(v) {
        return Ok(vec![bytes.to_vec()]);
    }
    if let Some(items) = value::as_tuple(v) {
        let mut prefixes = Vec::with_capacity(items.len());
        for &item in items {
            let Some(bytes) = value::as_bytes(item) else {
                return Err(type_error(format!(
                    "tuple for {method} must only contain bytes, not {}",
                    value::type_name(item)
                )));
            };
            if value::as_bytearray(item).is_some() {
                return Err(type_error(format!(
                    "tuple for {method} must only contain bytes, not {}",
                    value::type_name(item)
                )));
            }
            prefixes.push(bytes.to_vec());
        }
        return Ok(prefixes);
    }
    Err(type_error(format!(
        "{method} first arg must be bytes or a tuple of bytes, not {}",
        value::type_name(v)
    )))
}

/// Builds a list of freshly allocated bytes objects, incrementally so the
/// conservative collector traces every element already appended.
fn bytes_list(parts: Vec<Vec<u8>>) -> i64 {
    let result = value::list_new(Vec::new());
    for part in parts {
        let item = value::bytes_new(part);
        if let Some(mut items) = value::list_items_mut(result) {
            items.push(item);
            crate::heap::write_barrier_edge(result, item);
        }
    }
    result
}

fn find_sub(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    if needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Finds the last occurrence of `needle` in `haystack`.
fn rfind_sub(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(haystack.len());
    }
    if needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).rposition(|w| w == needle)
}

/// Whether `byte` is one of the ASCII whitespace bytes `bytes.split` uses.
fn bytes_whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

/// `bytes.split(None, maxsplit)` / `bytes.rsplit(None, maxsplit)` semantics.
///
/// Leading (or trailing, for `rsplit`) whitespace is skipped, fields are
/// separated by whitespace runs, and the remainder after `maxsplit` splits
/// keeps the side of the data the split direction leaves unsplit.
fn split_bytes_whitespace(data: &[u8], maxsplit: i64, from_right: bool) -> Vec<Vec<u8>> {
    let limit = if maxsplit < 0 {
        usize::MAX
    } else {
        usize::try_from(maxsplit).unwrap_or(usize::MAX)
    };
    let mut parts = Vec::new();
    if from_right {
        let mut end = data.len();
        loop {
            while end > 0 && bytes_whitespace(data[end - 1]) {
                end -= 1;
            }
            if end == 0 {
                break;
            }
            if parts.len() == limit {
                parts.push(data[..end].to_vec());
                break;
            }
            let mut start = end;
            while start > 0 && !bytes_whitespace(data[start - 1]) {
                start -= 1;
            }
            parts.push(data[start..end].to_vec());
            end = start;
        }
        parts.reverse();
    } else {
        let mut index = 0;
        loop {
            while index < data.len() && bytes_whitespace(data[index]) {
                index += 1;
            }
            if index == data.len() {
                break;
            }
            if parts.len() == limit {
                parts.push(data[index..].to_vec());
                break;
            }
            let start = index;
            while index < data.len() && !bytes_whitespace(data[index]) {
                index += 1;
            }
            parts.push(data[start..index].to_vec());
        }
    }
    parts
}

/// `bytes.split(sep, maxsplit)` / `bytes.rsplit(sep, maxsplit)` semantics
/// with a non-empty separator; `maxsplit == 0` returns the whole value.
fn split_bytes_separator(
    data: &[u8],
    separator: &[u8],
    maxsplit: i64,
    from_right: bool,
) -> Vec<Vec<u8>> {
    if maxsplit == 0 {
        return vec![data.to_vec()];
    }
    let mut parts = Vec::new();
    if from_right {
        let mut end = data.len();
        let mut splits = 0i64;
        while maxsplit < 0 || splits < maxsplit {
            let Some(at) = rfind_sub(&data[..end], separator) else {
                break;
            };
            parts.push(data[at + separator.len()..end].to_vec());
            end = at;
            splits += 1;
        }
        parts.push(data[..end].to_vec());
        parts.reverse();
    } else {
        let mut pos = 0usize;
        let mut splits = 0i64;
        while maxsplit < 0 || splits < maxsplit {
            let Some(offset) = find_sub(&data[pos..], separator) else {
                break;
            };
            let at = pos + offset;
            parts.push(data[pos..at].to_vec());
            pos = at + separator.len();
            splits += 1;
        }
        parts.push(data[pos..].to_vec());
    }
    parts
}

fn count_sub(haystack: &[u8], needle: &[u8]) -> usize {
    if needle.is_empty() {
        return haystack.len() + 1;
    }
    let mut count = 0;
    let mut pos = 0;
    while pos + needle.len() <= haystack.len() {
        if &haystack[pos..pos + needle.len()] == needle {
            count += 1;
            pos += needle.len();
        } else {
            pos += 1;
        }
    }
    count
}

/// `bytes.hex(sep=..., bytes_per_sep=...)`: lowercase ASCII hex digits,
/// optionally grouped by `separator`.
///
/// A positive `bytes_per_sep` counts groups of that many bytes from the right;
/// a negative value counts from the left. `0`, or a magnitude at least the
/// data length, inserts no separator. This is CPython's `_Py_strhex_with_sep`
/// layout, including the shorter remainder group at the far end.
fn hex_bytes(data: &[u8], separator: Option<u8>, bytes_per_sep: i32) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let group = bytes_per_sep.unsigned_abs() as usize;
    // No separator requested, or a group wider than the data: plain digits.
    let Some(separator) = separator.filter(|_| group != 0 && group < data.len()) else {
        let mut out = String::with_capacity(data.len().saturating_mul(2));
        for &byte in data {
            out.push(DIGITS[(byte >> 4) as usize] as char);
            out.push(DIGITS[(byte & 0x0f) as usize] as char);
        }
        return out;
    };
    let separators = (data.len() - 1) / group;
    let left_anchored = bytes_per_sep < 0;
    let mut out = String::with_capacity(data.len().saturating_mul(2).saturating_add(separators));
    for (index, &byte) in data.iter().enumerate() {
        if index > 0
            && if left_anchored {
                // Negative counts anchor the boundaries at the left end.
                index.is_multiple_of(group)
            } else {
                // Positive counts anchor the boundaries at the right end.
                (data.len() - index).is_multiple_of(group)
            }
        {
            out.push(separator as char);
        }
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Converts the `bytes_per_sep` argument to a C `int` like Argument Clinic:
/// non-integers raise `TypeError`, values outside `i32` raise CPython's
/// `OverflowError`.
fn hex_bytes_per_sep(argument: i64) -> Result<i32, i64> {
    if let Some(number) = value::as_integer(argument) {
        return i32::try_from(number).map_err(|_| {
            exc::raise_with_message(OVERFLOW_ERROR, "Python int too large to convert to C int")
        });
    }
    if value::as_bigint(argument).is_some() {
        return Err(exc::raise_with_message(
            OVERFLOW_ERROR,
            "Python int too large to convert to C int",
        ));
    }
    Err(type_error(format!(
        "'{}' object cannot be interpreted as an integer",
        value::type_name(argument)
    )))
}

/// Validates one explicit `hex` separator, returning its ASCII byte.
///
/// CPython checks `len(sep)` first through the argument's length protocol,
/// then requires a `str` or `bytes` (a `bytearray`/`memoryview` of one element
/// has the right length but the wrong type), and only then the ASCII range.
/// A `str` counts code points, so a lone surrogate is one non-ASCII character.
fn hex_separator(argument: i64) -> Result<u8, i64> {
    let length = builtins::len(argument);
    if exc::pending() {
        return Err(length);
    }
    let length = value::as_integer(length).unwrap_or(0);
    if length != 1 {
        return Err(exc::raise_with_message(
            VALUE_ERROR,
            "sep must be length 1.",
        ));
    }
    if let Some(text) = value::as_str(argument) {
        let character = text.chars().next().expect("one code point");
        if !character.is_ascii() {
            return Err(exc::raise_with_message(VALUE_ERROR, "sep must be ASCII."));
        }
        return Ok(character as u8);
    }
    // `as_bytes` also borrows a `bytearray` payload, which CPython rejects.
    if value::as_bytearray(argument).is_none() {
        if let Some(bytes) = value::as_bytes(argument) {
            if bytes[0] >= 0x80 {
                return Err(exc::raise_with_message(VALUE_ERROR, "sep must be ASCII."));
            }
            return Ok(bytes[0]);
        }
    }
    Err(type_error("sep must be str or bytes.".to_string()))
}

/// Shared `bytes.hex`/`bytearray.hex` implementation.
///
/// `sep` and `bytes_per_sep` are `None` when the argument was omitted
/// (CPython's `NULL` default); an explicitly supplied value is validated even
/// when the data is empty. `bytes_per_sep` is converted first, matching the
/// order in which Argument Clinic parses the two arguments.
fn hex_method(data: &[u8], sep: Option<i64>, bytes_per_sep: Option<i64>) -> i64 {
    let bytes_per_sep = match bytes_per_sep {
        Some(argument) => match hex_bytes_per_sep(argument) {
            Ok(number) => number,
            Err(raised) => return raised,
        },
        None => 1,
    };
    let separator = match sep {
        Some(argument) => match hex_separator(argument) {
            Ok(separator) => Some(separator),
            Err(raised) => return raised,
        },
        None => None,
    };
    value::str_alloc(hex_bytes(data, separator, bytes_per_sep))
}

/// Binds `hex`'s two optional positional-or-keyword arguments.
///
/// CPython's parser first rejects more than two supplied arguments (counting
/// keywords), then reports duplicate bindings by name and position, then
/// unknown names. The messages mirror that parser.
fn bind_hex_arguments(
    receiver: &str,
    positional: &[i64],
    keywords: &[(String, i64)],
) -> Result<(Option<i64>, Option<i64>), i64> {
    if positional.len() > 2 || positional.len() + keywords.len() > 2 {
        return Err(type_error(format!(
            "hex() takes at most 2 arguments ({} given)",
            positional.len() + keywords.len()
        )));
    }
    let mut sep = positional.first().copied();
    let mut bytes_per_sep = positional.get(1).copied();
    let mut sep_from_keyword = false;
    let mut bytes_per_sep_from_keyword = false;
    for (name, argument) in keywords {
        match name.as_str() {
            "sep" => {
                if sep_from_keyword {
                    return Err(type_error(format!(
                        "{receiver}.hex() got multiple values for keyword argument 'sep'"
                    )));
                }
                if sep.is_some() {
                    return Err(type_error(
                        "argument for hex() given by name ('sep') and position (1)".to_string(),
                    ));
                }
                sep = Some(*argument);
                sep_from_keyword = true;
            }
            "bytes_per_sep" => {
                if bytes_per_sep_from_keyword {
                    return Err(type_error(format!(
                        "{receiver}.hex() got multiple values for keyword argument 'bytes_per_sep'"
                    )));
                }
                if bytes_per_sep.is_some() {
                    return Err(type_error(
                        "argument for hex() given by name ('bytes_per_sep') and position (2)"
                            .to_string(),
                    ));
                }
                bytes_per_sep = Some(*argument);
                bytes_per_sep_from_keyword = true;
            }
            _ => {
                return Err(type_error(format!(
                    "hex() got an unexpected keyword argument '{name}'"
                )))
            }
        }
    }
    Ok((sep, bytes_per_sep))
}

/// `obj.hex(...)` when the call supplies keywords.
fn hex_keyword_call(
    receiver: &str,
    data: &[u8],
    positional: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
    match bind_hex_arguments(receiver, positional, keywords) {
        Ok((sep, bytes_per_sep)) => hex_method(data, sep, bytes_per_sep),
        Err(raised) => raised,
    }
}

/// `bytes.replace`: returns `None` when the result size cannot be
/// represented (the caller raises `OverflowError`).
fn replace_bytes(data: &[u8], old: &[u8], new: &[u8], count: i64) -> Option<Vec<u8>> {
    let limit = if count < 0 {
        usize::MAX
    } else {
        count as usize
    };
    let max_hits = if old.is_empty() {
        data.len().saturating_add(1)
    } else {
        data.len() / old.len() + 1
    };
    let hits = if limit == usize::MAX {
        max_hits
    } else {
        limit.min(max_hits)
    };
    let capacity = hits
        .checked_mul(new.len())
        .and_then(|extra| data.len().checked_add(extra))
        .filter(|total| *total <= isize::MAX as usize)?;
    if old.is_empty() {
        let mut out = Vec::with_capacity(capacity);
        let mut inserted = 0;
        for index in 0..=data.len() {
            if inserted < limit {
                out.extend_from_slice(new);
                inserted += 1;
            }
            if index < data.len() {
                out.push(data[index]);
            }
        }
        return Some(out);
    }
    let mut out = Vec::with_capacity(capacity);
    let mut pos = 0;
    let mut done = 0;
    while done < limit {
        let Some(offset) = find_sub(&data[pos..], old) else {
            break;
        };
        let at = pos + offset;
        out.extend_from_slice(&data[pos..at]);
        out.extend_from_slice(new);
        pos = at + old.len();
        done += 1;
    }
    out.extend_from_slice(&data[pos..]);
    Some(out)
}

/// Trims characters from both ends (`left`/`right`) using either the `chars`
/// set or Unicode whitespace.
fn strip_str(data: &str, chars: Option<&str>, left: bool, right: bool) -> String {
    let Some(set) = chars else {
        return match (left, right) {
            (true, true) => data.trim(),
            (true, false) => data.trim_start(),
            _ => data.trim_end(),
        }
        .to_string();
    };
    let keep = |c: char| !set.contains(c);
    let mut start = 0;
    let mut end = data.len();
    if left {
        start = data
            .char_indices()
            .find(|&(_, c)| keep(c))
            .map_or(data.len(), |(offset, _)| offset);
    }
    if right {
        end = data[start..]
            .char_indices()
            .rev()
            .find(|&(_, c)| keep(c))
            .map_or(start, |(offset, c)| start + offset + c.len_utf8());
    }
    data[start..end].to_string()
}

/// Trims bytes from both ends (`left`/`right`) using either `chars` or ASCII
/// whitespace.
fn strip_bytes(data: &[u8], chars: Option<&[u8]>, left: bool, right: bool) -> Vec<u8> {
    let keep = |byte: u8| match chars {
        Some(set) => !set.contains(&byte),
        None => !matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c),
    };
    let mut start = 0;
    let mut end = data.len();
    if left {
        while start < end && !keep(data[start]) {
            start += 1;
        }
    }
    if right {
        while end > start && !keep(data[end - 1]) {
            end -= 1;
        }
    }
    data[start..end].to_vec()
}

/// Copies one `bytes.maketrans` operand from the buffer protocol.
///
/// `bytes`, `bytearray` and `memoryview` are accepted, like CPython's
/// `Py_buffer` converter; every other object reports the buffer-protocol
/// message instead of the byte-string wording used by value methods.
fn maketrans_buffer(argument: i64) -> Result<Vec<u8>, i64> {
    if let Some(bytes) = value::as_bytes(argument) {
        return Ok(bytes.to_vec());
    }
    if let Some(view) = value::as_memoryview(argument) {
        return value::memoryview_bytes(view)
            .map_err(|message| exc::raise_with_message(VALUE_ERROR, message));
    }
    Err(type_error(format!(
        "a bytes-like object is required, not '{}'",
        value::type_name(argument)
    )))
}

/// `bytes.maketrans(frm, to)`: 256-byte translation table for
/// `bytes.translate`/`bytearray.translate`.
///
/// The static method takes exactly the two buffers (CPython 3.14 dropped the
/// single-argument table form) and ignores any receiver.
fn bytes_maketrans(args: &[i64]) -> i64 {
    if let Some(err) = check_arity("bytes", "maketrans", args.len(), 2, 2) {
        return err;
    }
    let from = match maketrans_buffer(args[0]) {
        Ok(bytes) => bytes,
        Err(err) => return err,
    };
    let to = match maketrans_buffer(args[1]) {
        Ok(bytes) => bytes,
        Err(err) => return err,
    };
    if from.len() != to.len() {
        return exc::raise_with_message(VALUE_ERROR, "maketrans arguments must have same length");
    }
    let mut table: Vec<u8> = (0..=u8::MAX).collect();
    for (index, byte) in from.iter().enumerate() {
        table[*byte as usize] = to[index];
    }
    value::bytes_new(table)
}

/// Class-level methods reached through the `bytes` builtin type value.
///
/// `fromhex` reuses [`builtins::bytes_fromhex`], the CPython-faithful decoder
/// that also backs `bytearray.fromhex`; `maketrans` is the byte-sequence
/// static table builder.
fn bytes_class_method(obj: i64, method: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    match method {
        "fromhex" => {
            if !keywords.is_empty() {
                return type_error("fromhex() takes no keyword arguments".to_string());
            }
            if let Some(err) = check_arity("bytes", method, args.len(), 1, 1) {
                return err;
            }
            builtins::bytes_fromhex(args[0])
        }
        "maketrans" => {
            if !keywords.is_empty() {
                return type_error("maketrans() takes no keyword arguments".to_string());
            }
            bytes_maketrans(args)
        }
        _ => attribute_error(obj, method),
    }
}

/// Class-level methods reached through the `float` builtin type value.
///
/// `fromhex` parses CPython's hexadecimal floating-point spelling through
/// [`builtins::float_fromhex`].
fn float_class_method(obj: i64, method: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    match method {
        // `float.hex(x)` is the unbound descriptor: the receiver is the first
        // positional argument, exactly like a C method descriptor.
        "hex" => {
            if !keywords.is_empty() {
                return type_error("hex() takes no keyword arguments".to_string());
            }
            let Some((&receiver, rest)) = args.split_first() else {
                return type_error("unbound method float.hex() needs an argument".to_string());
            };
            float_method(receiver, method, rest)
        }
        "fromhex" => {
            if !keywords.is_empty() {
                return type_error("fromhex() takes no keyword arguments".to_string());
            }
            if let Some(err) = check_arity("float", method, args.len(), 1, 1) {
                return err;
            }
            builtins::float_fromhex(args[0])
        }
        "__getformat__" => {
            if !keywords.is_empty() {
                return type_error("__getformat__() takes no keyword arguments".to_string());
            }
            if let Some(err) = check_arity("float", method, args.len(), 1, 1) {
                return err;
            }
            let Some(format) = value::as_str(args[0]) else {
                return type_error(format!(
                    "__getformat__() argument must be str, not {}",
                    value::type_name(args[0])
                ));
            };
            match format {
                "double" | "float" => value::str_from_bytes(if cfg!(target_endian = "little") {
                    b"IEEE, little-endian"
                } else {
                    b"IEEE, big-endian"
                }),
                _ => crate::exc::raise_with_message(crate::exc::VALUE_ERROR, "unknown format code"),
            }
        }
        // Every other slot is the unbound descriptor: the first positional
        // argument is the receiver, exactly like `float.__eq__(a, b)`.
        _ => {
            if builtin_type_method_names("float").is_some_and(|names| names.contains(&method)) {
                let Some((&receiver, rest)) = args.split_first() else {
                    return type_error(format!(
                        "descriptor '{method}' of 'float' object needs an argument"
                    ));
                };
                return float_method(receiver, method, rest);
            }
            attribute_error(obj, method)
        }
    }
}

fn bytes_method(obj: i64, data: Vec<u8>, method: &str, args: &[i64]) -> i64 {
    match method {
        "__len__" => {
            if let Some(err) = check_arity("bytes", method, args.len(), 0, 0) {
                return err;
            }
            ops::int_result(data.len() as i64)
        }
        "__getitem__" => {
            if let Some(err) = check_arity("bytes", method, args.len(), 1, 1) {
                return err;
            }
            container::subscript(obj, args[0])
        }
        "__contains__" => {
            if let Some(err) = check_arity("bytes", method, args.len(), 1, 1) {
                return err;
            }
            ops::binop(ops::OP_IN, args[0], obj)
        }
        "__add__" | "__mul__" | "__rmul__" => {
            if let Some(err) = check_arity("bytes", method, args.len(), 1, 1) {
                return err;
            }
            let op = if method == "__add__" {
                ops::OP_ADD
            } else {
                ops::OP_MUL
            };
            ops::binop(op, obj, args[0])
        }
        // `bytes.maketrans` is a static method, so instances reach it too;
        // the receiver is ignored.
        "maketrans" => bytes_maketrans(args),
        "splitlines" => {
            if let Some(err) = check_arity("bytes", method, args.len(), 0, 1) {
                return err;
            }
            let keepends = args
                .first()
                .filter(|arg| **arg != NONE)
                .map(|arg| value::truthy(*arg))
                .unwrap_or(false);
            let mut lines = Vec::new();
            let mut start = 0usize;
            let mut index = 0usize;
            while index < data.len() {
                let break_len = match data[index] {
                    b'\n' => 1,
                    b'\r' => {
                        if data.get(index + 1) == Some(&b'\n') {
                            2
                        } else {
                            1
                        }
                    }
                    _ => {
                        index += 1;
                        continue;
                    }
                };
                let end = if keepends { index + break_len } else { index };
                lines.push(value::bytes_new(data[start..end].to_vec()));
                index += break_len;
                start = index;
            }
            if start < data.len() {
                lines.push(value::bytes_new(data[start..].to_vec()));
            }
            value::list_new(lines)
        }
        "decode" => {
            if let Some(err) = check_arity("bytes", method, args.len(), 0, 2) {
                return err;
            }
            // Decode a private copy: a registered error handler can resize or
            // mutate the original bytearray while this call is in progress.
            let source = value::bytes_new(data);
            let mut call_args = Vec::with_capacity(1 + args.len());
            call_args.push(source);
            for (position, argument) in args.iter().enumerate() {
                if value::as_str(*argument).is_none() {
                    return type_error(format!(
                        "{method}() argument {} must be str, not {}",
                        position + 1,
                        value::type_name(*argument)
                    ));
                }
                call_args.push(*argument);
            }
            let roots = crate::heap::root_values(&call_args);
            let result = crate::modules::codecs::call("decode", &call_args);
            crate::heap::release_roots(roots);
            result
        }
        "hex" => {
            if let Some(err) = check_arity("bytes", method, args.len(), 0, 2) {
                return err;
            }
            hex_method(&data, args.first().copied(), args.get(1).copied())
        }
        "expandtabs" => {
            if let Some(err) = check_arity("bytes", method, args.len(), 0, 1) {
                return err;
            }
            let tabsize = match args.first() {
                Some(arg) => match int_arg(*arg) {
                    Ok(n) => n.max(0) as usize,
                    Err(err) => return err,
                },
                None => 8,
            };
            // CPython treats a non-positive tabsize as "delete tabs" and
            // resets the column on every LF or CR byte.
            let mut out = Vec::with_capacity(data.len());
            let mut column = 0usize;
            for byte in data {
                match byte {
                    b'\t' => {
                        let padding = if tabsize == 0 {
                            0
                        } else {
                            tabsize - column % tabsize
                        };
                        out.extend(std::iter::repeat_n(b' ', padding));
                        column = column.saturating_add(padding);
                    }
                    b'\n' | b'\r' => {
                        out.push(byte);
                        column = 0;
                    }
                    _ => {
                        out.push(byte);
                        column = column.saturating_add(1);
                    }
                }
            }
            value::bytes_new(out)
        }
        "removeprefix" | "removesuffix" => {
            if let Some(err) = check_arity("bytes", method, args.len(), 1, 1) {
                return err;
            }
            let affix = match bytes_arg(method, 1, args[0]) {
                Ok(bytes) => bytes,
                Err(err) => return err,
            };
            let stripped = if method == "removeprefix" {
                data.strip_prefix(affix.as_slice())
            } else {
                data.strip_suffix(affix.as_slice())
            };
            value::bytes_new(stripped.unwrap_or(&data).to_vec())
        }
        "partition" | "rpartition" => {
            if let Some(err) = check_arity("bytes", method, args.len(), 1, 1) {
                return err;
            }
            let separator = match bytes_arg(method, 1, args[0]) {
                Ok(bytes) => bytes,
                Err(err) => return err,
            };
            if separator.is_empty() {
                return exc::raise_with_message(VALUE_ERROR, "empty separator");
            }
            let position = if method == "partition" {
                find_sub(&data, &separator)
            } else {
                rfind_sub(&data, &separator)
            };
            match position {
                Some(index) => value::tuple_new(vec![
                    value::bytes_new(data[..index].to_vec()),
                    value::bytes_new(separator.clone()),
                    value::bytes_new(data[index + separator.len()..].to_vec()),
                ]),
                None if method == "partition" => value::tuple_new(vec![
                    value::bytes_new(data),
                    value::bytes_new(Vec::new()),
                    value::bytes_new(Vec::new()),
                ]),
                None => value::tuple_new(vec![
                    value::bytes_new(Vec::new()),
                    value::bytes_new(Vec::new()),
                    value::bytes_new(data),
                ]),
            }
        }
        "translate" => {
            if let Some(err) = check_arity("bytes", method, args.len(), 1, 2) {
                return err;
            }
            // `bytes.translate(None, delete)` deletes the listed bytes and
            // leaves everything else unchanged.
            let table = match args[0] {
                NONE => None,
                value => match bytes_arg(method, 1, value) {
                    Ok(bytes) => Some(bytes),
                    Err(err) => return err,
                },
            };
            if let Some(table) = &table {
                if table.len() != 256 {
                    return exc::raise_with_message(
                        VALUE_ERROR,
                        "translation table must be 256 characters long",
                    );
                }
            }
            let delete = match args.get(1).copied() {
                Some(arg) if arg != NONE => match bytes_arg(method, 2, arg) {
                    Ok(bytes) => Some(bytes),
                    Err(err) => return err,
                },
                _ => None,
            };
            let mut out = Vec::with_capacity(data.len());
            for byte in &data {
                if delete
                    .as_ref()
                    .is_some_and(|removed| removed.contains(byte))
                {
                    continue;
                }
                out.push(match &table {
                    Some(table) => table[*byte as usize],
                    None => *byte,
                });
            }
            value::bytes_new(out)
        }
        "count" => {
            if let Some(err) = check_arity("bytes", method, args.len(), 1, 3) {
                return err;
            }
            let needle = match bytes_arg(method, 1, args[0]) {
                Ok(bytes) => bytes,
                Err(err) => return err,
            };
            // `bytes` bounds are plain byte offsets and clamp like slices.
            let start = match args.get(1) {
                Some(arg) => match slice_bound(*arg, data.len(), 0) {
                    Ok(index) => index,
                    Err(err) => return err,
                },
                None => 0,
            };
            let end = match args.get(2) {
                Some(arg) => match slice_bound(*arg, data.len(), data.len()) {
                    Ok(index) => index,
                    Err(err) => return err,
                },
                None => data.len(),
            };
            let n = if start > end {
                0
            } else {
                count_sub(&data[start..end], &needle)
            };
            ops::int_result(n as i64)
        }
        "find" | "index" | "rfind" | "rindex" => {
            if let Some(err) = check_arity("bytes", method, args.len(), 1, 3) {
                return err;
            }
            let needle = match bytes_arg(method, 1, args[0]) {
                Ok(bytes) => bytes,
                Err(err) => return err,
            };
            let length = data.len();
            let start = match args.get(1) {
                Some(arg) => match slice_bound(*arg, length, 0) {
                    Ok(index) => index,
                    Err(err) => return err,
                },
                None => 0,
            };
            let end = match args.get(2) {
                Some(arg) => match slice_bound(*arg, length, length) {
                    Ok(index) => index,
                    Err(err) => return err,
                },
                None => length,
            };
            let from_right = matches!(method, "rfind" | "rindex");
            let position = if start > end {
                None
            } else if from_right {
                rfind_sub(&data[start..end], &needle).map(|index| start + index)
            } else {
                find_sub(&data[start..end], &needle).map(|index| start + index)
            };
            match position {
                Some(index) => ops::int_result(index as i64),
                None if matches!(method, "index" | "rindex") => {
                    exc::raise_with_message(VALUE_ERROR, "subsection not found")
                }
                None => ops::int_result(-1),
            }
        }
        "startswith" | "endswith" | "replace" | "split" | "rsplit" | "strip" | "lstrip"
        | "rstrip" => {
            match method {
                "startswith" | "endswith" => {
                    if let Some(err) = check_arity("bytes", method, args.len(), 1, 3) {
                        return err;
                    }
                    let length = data.len();
                    let start = match args.get(1) {
                        Some(arg) => match slice_bound(*arg, length, 0) {
                            Ok(index) => index,
                            Err(err) => return err,
                        },
                        None => 0,
                    };
                    let end = match args.get(2) {
                        Some(arg) => match slice_bound(*arg, length, length) {
                            Ok(index) => index,
                            Err(err) => return err,
                        },
                        None => length,
                    };
                    let prefixes = match bytes_prefixes(method, args[0]) {
                        Ok(prefixes) => prefixes,
                        Err(err) => return err,
                    };
                    if start > end {
                        return value::FALSE;
                    }
                    let window = &data[start..end];
                    let matched = prefixes.iter().any(|prefix| {
                        if method == "startswith" {
                            window.starts_with(prefix)
                        } else {
                            window.ends_with(prefix)
                        }
                    });
                    value::bool_value(matched)
                }
                "replace" => {
                    if let Some(err) = check_arity("bytes", method, args.len(), 2, 3) {
                        return err;
                    }
                    let old = match bytes_arg(method, 1, args[0]) {
                        Ok(bytes) => bytes,
                        Err(err) => return err,
                    };
                    let new = match bytes_arg(method, 2, args[1]) {
                        Ok(bytes) => bytes,
                        Err(err) => return err,
                    };
                    let count = if args.len() == 3 {
                        match int_arg(args[2]) {
                            Ok(n) => n,
                            Err(err) => return err,
                        }
                    } else {
                        -1
                    };
                    match replace_bytes(&data, &old, &new, count) {
                        Some(out) => value::bytes_new(out),
                        None => exc::raise_with_message(OVERFLOW_ERROR, "integer overflow"),
                    }
                }
                "split" | "rsplit" => {
                    if let Some(err) = check_arity("bytes", method, args.len(), 0, 2) {
                        return err;
                    }
                    let maxsplit = match args.get(1) {
                        Some(arg) => match int_arg(*arg) {
                            Ok(n) => n,
                            Err(err) => return err,
                        },
                        None => -1,
                    };
                    let from_right = method == "rsplit";
                    let parts = if args.is_empty() || args[0] == NONE {
                        // Whitespace split drops empty fields; a negative
                        // maxsplit means "no limit".
                        split_bytes_whitespace(&data, maxsplit, from_right)
                    } else {
                        let separator = match bytes_arg(method, 1, args[0]) {
                            Ok(bytes) => bytes,
                            Err(err) => return err,
                        };
                        if separator.is_empty() {
                            return exc::raise_with_message(VALUE_ERROR, "empty separator");
                        }
                        split_bytes_separator(&data, &separator, maxsplit, from_right)
                    };
                    bytes_list(parts)
                }
                _ => {
                    if let Some(err) = check_arity("bytes", method, args.len(), 0, 1) {
                        return err;
                    }
                    let chars = if args.is_empty() || args[0] == NONE {
                        None
                    } else {
                        match bytes_arg(method, 1, args[0]) {
                            Ok(bytes) => Some(bytes),
                            Err(err) => return err,
                        }
                    };
                    let (left, right) = match method {
                        "lstrip" => (true, false),
                        "rstrip" => (false, true),
                        _ => (true, true),
                    };
                    value::bytes_new(strip_bytes(&data, chars.as_deref(), left, right))
                }
            }
        }
        "join" => {
            if let Some(err) = check_arity("bytes", method, args.len(), 1, 1) {
                return err;
            }
            let items = match crate::core::builtins::star_sequence(args[0]) {
                Ok(items) => items,
                Err(_) => {
                    if exc::pending() {
                        return NONE;
                    }
                    return type_error("can only join an iterable".to_string());
                }
            };
            let mut total = 0usize;
            for (index, item) in items.iter().enumerate() {
                let Some(part) = value::as_bytes(*item) else {
                    return type_error(format!(
                        "sequence item {}: expected a bytes-like object, {} found",
                        index,
                        value::type_name(*item)
                    ));
                };
                if index > 0 {
                    total = match total.checked_add(data.len()) {
                        Some(n) => n,
                        None => return exc::raise_with_message(OVERFLOW_ERROR, "integer overflow"),
                    };
                }
                total = match total.checked_add(part.len()) {
                    Some(n) if n <= isize::MAX as usize => n,
                    _ => return exc::raise_with_message(OVERFLOW_ERROR, "integer overflow"),
                };
            }
            let mut out = Vec::with_capacity(total);
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.extend_from_slice(&data);
                }
                if let Some(part) = value::as_bytes(*item) {
                    out.extend_from_slice(part);
                }
            }
            value::bytes_new(out)
        }
        "upper" | "lower" => {
            if let Some(err) = check_arity("bytes", method, args.len(), 0, 0) {
                return err;
            }
            let out = if method == "upper" {
                data.to_ascii_uppercase()
            } else {
                data.to_ascii_lowercase()
            };
            value::bytes_new(out)
        }
        "isalnum" | "isalpha" | "isascii" | "isdigit" | "islower" | "isspace" | "istitle"
        | "isupper" => {
            if let Some(err) = check_arity("bytes", method, args.len(), 0, 0) {
                return err;
            }
            let result = match method {
                "isascii" => data.iter().all(u8::is_ascii),
                "isalnum" => {
                    !data.is_empty() && data.iter().all(|byte| byte.is_ascii_alphanumeric())
                }
                "isalpha" => !data.is_empty() && data.iter().all(|byte| byte.is_ascii_alphabetic()),
                "isdigit" => !data.is_empty() && data.iter().all(|byte| byte.is_ascii_digit()),
                "isspace" => {
                    !data.is_empty()
                        && data
                            .iter()
                            .all(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c))
                }
                "islower" => {
                    let mut cased = false;
                    let mut ok = true;
                    for byte in &data {
                        if byte.is_ascii_lowercase() {
                            cased = true;
                        } else if byte.is_ascii_uppercase() {
                            ok = false;
                            break;
                        }
                    }
                    ok && cased
                }
                "isupper" => {
                    let mut cased = false;
                    let mut ok = true;
                    for byte in &data {
                        if byte.is_ascii_uppercase() {
                            cased = true;
                        } else if byte.is_ascii_lowercase() {
                            ok = false;
                            break;
                        }
                    }
                    ok && cased
                }
                _ => {
                    let mut cased = false;
                    let mut ok = true;
                    let mut previous_cased = false;
                    for byte in &data {
                        if byte.is_ascii_uppercase() {
                            if previous_cased {
                                ok = false;
                                break;
                            }
                            cased = true;
                        } else if byte.is_ascii_lowercase() {
                            if !previous_cased {
                                ok = false;
                                break;
                            }
                            cased = true;
                        }
                        previous_cased = byte.is_ascii_alphabetic();
                    }
                    ok && cased
                }
            };
            value::bool_value(result)
        }
        // `bytes` case mapping is ASCII-only: bytes outside `a`-`z`/`A`-`Z`
        // are copied unchanged, unlike `str`'s Unicode mapping.
        "capitalize" => {
            if let Some(err) = check_arity("bytes", method, args.len(), 0, 0) {
                return err;
            }
            let mut out = data;
            if let Some(first) = out.first_mut() {
                *first = first.to_ascii_uppercase();
            }
            for byte in out.iter_mut().skip(1) {
                *byte = byte.to_ascii_lowercase();
            }
            value::bytes_new(out)
        }
        "swapcase" => {
            if let Some(err) = check_arity("bytes", method, args.len(), 0, 0) {
                return err;
            }
            let mut out = data;
            for byte in &mut out {
                if byte.is_ascii_uppercase() {
                    *byte = byte.to_ascii_lowercase();
                } else if byte.is_ascii_lowercase() {
                    *byte = byte.to_ascii_uppercase();
                }
            }
            value::bytes_new(out)
        }
        // CPython's `stringlib_title`: the first ASCII letter after a
        // non-letter is uppercased and every other ASCII letter lowercased.
        "title" => {
            if let Some(err) = check_arity("bytes", method, args.len(), 0, 0) {
                return err;
            }
            let mut out = data;
            let mut previous_is_cased = false;
            for byte in &mut out {
                if byte.is_ascii_alphabetic() {
                    *byte = if previous_is_cased {
                        byte.to_ascii_lowercase()
                    } else {
                        byte.to_ascii_uppercase()
                    };
                    previous_is_cased = true;
                } else {
                    previous_is_cased = false;
                }
            }
            value::bytes_new(out)
        }
        _ => attribute_error(obj, method),
    }
}

// bytearray

/// Methods of a mutable `bytearray`.
///
/// Mutations go through [`value::bytearray_bytes_mut`]; the payload is never
/// borrowed across an allocation. Read-only transformations reuse
/// [`bytes_method`] and wrap a bytes result back into a `bytearray`, matching
/// CPython (`bytearray.replace` returns a `bytearray`, `split` a list of
/// them).
fn bytearray_method(obj: i64, method: &str, args: &[i64]) -> i64 {
    match method {
        "__add__" | "__mul__" | "__rmul__" => {
            if let Some(err) = check_arity("bytearray", method, args.len(), 1, 1) {
                return err;
            }
            let op = if method == "__add__" {
                ops::OP_ADD
            } else {
                ops::OP_MUL
            };
            ops::binop(op, obj, args[0])
        }
        // In-place repetition/additions mutate the receiver and return it.
        "__imul__" => {
            if let Some(err) = check_arity("bytearray", method, args.len(), 1, 1) {
                return err;
            }
            let Some(count) = container::index_or_none(args[0]) else {
                return type_error(format!(
                    "can't multiply sequence by non-int of type '{}'",
                    value::type_name(args[0])
                ));
            };
            let source = value::as_bytearray(obj).cloned().unwrap_or_default();
            let mut expanded =
                Vec::with_capacity(source.len().saturating_mul(count.max(0) as usize));
            for _ in 0..count.max(0) {
                expanded.extend_from_slice(&source);
            }
            if let Some(bytes) = value::bytearray_bytes_mut(obj) {
                bytes.clear();
                bytes.extend_from_slice(&expanded);
            }
            obj
        }
        "__iadd__" => {
            if let Some(err) = check_arity("bytearray", method, args.len(), 1, 1) {
                return err;
            }
            let added = ops::binop(ops::OP_ADD, obj, args[0]);
            if exc::pending() {
                return added;
            }
            let extra = value::as_bytearray(added).cloned().unwrap_or_default();
            if let Some(bytes) = value::bytearray_bytes_mut(obj) {
                bytes.clear();
                bytes.extend_from_slice(&extra);
            }
            obj
        }
        "__len__" => {
            if let Some(err) = check_arity("bytearray", method, args.len(), 0, 0) {
                return err;
            }
            ops::int_result(value::as_bytearray(obj).map_or(0, |bytes| bytes.len() as i64))
        }
        "__getitem__" => {
            if let Some(err) = check_arity("bytearray", method, args.len(), 1, 1) {
                return err;
            }
            container::subscript(obj, args[0])
        }
        "__setitem__" => {
            if let Some(err) = check_arity("bytearray", method, args.len(), 2, 2) {
                return err;
            }
            container::subscript_set(obj, args[0], args[1])
        }
        "__delitem__" => {
            if let Some(err) = check_arity("bytearray", method, args.len(), 1, 1) {
                return err;
            }
            container::delete_subscript(obj, args[0])
        }
        "__contains__" => {
            if let Some(err) = check_arity("bytearray", method, args.len(), 1, 1) {
                return err;
            }
            bytearray_contains(obj, args[0])
        }
        "append" => {
            if let Some(err) = check_arity("bytearray", method, args.len(), 1, 1) {
                return err;
            }
            let Some(byte) = byte_item(args[0]) else {
                return bytearray_item_error(args[0]);
            };
            match value::bytearray_bytes_mut(obj) {
                Some(bytes) => {
                    bytes.push(byte);
                    NONE
                }
                None => attribute_error(obj, method),
            }
        }
        // `bytearray.resize(n)`: grow with NUL bytes or truncate in place.
        "resize" => {
            if let Some(err) = check_arity("bytearray", method, args.len(), 1, 1) {
                return err;
            }
            let Ok(size) = int_arg(args[0]) else {
                return type_error(format!(
                    "'{}' object cannot be interpreted as an integer",
                    value::type_name(args[0])
                ));
            };
            if size < 0 {
                return exc::raise_with_message(
                    VALUE_ERROR,
                    &format!("Can only resize to positive sizes, got {size}"),
                );
            }
            let size = usize::try_from(size).unwrap_or(usize::MAX);
            match value::bytearray_bytes_mut(obj) {
                Some(bytes) => {
                    if size > bytes.len() && bytes.try_reserve(size - bytes.len()).is_err() {
                        return exc::raise_with_message(
                            exc::MEMORY_ERROR,
                            "bytearray resize: out of memory",
                        );
                    }
                    bytes.resize(size, 0);
                    NONE
                }
                None => attribute_error(obj, method),
            }
        }
        "extend" => {
            if let Some(err) = check_arity("bytearray", method, args.len(), 1, 1) {
                return err;
            }
            // A raising `__len__`/`__length_hint__` wins over the iteration
            // error, exactly as for `list.extend`.
            if let Err(error) = crate::builtins::length_hint_probe(args[0]) {
                return error;
            }
            let items = match builtins::star_sequence(args[0]) {
                Ok(items) => items,
                Err(err) => return err,
            };
            let mut appended = Vec::with_capacity(items.len());
            for item in items {
                let Some(byte) = byte_item(item) else {
                    return bytearray_item_error(item);
                };
                appended.push(byte);
            }
            match value::bytearray_bytes_mut(obj) {
                Some(bytes) => {
                    bytes.extend_from_slice(&appended);
                    NONE
                }
                None => attribute_error(obj, method),
            }
        }
        "insert" => {
            if let Some(err) = check_arity("bytearray", method, args.len(), 2, 2) {
                return err;
            }
            let Ok(raw) = int_arg(args[0]) else {
                return type_error(format!(
                    "'{}' object cannot be interpreted as an integer",
                    value::type_name(args[0])
                ));
            };
            let Some(byte) = byte_item(args[1]) else {
                return bytearray_item_error(args[1]);
            };
            match value::bytearray_bytes_mut(obj) {
                Some(bytes) => {
                    let len = bytes.len() as i64;
                    let index = if raw < 0 { (raw + len).max(0) } else { raw };
                    let position = (index as usize).min(bytes.len());
                    bytes.insert(position, byte);
                    NONE
                }
                None => attribute_error(obj, method),
            }
        }
        "pop" => {
            if let Some(err) = check_arity("bytearray", method, args.len(), 0, 1) {
                return err;
            }
            let Some(len) = value::as_bytearray(obj).map(|bytes| bytes.len()) else {
                return attribute_error(obj, method);
            };
            if len == 0 {
                return exc::raise_with_message(INDEX_ERROR, "pop from empty bytearray");
            }
            let raw = if args.is_empty() {
                -1
            } else {
                match int_arg(args[0]) {
                    Ok(raw) => raw,
                    Err(_) => {
                        return type_error(format!(
                            "'{}' object cannot be interpreted as an integer",
                            value::type_name(args[0])
                        ))
                    }
                }
            };
            let Some(position) = container::normalize_index(raw, len) else {
                return exc::raise_with_message(INDEX_ERROR, "pop index out of range");
            };
            match value::bytearray_bytes_mut(obj) {
                Some(bytes) => ops::int_result(bytes.remove(position) as i64),
                None => attribute_error(obj, method),
            }
        }
        "remove" => {
            if let Some(err) = check_arity("bytearray", method, args.len(), 1, 1) {
                return err;
            }
            let Some(byte) = byte_item(args[0]) else {
                return bytearray_item_error(args[0]);
            };
            match value::bytearray_bytes_mut(obj) {
                Some(bytes) => match bytes.iter().position(|&existing| existing == byte) {
                    Some(position) => {
                        bytes.remove(position);
                        NONE
                    }
                    None => exc::raise_with_message(VALUE_ERROR, "value not found in bytearray"),
                },
                None => attribute_error(obj, method),
            }
        }
        "reverse" => {
            if let Some(err) = check_arity("bytearray", method, args.len(), 0, 0) {
                return err;
            }
            if let Some(bytes) = value::bytearray_bytes_mut(obj) {
                bytes.reverse();
            }
            NONE
        }
        "clear" => {
            if let Some(err) = check_arity("bytearray", method, args.len(), 0, 0) {
                return err;
            }
            if let Some(bytes) = value::bytearray_bytes_mut(obj) {
                bytes.clear();
            }
            NONE
        }
        "copy" => {
            if let Some(err) = check_arity("bytearray", method, args.len(), 0, 0) {
                return err;
            }
            let copy = value::as_bytearray(obj).cloned().unwrap_or_default();
            value::bytearray_new(copy)
        }
        // Read-only byte-string methods; transformations return a bytearray.
        "decode" | "hex" | "count" | "find" | "startswith" | "endswith" | "maketrans" => {
            let data = value::as_bytearray(obj).cloned().unwrap_or_default();
            bytes_method(obj, data, method, args)
        }
        "replace" | "split" | "strip" | "lstrip" | "rstrip" | "join" | "upper" | "lower"
        | "capitalize" | "swapcase" | "title" | "removeprefix" | "removesuffix" => {
            let data = value::as_bytearray(obj).cloned().unwrap_or_default();
            let result = bytes_method(obj, data, method, args);
            if exc::pending() {
                return result;
            }
            bytes_result_as_bytearray(result)
        }
        _ => attribute_error(obj, method),
    }
}

/// Decodes one `bytearray.append`/`extend`/`insert`/`remove` argument.
///
/// An integer must be in `0..=255`; a length-1 bytes-like value is accepted
/// like CPython's buffer-protocol path.
fn byte_item(v: i64) -> Option<u8> {
    if let Some(byte) = container::byte_value(v) {
        return Some(byte);
    }
    match value::as_bytes(v) {
        Some([single]) => Some(*single),
        _ => None,
    }
}

/// Reports the CPython error for an invalid `bytearray` item.
fn bytearray_item_error(v: i64) -> i64 {
    if value::as_integer(v).is_some() {
        exc::raise_with_message(VALUE_ERROR, "byte must be in range(0, 256)")
    } else if value::as_bytes(v).is_some() {
        type_error("bytearray item must be a byte or a bytes-like value".to_string())
    } else {
        type_error(format!(
            "'{}' object cannot be interpreted as an integer",
            value::type_name(v)
        ))
    }
}

/// Wraps a bytes-method result back into `bytearray` (`split` returns a list
/// of bytearrays).
fn bytes_result_as_bytearray(result: i64) -> i64 {
    if let Some(bytes) = value::as_bytes(result) {
        return value::bytearray_new(bytes.to_vec());
    }
    if let Some(items) = value::as_list(result) {
        let source: Vec<i64> = items.to_vec();
        let output = value::list_new(Vec::new());
        for item in source {
            if let Some(bytes) = value::as_bytes(item) {
                let converted = value::bytearray_new(bytes.to_vec());
                container::list_append(output, converted);
            }
        }
        return output;
    }
    result
}

/// `x in bytearray`: an integer tests one byte, a bytes-like tests a
/// subsequence.
fn bytearray_contains(obj: i64, needle: i64) -> i64 {
    let Some(bytes) = value::as_bytearray(obj) else {
        return attribute_error(obj, "__contains__");
    };
    if let Some(single) = container::byte_value(needle) {
        return value::bool_value(bytes.contains(&single));
    }
    if let Some(pattern) = value::as_bytes(needle) {
        if pattern.is_empty() {
            return value::TRUE;
        }
        return value::bool_value(bytes.windows(pattern.len()).any(|window| window == pattern));
    }
    type_error(format!(
        "a bytes-like object is required, not '{}'",
        value::type_name(needle)
    ))
}

// memoryview

/// Item size of a native `struct` format character accepted by
/// `memoryview.cast`.
///
/// Runtime `memoryview` values stay byte-addressed: a cast view keeps the
/// exporter's whole byte window, so every buffer consumer (base64, binascii,
/// `tobytes`) still sees every byte. These sizes drive the reported
/// `itemsize`/`shape`/`strides` metadata and `tolist` element decoding.
fn memoryview_native_itemsize(code: char) -> Option<usize> {
    Some(match code {
        'b' | 'B' | 'c' | '?' => 1,
        'h' | 'H' | 'e' => 2,
        'i' | 'I' | 'f' => 4,
        'l' | 'L' => std::mem::size_of::<std::os::raw::c_long>(),
        'q' | 'Q' | 'd' => 8,
        'n' | 'N' => std::mem::size_of::<usize>(),
        'P' => std::mem::size_of::<*const u8>(),
        _ => return None,
    })
}

/// CPython's `memoryview.cast` format error.
fn memoryview_bad_cast_format() -> i64 {
    exc::raise_with_message(
        VALUE_ERROR,
        "memoryview: destination format must be a native single character format prefixed with an optional '@'",
    )
}

/// Parses `memoryview.cast`'s destination format: a native single character
/// with an optional `'@'` prefix, as CPython's parser accepts.
fn memoryview_cast_format(format: &str) -> Result<(char, usize), i64> {
    let mut chars = format.chars();
    let mut code = chars.next();
    if code == Some('@') {
        code = chars.next();
    }
    match (code, chars.next()) {
        (Some(code), None) => match memoryview_native_itemsize(code) {
            Some(itemsize) => Ok((code, itemsize)),
            None => Err(memoryview_bad_cast_format()),
        },
        _ => Err(memoryview_bad_cast_format()),
    }
}

/// Whether a format character is one of CPython's byte-sized cast formats.
///
/// `?` has item size 1 but is not a byte format for `memoryview.cast`'s
/// "cannot cast between two non-byte formats" rule.
fn memoryview_is_byte_format(code: char) -> bool {
    matches!(code, 'b' | 'B' | 'c')
}

/// Element width a view reports from its format character.
fn memoryview_element_size(view: &value::MemoryViewState) -> usize {
    memoryview_native_itemsize(view.format).unwrap_or(1)
}

/// Number of elements the view reports for `shape`/`strides`.
///
/// A strided (sliced) view keeps the runtime's byte-oriented window, so it
/// reports one element per visible byte.
fn memoryview_element_count(view: &value::MemoryViewState) -> usize {
    if view.stride != 1 {
        return view.len();
    }
    view.len() / memoryview_element_size(view)
}

/// Decodes one element of a native format from its native-endian bytes.
fn memoryview_element_from_bytes(code: char, bytes: &[u8]) -> Option<i64> {
    // Unsigned 64-bit values can exceed the tagged `int` range.
    fn unsigned(n: u64) -> i64 {
        match i64::try_from(n) {
            Ok(n) => ops::int_result(n),
            Err(_) => value::bigint_new(BigInt::from(n)),
        }
    }
    Some(match code {
        'B' => ops::int_result(*bytes.first()? as i64),
        'b' => ops::int_result(*bytes.first()? as i8 as i64),
        'c' => value::bytes_new(vec![*bytes.first()?]),
        '?' => value::bool_value(bytes.first().is_some_and(|byte| *byte != 0)),
        'h' => ops::int_result(i16::from_ne_bytes(bytes.try_into().ok()?) as i64),
        'H' => ops::int_result(u16::from_ne_bytes(bytes.try_into().ok()?) as i64),
        'i' => ops::int_result(i32::from_ne_bytes(bytes.try_into().ok()?) as i64),
        'I' => ops::int_result(u32::from_ne_bytes(bytes.try_into().ok()?) as i64),
        'l' => {
            // `c_long` is `i64` on LP64 targets but 32 bits on Windows, where
            // the cast is required.
            #[allow(clippy::unnecessary_cast)]
            let value = std::os::raw::c_long::from_ne_bytes(bytes.try_into().ok()?) as i64;
            ops::int_result(value)
        }
        'L' => {
            #[allow(clippy::unnecessary_cast)]
            let value = std::os::raw::c_ulong::from_ne_bytes(bytes.try_into().ok()?) as u64;
            unsigned(value)
        }
        'q' => ops::int_result(i64::from_ne_bytes(bytes.try_into().ok()?)),
        'Q' => unsigned(u64::from_ne_bytes(bytes.try_into().ok()?)),
        'n' => ops::int_result(isize::from_ne_bytes(bytes.try_into().ok()?) as i64),
        'N' => unsigned(usize::from_ne_bytes(bytes.try_into().ok()?) as u64),
        'P' => unsigned(usize::from_ne_bytes(bytes.try_into().ok()?) as u64),
        'e' => value::float_new(memoryview_half_to_f64(u16::from_ne_bytes(
            bytes.try_into().ok()?,
        ))),
        'f' => value::float_new(f32::from_ne_bytes(bytes.try_into().ok()?) as f64),
        'd' => value::float_new(f64::from_ne_bytes(bytes.try_into().ok()?)),
        _ => return None,
    })
}

/// IEEE-754 binary16 to `f64`, for the `'e'` format `memoryview.cast` accepts.
fn memoryview_half_to_f64(bits: u16) -> f64 {
    let sign = if bits & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exponent = ((bits >> 10) & 0x1f) as i32;
    let mantissa = (bits & 0x03ff) as f64;
    let magnitude = if exponent == 0 {
        // Subnormal: no implicit leading bit.
        mantissa * 2f64.powi(-24)
    } else if exponent == 0x1f {
        if mantissa == 0.0 {
            f64::INFINITY
        } else {
            f64::NAN
        }
    } else {
        (1.0 + mantissa / 1024.0) * 2f64.powi(exponent - 15)
    };
    sign * magnitude
}

/// `memoryview.tolist()`: decodes the byte window as elements of the view's
/// native format.
fn memoryview_element_list(view: &value::MemoryViewState) -> i64 {
    let bytes = match value::memoryview_bytes(view) {
        Ok(bytes) => bytes,
        Err(message) => return container::memoryview_error(message),
    };
    let size = memoryview_element_size(view);
    let count = bytes.len() / size;
    let mut items = Vec::with_capacity(count);
    for index in 0..count {
        let chunk = &bytes[index * size..(index + 1) * size];
        match memoryview_element_from_bytes(view.format, chunk) {
            Some(item) => items.push(item),
            None => {
                return type_error(format!(
                    "memoryview: format '{}' is not supported",
                    view.format
                ))
            }
        }
    }
    value::list_new(items)
}

/// `memoryview.cast(format[, shape])`.
///
/// The destination format is CPython's native single-character syntax (with
/// an optional `@` prefix). The runtime representation is byte-addressed, so
/// the new view keeps the same byte window and exporter; multi-byte formats
/// report their element width through `itemsize`/`shape`/`strides` while the
/// buffer still exposes every byte to `tobytes` and the C-style buffer
/// consumers. A shape is validated against the buffer size but not stored
/// (views are one-dimensional here).
fn memoryview_cast(view: &value::MemoryViewState, args: &[i64]) -> i64 {
    if args.is_empty() {
        return type_error("cast() missing required argument 'format' (pos 1)".to_string());
    }
    if args.len() > 2 {
        return type_error(format!(
            "cast() takes at most 2 arguments ({} given)",
            args.len()
        ));
    }
    let Some(format) = value::as_str(args[0]) else {
        return type_error(format!(
            "cast() argument 'format' must be str, not {}",
            value::type_name(args[0])
        ));
    };
    let (code, itemsize) = match memoryview_cast_format(format) {
        Ok(parsed) => parsed,
        Err(raised) => return raised,
    };
    // Every view the runtime builds is contiguous only with a unit byte
    // stride; slices with a step are rejected like CPython's non-C-contiguous
    // views.
    if view.stride != 1 {
        return type_error("memoryview: casts are restricted to C-contiguous views".to_string());
    }
    if !memoryview_is_byte_format(code) && !memoryview_is_byte_format(view.format) {
        return type_error("memoryview: cannot cast between two non-byte formats".to_string());
    }
    let nbytes = view.nbytes();
    let mut ndim = 1usize;
    if let Some(shape) = args.get(1) {
        // CPython rejects any explicit shape on an empty view before it looks
        // at the shape's contents.
        if nbytes == 0 {
            return type_error(
                "memoryview: cannot cast view with zeros in shape or strides".to_string(),
            );
        }
        let dimensions = if let Some(items) = value::as_tuple(*shape) {
            items.to_vec()
        } else if let Some(items) = value::as_list(*shape) {
            items.to_vec()
        } else {
            return type_error("shape must be a list or a tuple".to_string());
        };
        ndim = dimensions.len();
        let mut product: usize = 1;
        for dimension in dimensions {
            let Some(dimension) = value::as_integer(dimension) else {
                return type_error(
                    "memoryview.cast(): elements of shape must be integers".to_string(),
                );
            };
            if dimension <= 0 {
                return exc::raise_with_message(
                    VALUE_ERROR,
                    "memoryview.cast(): elements of shape must be integers > 0",
                );
            }
            let Ok(dimension) = usize::try_from(dimension) else {
                return type_error(
                    "memoryview: product(shape) * itemsize != buffer size".to_string(),
                );
            };
            product = match product.checked_mul(dimension) {
                Some(product) => product,
                None => {
                    return type_error(
                        "memoryview: product(shape) * itemsize != buffer size".to_string(),
                    )
                }
            };
        }
        if product.checked_mul(itemsize) != Some(nbytes) {
            return type_error("memoryview: product(shape) * itemsize != buffer size".to_string());
        }
    } else if !nbytes.is_multiple_of(itemsize) {
        return type_error("memoryview: length is not a multiple of itemsize".to_string());
    }
    value::memoryview_with_window(view.buffer, view.offset, view.len(), 1, code, ndim)
}

/// Methods and data attributes of a `memoryview`.
fn memoryview_method(obj: i64, method: &str, args: &[i64]) -> i64 {
    let Some(view) = value::as_memoryview(obj) else {
        return attribute_error(obj, method);
    };
    if view.released {
        return exc::raise_with_message(VALUE_ERROR, value::MEMORYVIEW_RELEASED);
    }
    match method {
        "tobytes" => {
            if let Some(err) = check_arity("memoryview", method, args.len(), 0, 0) {
                return err;
            }
            match value::memoryview_bytes(view) {
                Ok(bytes) => value::bytes_new(bytes),
                Err(message) => container::memoryview_error(message),
            }
        }
        "tolist" => {
            if let Some(err) = check_arity("memoryview", method, args.len(), 0, 0) {
                return err;
            }
            memoryview_element_list(view)
        }
        "release" => {
            if let Some(err) = check_arity("memoryview", method, args.len(), 0, 0) {
                return err;
            }
            if let Some(state) = value::memoryview_mut(obj) {
                state.released = true;
                state.buffer = NONE;
                state.length = 0;
            }
            NONE
        }
        "cast" => memoryview_cast(view, args),
        // `memoryview` is its own context manager: `with mv as view` yields
        // the view and `__exit__` releases it. `__exit__` returns `None`, so
        // it never suppresses an exception.
        "__enter__" => {
            if let Some(err) = check_arity("memoryview", method, args.len(), 0, 0) {
                return err;
            }
            obj
        }
        "__exit__" => {
            if let Some(err) = check_arity("memoryview", method, args.len(), 3, 3) {
                return err;
            }
            if let Some(state) = value::memoryview_mut(obj) {
                state.released = true;
                state.buffer = NONE;
                state.length = 0;
            }
            NONE
        }
        "__len__" => {
            if let Some(err) = check_arity("memoryview", method, args.len(), 0, 0) {
                return err;
            }
            ops::int_result(view.len() as i64)
        }
        "__getitem__" => {
            if let Some(err) = check_arity("memoryview", method, args.len(), 1, 1) {
                return err;
            }
            container::subscript(obj, args[0])
        }
        "__setitem__" => {
            if let Some(err) = check_arity("memoryview", method, args.len(), 2, 2) {
                return err;
            }
            container::subscript_set(obj, args[0], args[1])
        }
        "__contains__" => {
            if let Some(err) = check_arity("memoryview", method, args.len(), 1, 1) {
                return err;
            }
            let needle = args[0];
            let len = view.len();
            for index in 0..len {
                match value::memoryview_get(view, index) {
                    Ok(item) => {
                        if container::equals(item, needle) {
                            return value::TRUE;
                        }
                    }
                    Err(message) => return container::memoryview_error(message),
                }
            }
            value::FALSE
        }
        _ => attribute_error(obj, method),
    }
}

// dict views

/// Methods of `dict_keys`/`dict_values`/`dict_items`.
fn dict_view_method(obj: i64, method: &str, args: &[i64]) -> i64 {
    let Some(view) = value::as_dict_view(obj) else {
        return attribute_error(obj, method);
    };
    match method {
        "__len__" => {
            if let Some(err) = check_arity(view.kind.type_name(), method, args.len(), 0, 0) {
                return err;
            }
            ops::int_result(container::dict_view_len(view) as i64)
        }
        "__iter__" => {
            if let Some(err) = check_arity(view.kind.type_name(), method, args.len(), 0, 0) {
                return err;
            }
            value::iter_new(obj)
        }
        "__reduce__" | "__reduce_ex__" => {
            if let Some(err) = check_arity(view.kind.type_name(), method, args.len(), 0, 0) {
                return err;
            }
            type_error(format!("cannot pickle '{}' object", view.kind.type_name()))
        }
        "__contains__" => {
            if let Some(err) = check_arity(view.kind.type_name(), method, args.len(), 1, 1) {
                return err;
            }
            if view.kind != value::DictViewKind::Values
                && container::unhashable_name(args[0]).is_some()
            {
                return type_error(container::dict_key_unhashable_message(args[0]));
            }
            value::bool_value(container::dict_view_contains(view, args[0]))
        }
        "isdisjoint" => {
            if let Some(err) = check_arity(view.kind.type_name(), method, args.len(), 1, 1) {
                return err;
            }
            let items = match builtins::star_sequence(args[0]) {
                Ok(items) => items,
                Err(err) => return err,
            };
            for item in items {
                if container::dict_view_contains(view, item) {
                    return value::FALSE;
                }
            }
            value::TRUE
        }
        _ => attribute_error(obj, method),
    }
}

// range

/// CPython's `range.index` miss (`range.index(x): x not in range`).
fn range_index_value_error() -> i64 {
    exc::raise_with_message(VALUE_ERROR, "range.index(x): x not in range")
}

/// CPython's `_PySequence_IterSearch(INDEX)` miss for a non-integer needle
/// (`3.0 is not in sequence`).
fn range_sequence_index_error() -> i64 {
    exc::raise_with_message(VALUE_ERROR, "sequence.index(x): x not in sequence")
}

/// Encodes a non-negative position as a Python int, spilling to a heap
/// `BigInt` beyond `i64` (a range can hold more than `i64::MAX` members).
fn integer_from_u128(n: u128) -> i64 {
    match i64::try_from(n) {
        Ok(n) => ops::int_result(n),
        Err(_) => value::bigint_new(BigInt::from(n)),
    }
}

/// Walks a range with `_PySequence_IterSearch` semantics, calling `on_match`
/// for every position whose member equals `needle` and stopping when it
/// returns `true`.
///
/// CPython uses this element-wise search only for values that are not exact
/// integers (a float, an `int` subclass instance, a custom equality object);
/// the range is walked lazily so no members are materialised. `None` reports
/// a pending exception raised by a user `__eq__`.
fn range_search(
    bounds: &value::RangeBounds,
    needle: i64,
    on_match: &mut dyn FnMut(u128) -> bool,
) -> Option<()> {
    let length = value::range_walk_len(bounds);
    let mut position: u128 = 0;
    while position < length {
        let Some(item) = value::range_member_at(bounds, position) else {
            break;
        };
        // `range_member_at` returns the tagged integer; `ops::rich_equals` is
        // `PyObject_RichCompareBool`, so an `int` subclass's overridden
        // `__eq__` decides membership exactly as in CPython.
        if ops::rich_equals(item, needle) && on_match(position) {
            return Some(());
        }
        if exc::pending() {
            return None;
        }
        position += 1;
    }
    Some(())
}

/// Methods of a lazy `range` object.
///
/// `index`/`count` are CPython's one-argument `METH_O` methods. Exact integer
/// values use the membership arithmetic instead of iterating: the value must
/// lie on the range's progression, and the result is its 0-based step count.
/// Every other value falls back to a sequence search comparing members with
/// `==`, so `range(10).index(3.0)` reports position 3 and custom equality
/// objects participate exactly as in CPython.
fn range_method(obj: i64, method: &str, args: &[i64]) -> i64 {
    let Some(bounds) = value::range_bounds(obj) else {
        return attribute_error(obj, method);
    };
    match method {
        "__len__" => {
            if let Some(err) = check_arity("range", method, args.len(), 0, 0) {
                return err;
            }
            // `len(range(...))` converts the exact length to `Py_ssize_t`, so
            // a range longer than `sys.maxsize` raises; its members remain
            // reachable through indexing and slicing.
            match value::range_length_i64(&bounds) {
                Some(length) => ops::int_result(length),
                None => exc::raise_with_message(
                    OVERFLOW_ERROR,
                    "Python int too large to convert to C ssize_t",
                ),
            }
        }
        "__getitem__" => {
            if let Some(err) = check_arity("range", method, args.len(), 1, 1) {
                return err;
            }
            container::subscript(obj, args[0])
        }
        "__contains__" => {
            if let Some(err) = check_arity("range", method, args.len(), 1, 1) {
                return err;
            }
            ops::binop(ops::OP_IN, args[0], obj)
        }
        "__iter__" => {
            if let Some(err) = check_arity("range", method, args.len(), 0, 0) {
                return err;
            }
            value::iter_new(obj)
        }
        "count" => {
            if let Some(err) = check_arity("range", method, args.len(), 1, 1) {
                return err;
            }
            let needle = args[0];
            if !value::is_exact_integer(needle) {
                let mut count: i64 = 0;
                let done = range_search(&bounds, needle, &mut |_: u128| {
                    count += 1;
                    false
                });
                if done.is_none() {
                    return NONE;
                }
                return ops::int_result(count);
            }
            // An arithmetic membership hit can occur at most once.
            let found = ops::binop(ops::OP_IN, needle, obj);
            if exc::pending() {
                return NONE;
            }
            ops::int_result(if value::truthy(found) { 1 } else { 0 })
        }
        "index" => {
            if let Some(err) = check_arity("range", method, args.len(), 1, 1) {
                return err;
            }
            let needle = args[0];
            if !value::is_exact_integer(needle) {
                // CPython falls back to a sequence search for values that are
                // not exact integers; equality only decides membership, and
                // the reported result is the member's position.
                let mut found: Option<u128> = None;
                let done = range_search(&bounds, needle, &mut |position: u128| {
                    found = Some(position);
                    true
                });
                if done.is_none() {
                    return NONE;
                }
                return match found {
                    Some(position) => integer_from_u128(position),
                    None => range_sequence_index_error(),
                };
            }
            // Exact integer: the value must lie on the progression, and its
            // position is `(value - start) // step`, computed exactly so big
            // ranges and big members work (CPython's `range_index`).
            let Some(candidate) = value::to_bigint(needle) else {
                return range_index_value_error();
            };
            if !bounds.contains(&candidate) {
                return range_index_value_error();
            }
            value::bigint_new(bounds.position_of(&candidate))
        }
        _ => attribute_error(obj, method),
    }
}

// list

fn list_method(obj: i64, method: &str, args: &[i64]) -> i64 {
    match method {
        // The sequence protocol's dunders are readable and callable as bound
        // methods (`[].__getitem__`, `xs.__imul__(2)`), like CPython's
        // `list` method descriptors.
        "__len__" => {
            if let Some(err) = check_arity("list", method, args.len(), 0, 0) {
                return err;
            }
            ops::int_result(value::as_list(obj).map_or(0, |items| items.len() as i64))
        }
        "__getitem__" => {
            if let Some(err) = check_arity("list", method, args.len(), 1, 1) {
                return err;
            }
            container::subscript(obj, args[0])
        }
        "__setitem__" => {
            if let Some(err) = check_arity("list", method, args.len(), 2, 2) {
                return err;
            }
            container::subscript_set(obj, args[0], args[1])
        }
        "__delitem__" => {
            if let Some(err) = check_arity("list", method, args.len(), 1, 1) {
                return err;
            }
            container::delete_subscript(obj, args[0])
        }
        "__contains__" => {
            if let Some(err) = check_arity("list", method, args.len(), 1, 1) {
                return err;
            }
            ops::binop(ops::OP_IN, args[0], obj)
        }
        "__iter__" => {
            if let Some(err) = check_arity("list", method, args.len(), 0, 0) {
                return err;
            }
            value::iter_new(obj)
        }
        "__add__" | "__mul__" | "__rmul__" => {
            if let Some(err) = check_arity("list", method, args.len(), 1, 1) {
                return err;
            }
            let op = if method == "__add__" {
                ops::OP_ADD
            } else {
                ops::OP_MUL
            };
            ops::binop(op, obj, args[0])
        }
        "__iadd__" => {
            if let Some(err) = check_arity("list", method, args.len(), 1, 1) {
                return err;
            }
            let items = match builtins::star_sequence(args[0]) {
                Ok(items) => items,
                Err(err) => return err,
            };
            if let Some(mut destination) = value::list_items_mut(obj) {
                for item in items {
                    destination.push(item);
                    crate::heap::write_barrier_edge(obj, item);
                }
            }
            obj
        }
        "__imul__" => {
            if let Some(err) = check_arity("list", method, args.len(), 1, 1) {
                return err;
            }
            let Some(count) = container::index_or_none(args[0]) else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "can't multiply sequence by non-int of type '{}'",
                        value::type_name(args[0])
                    ),
                );
            };
            let source = value::as_list(obj).unwrap_or(&[]).to_vec();
            let total = source.len().saturating_mul(count.max(0) as usize);
            let mut expanded: Vec<i64> = Vec::with_capacity(total);
            for _ in 0..count.max(0) {
                expanded.extend_from_slice(&source);
            }
            if let Some(mut items) = value::list_items_mut(obj) {
                items.clear();
                for item in expanded {
                    items.push(item);
                    crate::heap::write_barrier_edge(obj, item);
                }
            }
            obj
        }
        "sort" => {
            if let Some(err) = check_arity("list", method, args.len(), 0, 2) {
                return err;
            }
            let key = args.first().copied().unwrap_or(NONE);
            let reverse = args.get(1).copied().unwrap_or(value::FALSE);
            // In-place, stable, with CPython's mutation detection around the
            // callbacks (the receiver is empty while they run).
            crate::core::sort::list_sort(obj, key, reverse)
        }
        "append" => {
            if let Some(err) = check_arity("list", method, args.len(), 1, 1) {
                return err;
            }
            if let Some(mut items) = value::list_items_mut(obj) {
                items.push(args[0]);
                crate::heap::write_barrier_edge(obj, args[0]);
            }
            NONE
        }
        "extend" => {
            if let Some(err) = check_arity("list", method, args.len(), 1, 1) {
                return err;
            }
            let source = args[0];
            // CPython asks the source for a length hint (and propagates a
            // raising `__len__`/`__length_hint__`) before iterating.
            if let Err(error) = crate::builtins::length_hint_probe(source) {
                return error;
            }
            // `xs.extend(xs)` must append the original snapshot once, not
            // iterate a list that is growing underneath the iterator.
            if source == obj {
                let snapshot = value::as_list(obj).unwrap_or(&[]).to_vec();
                if let Some(mut items) = value::list_items_mut(obj) {
                    for item in snapshot {
                        items.push(item);
                        crate::heap::write_barrier_edge(obj, item);
                    }
                }
                return NONE;
            }
            // Lists/tuples/sets/dicts keep their elements reachable while we
            // append; arbitrary iterables (generators in particular) may
            // produce a value that exists only in the loop local, so append it
            // immediately instead of collecting an unrooted Rust Vec.
            if let Some(items) = value::as_list(source)
                .or_else(|| value::as_tuple(source))
                .or_else(|| value::as_set(source))
            {
                let copied = items.to_vec();
                if let Some(mut target) = value::list_items_mut(obj) {
                    for item in copied {
                        target.push(item);
                        crate::heap::write_barrier_edge(obj, item);
                    }
                }
                return NONE;
            }
            if let Some(pairs) = value::as_dict(source) {
                let keys: Vec<i64> = pairs.iter().map(|(key, _)| *key).collect();
                if let Some(mut target) = value::list_items_mut(obj) {
                    for item in keys {
                        target.push(item);
                        crate::heap::write_barrier_edge(obj, item);
                    }
                }
                return NONE;
            }
            let iterator = crate::iter::iter_new(source);
            if exc::pending() {
                return NONE;
            }
            loop {
                let mut item = NONE;
                let produced = crate::iter::iter_next(iterator, &mut item);
                if exc::pending() {
                    return NONE;
                }
                if produced == 0 {
                    break;
                }
                if let Some(mut target) = value::list_items_mut(obj) {
                    target.push(item);
                    crate::heap::write_barrier_edge(obj, item);
                }
            }
            NONE
        }
        "insert" => {
            if let Some(err) = check_arity("list", method, args.len(), 2, 2) {
                return err;
            }
            let index = match int_arg(args[0]) {
                Ok(n) => n,
                Err(err) => return err,
            };
            let input = args[1];
            if let Some(mut items) = value::list_items_mut(obj) {
                let len = items.len() as i64;
                // Python clamps instead of rejecting out-of-range positions.
                let position = if index < 0 {
                    index.checked_add(len).unwrap_or(0).max(0)
                } else {
                    index.min(len)
                };
                items.insert(position as usize, input);
                crate::heap::write_barrier_edge(obj, input);
            }
            NONE
        }
        "remove" => {
            if let Some(err) = check_arity("list", method, args.len(), 1, 1) {
                return err;
            }
            let target = args[0];
            if let Some(mut items) = value::list_items_mut(obj) {
                match list_find(&items, target) {
                    Some(position) => {
                        // A user `__eq__` may mutate the list during the
                        // comparison (CPython's `list.remove` re-reads the
                        // size each step); the found index can therefore be
                        // stale. Clamping keeps that from panicking.
                        if position < items.len() {
                            items.remove(position);
                        }
                        NONE
                    }
                    None => {
                        // Drop the graph lock before allocating the exception.
                        drop(items);
                        exc::raise_with_message(VALUE_ERROR, "list.remove(x): x not in list")
                    }
                }
            } else {
                attribute_error(obj, method)
            }
        }
        "pop" => {
            if let Some(err) = check_arity("list", method, args.len(), 0, 1) {
                return err;
            }
            let index = if args.len() == 1 {
                match int_arg(args[0]) {
                    Ok(n) => Some(n),
                    Err(err) => return err,
                }
            } else {
                None
            };
            let mut items = match value::list_items_mut(obj) {
                Some(items) => items,
                None => return attribute_error(obj, method),
            };
            if items.is_empty() {
                // Drop the graph lock before allocating the exception.
                drop(items);
                return exc::raise_with_message(INDEX_ERROR, "pop from empty list");
            }
            let popped = match index {
                None => Some(items.pop().unwrap_or(NONE)),
                Some(raw) => container::normalize_index(raw, items.len())
                    .map(|position| items.remove(position)),
            };
            drop(items);
            match popped {
                Some(item) => item,
                None => exc::raise_with_message(INDEX_ERROR, "pop index out of range"),
            }
        }
        "clear" => {
            if let Some(err) = check_arity("list", method, args.len(), 0, 0) {
                return err;
            }
            if let Some(mut items) = value::list_items_mut(obj) {
                items.clear();
            }
            NONE
        }
        "reverse" => {
            if let Some(err) = check_arity("list", method, args.len(), 0, 0) {
                return err;
            }
            if let Some(mut items) = value::list_items_mut(obj) {
                items.reverse();
            }
            NONE
        }
        "copy" => {
            if let Some(err) = check_arity("list", method, args.len(), 0, 0) {
                return err;
            }
            let copied: Vec<i64> = value::as_list(obj).unwrap_or(&[]).to_vec();
            value::list_new(copied)
        }
        "count" => {
            if let Some(err) = check_arity("list", method, args.len(), 1, 1) {
                return err;
            }
            let target = args[0];
            let n = value::as_list(obj)
                .unwrap_or(&[])
                .iter()
                .filter(|&&item| container::equals(item, target))
                .count();
            ops::int_result(n as i64)
        }
        "index" => {
            // `list.index(value, start=0, stop=len)`: the bounds follow
            // `slice.indices` semantics, so they are clipped to the list and
            // negative positions count from the end. The search only covers
            // `[start, stop)`; a missing value raises `ValueError` naming it.
            if let Some(err) = check_arity("list", method, args.len(), 1, 3) {
                return err;
            }
            let target = args[0];
            let length = value::as_list(obj).map_or(0, |items| items.len());
            let start = match args.get(1) {
                Some(argument) => match slice_bound(*argument, length, 0) {
                    Ok(index) => index,
                    Err(err) => return err,
                },
                None => 0,
            };
            let stop = match args.get(2) {
                Some(argument) => match slice_bound(*argument, length, length) {
                    Ok(index) => index,
                    Err(err) => return err,
                },
                None => length,
            };
            let found = value::as_list(obj).and_then(|items| {
                // Both bounds are already clipped to `0..=length`, so the
                // window is valid; an inverted window selects nothing.
                items
                    .get(start..stop)
                    .and_then(|window| list_find(window, target))
                    .map(|offset| start + offset)
            });
            match found {
                Some(position) => ops::int_result(position as i64),
                None => exc::raise_with_message(
                    VALUE_ERROR,
                    &format!("{} is not in list", value::repr(target)),
                ),
            }
        }
        _ => attribute_error(obj, method),
    }
}

/// First position of `target` under Python equality.
fn list_find(items: &[i64], target: i64) -> Option<usize> {
    items
        .iter()
        .position(|&item| container::equals(item, target))
}

// tuple

fn tuple_method(obj: i64, method: &str, args: &[i64]) -> i64 {
    match method {
        "__len__" => {
            if let Some(err) = check_arity("tuple", method, args.len(), 0, 0) {
                return err;
            }
            ops::int_result(value::as_tuple(obj).map_or(0, |items| items.len() as i64))
        }
        "__getitem__" => {
            if let Some(err) = check_arity("tuple", method, args.len(), 1, 1) {
                return err;
            }
            container::subscript(obj, args[0])
        }
        "__contains__" => {
            if let Some(err) = check_arity("tuple", method, args.len(), 1, 1) {
                return err;
            }
            ops::binop(ops::OP_IN, args[0], obj)
        }
        "__iter__" => {
            if let Some(err) = check_arity("tuple", method, args.len(), 0, 0) {
                return err;
            }
            value::iter_new(obj)
        }
        "__add__" | "__mul__" | "__rmul__" => {
            if let Some(err) = check_arity("tuple", method, args.len(), 1, 1) {
                return err;
            }
            let op = if method == "__add__" {
                ops::OP_ADD
            } else {
                ops::OP_MUL
            };
            ops::binop(op, obj, args[0])
        }
        // `(1, 2).__getnewargs__()` is `((1, 2),)`, the constructor argument
        // the default reduction hands back to `tuple.__new__`. A tuple
        // subclass inherits it, so `copy`/`pickle` rebuild the contents.
        "__getnewargs__" => {
            if let Some(err) = check_arity("tuple", method, args.len(), 0, 0) {
                return err;
            }
            value::tuple_new(vec![value::tuple_new(
                value::as_tuple(obj).unwrap_or(&[]).to_vec(),
            )])
        }
        "count" => {
            if let Some(err) = check_arity("tuple", method, args.len(), 1, 1) {
                return err;
            }
            let target = args[0];
            let n = value::as_tuple(obj)
                .unwrap_or(&[])
                .iter()
                .filter(|&&item| container::equals(item, target))
                .count();
            ops::int_result(n as i64)
        }
        "index" => {
            if let Some(err) = check_arity("tuple", method, args.len(), 1, 1) {
                return err;
            }
            let target = args[0];
            match value::as_tuple(obj).and_then(|items| list_find(items, target)) {
                Some(position) => ops::int_result(position as i64),
                None => exc::raise_with_message(VALUE_ERROR, "tuple.index(x): x not in tuple"),
            }
        }
        _ => attribute_error(obj, method),
    }
}

// set

/// Calls `visit` with every element of `iterable`. `visit` returns `Ok(true)`
/// to continue, `Ok(false)` to stop early (a matching element already decided
/// the result), or `Err` to propagate a raised exception. Iteration errors
/// become `Err` with the pending-exception value.
fn for_each_element(
    iterable: i64,
    mut visit: impl FnMut(i64) -> Result<bool, i64>,
) -> Result<(), i64> {
    let iterator = crate::iter::iter_of(iterable);
    if exc::pending() {
        return Err(NONE);
    }
    loop {
        let mut item = NONE;
        let status = crate::iter::iter_next(iterator, &mut item);
        if exc::pending() {
            return Err(NONE);
        }
        if status == 0 {
            return Ok(());
        }
        if !visit(item)? {
            return Ok(());
        }
    }
}

/// A fresh `set` holding the current elements of `obj` (`set.copy`).
fn copy_set(obj: i64) -> i64 {
    let result = value::set_new(Vec::new());
    if let Some(items) = value::as_set(obj) {
        for &item in items {
            container::insert_set_item(result, item);
        }
    }
    result
}

/// A fresh `set` built from any iterable operand. Every element must be
/// hashable; the result is a heap object, so a generator operand may allocate
/// (`yield`) during the build without losing the elements already read.
fn set_operand(operand: i64) -> Result<i64, i64> {
    let result = value::set_new(Vec::new());
    for_each_element(operand, |item| {
        if let Some(err) = check_set_hashable(item) {
            return Err(err);
        }
        container::insert_set_item(result, item);
        Ok(true)
    })?;
    Ok(result)
}

/// Inserts every element of `operand` into `target` (`set.update` semantics).
/// Elements are inserted as they are read, so a failing iterator leaves the
/// earlier elements in place, as in CPython.
fn set_update_from(target: i64, operand: i64) -> Result<(), i64> {
    for_each_element(operand, |item| {
        if let Some(err) = check_set_hashable(item) {
            return Err(err);
        }
        container::insert_set_item(target, item);
        Ok(true)
    })
}

/// Restricts `target` to the elements contained in every operand
/// (`intersection`/`intersection_update` semantics).
fn set_intersect_into(target: i64, operands: &[i64]) -> Option<i64> {
    for &operand in operands {
        let other = match set_operand(operand) {
            Ok(other) => other,
            Err(err) => return Some(err),
        };
        let other_items = value::as_set(other).unwrap_or_default().to_vec();
        if let Some(mut items) = value::set_items_mut(target) {
            items.retain(|item| container::set_contains(&other_items, *item));
        }
    }
    None
}

/// Removes from `target` every element contained in an operand
/// (`difference`/`difference_update` semantics).
fn set_difference_into(target: i64, operands: &[i64]) -> Option<i64> {
    for &operand in operands {
        let other = match set_operand(operand) {
            Ok(other) => other,
            Err(err) => return Some(err),
        };
        let other_items = value::as_set(other).unwrap_or_default().to_vec();
        if let Some(mut items) = value::set_items_mut(target) {
            items.retain(|item| !container::set_contains(&other_items, *item));
        }
    }
    None
}

/// Flips membership in `target` for every element of `operand`
/// (`symmetric_difference`/`symmetric_difference_update` semantics).
fn set_symmetric_difference_into(target: i64, operand: i64) -> Option<i64> {
    let other = match set_operand(operand) {
        Ok(other) => other,
        Err(err) => return Some(err),
    };
    let other_items = value::as_set(other).unwrap_or_default().to_vec();
    if let Some(mut items) = value::set_items_mut(target) {
        for &item in &other_items {
            match container::set_find(items.as_slice(), item) {
                Some(index) => {
                    items.remove(index);
                }
                None => {
                    items.push(item);
                    crate::heap::write_barrier_edge(target, item);
                }
            }
        }
    }
    None
}

fn set_method(obj: i64, method: &str, args: &[i64]) -> i64 {
    match method {
        "__contains__" => {
            if let Some(err) = check_arity("set", method, args.len(), 1, 1) {
                return err;
            }
            let item = args[0];
            // CPython probes with the immutable form of a set operand, so a
            // plain set is accepted here; other unhashables keep the
            // set-element TypeError.
            if let Some(err) = container::set_lookup_error(item) {
                return err;
            }
            value::bool_value(container::set_contains_value(obj, item))
        }
        "__len__" => {
            if let Some(err) = check_arity("set", method, args.len(), 0, 0) {
                return err;
            }
            ops::int_result(value::as_set(obj).map_or(0, |items| items.len() as i64))
        }
        "add" => {
            if let Some(err) = check_arity("set", method, args.len(), 1, 1) {
                return err;
            }
            let item = args[0];
            if let Some(err) = check_set_hashable(item) {
                return err;
            }
            container::insert_set_item(obj, item);
            NONE
        }
        "remove" | "discard" => {
            if let Some(err) = check_arity("set", method, args.len(), 1, 1) {
                return err;
            }
            let item = args[0];
            if let Some(err) = container::set_lookup_error(item) {
                return err;
            }
            let position = container::set_find_value(obj, item);
            match position {
                Some(index) => {
                    if let Some(mut data) = value::set_data_mut(obj) {
                        data.remove(index);
                    }
                    NONE
                }
                None if method == "discard" => NONE,
                // The missing element is the KeyError's argument object.
                None => exc::raise_key_error(item),
            }
        }
        "clear" => {
            if let Some(err) = check_arity("set", method, args.len(), 0, 0) {
                return err;
            }
            if let Some(mut items) = value::set_items_mut(obj) {
                items.clear();
            }
            NONE
        }
        "pop" => {
            if let Some(err) = check_arity("set", method, args.len(), 0, 0) {
                return err;
            }
            let Some(mut items) = value::set_items_mut(obj) else {
                return attribute_error(obj, method);
            };
            match items.pop() {
                Some(item) => item,
                None => {
                    drop(items);
                    exc::raise_with_message(KEY_ERROR, "pop from an empty set")
                }
            }
        }
        "copy" => {
            if let Some(err) = check_arity("set", method, args.len(), 0, 0) {
                return err;
            }
            copy_set(obj)
        }
        "update" => {
            for &operand in args {
                if let Err(err) = set_update_from(obj, operand) {
                    return err;
                }
            }
            NONE
        }
        "union" => {
            let result = copy_set(obj);
            for &operand in args {
                if let Err(err) = set_update_from(result, operand) {
                    return err;
                }
            }
            result
        }
        "intersection" | "intersection_update" => {
            let target = if method == "intersection" {
                copy_set(obj)
            } else {
                obj
            };
            match set_intersect_into(target, args) {
                Some(err) => err,
                None if method == "intersection" => target,
                None => NONE,
            }
        }
        "difference" | "difference_update" => {
            let target = if method == "difference" {
                copy_set(obj)
            } else {
                obj
            };
            match set_difference_into(target, args) {
                Some(err) => err,
                None if method == "difference" => target,
                None => NONE,
            }
        }
        "symmetric_difference" | "symmetric_difference_update" => {
            if let Some(err) = check_arity("set", method, args.len(), 1, 1) {
                return err;
            }
            let target = if method == "symmetric_difference" {
                copy_set(obj)
            } else {
                obj
            };
            match set_symmetric_difference_into(target, args[0]) {
                Some(err) => err,
                None if method == "symmetric_difference" => target,
                None => NONE,
            }
        }
        "issuperset" | "issubset" => {
            if let Some(err) = check_arity("set", method, args.len(), 1, 1) {
                return err;
            }
            let other = match set_operand(args[0]) {
                Ok(other) => other,
                Err(err) => return err,
            };
            let Some(receiver) = value::as_set(obj) else {
                return attribute_error(obj, method);
            };
            let other_items = value::as_set(other).unwrap_or_default();
            let result = if method == "issuperset" {
                other_items
                    .iter()
                    .all(|item| container::set_contains_value(obj, *item))
            } else {
                receiver
                    .iter()
                    .all(|item| container::set_contains_value(other, *item))
            };
            value::bool_value(result)
        }
        "isdisjoint" => {
            if let Some(err) = check_arity("set", method, args.len(), 1, 1) {
                return err;
            }
            let Some(receiver) = value::as_set(obj) else {
                return attribute_error(obj, method);
            };
            // The receiver is copied because the operand may be a generator
            // that mutates it; its elements stay reachable through `obj`.
            let receiver = receiver.to_vec();
            let mut disjoint = true;
            // Hashability is checked per element and the scan stops at the
            // first shared element, so later operands are never examined.
            let outcome = for_each_element(args[0], |item| {
                if let Some(err) = check_set_hashable(item) {
                    return Err(err);
                }
                if container::set_contains(&receiver, item) {
                    disjoint = false;
                    return Ok(false);
                }
                Ok(true)
            });
            match outcome {
                Ok(()) => value::bool_value(disjoint),
                Err(err) => err,
            }
        }
        _ => attribute_error(obj, method),
    }
}

// dict

fn dict_method(obj: i64, method: &str, args: &[i64]) -> i64 {
    match method {
        // `d.fromkeys(...)` reaches an instance through the dict classmethod;
        // the instance receiver only decides the result's class.
        "fromkeys" => dict_fromkeys(obj, args),
        "__getitem__" => {
            if let Some(err) = check_arity("dict", method, args.len(), 1, 1) {
                return err;
            }
            container::subscript(obj, args[0])
        }
        "__setitem__" => {
            if let Some(err) = check_arity("dict", method, args.len(), 2, 2) {
                return err;
            }
            container::subscript_set(obj, args[0], args[1])
        }
        "__delitem__" => {
            if let Some(err) = check_arity("dict", method, args.len(), 1, 1) {
                return err;
            }
            container::delete_subscript(obj, args[0])
        }
        "__contains__" => {
            if let Some(err) = check_arity("dict", method, args.len(), 1, 1) {
                return err;
            }
            if let Some(err) = check_hashable(args[0]) {
                return err;
            }
            let found = value::as_dict_data(obj).is_some_and(|dict| dict.find(args[0]).is_some());
            if exc::pending() {
                return NONE;
            }
            value::bool_value(found)
        }
        "__len__" => {
            if let Some(err) = check_arity("dict", method, args.len(), 0, 0) {
                return err;
            }
            crate::ops::int_result(value::as_dict(obj).map_or(0, |pairs| pairs.len() as i64))
        }
        "get" => {
            if let Some(err) = check_arity("dict", method, args.len(), 1, 2) {
                return err;
            }
            if let Some(err) = check_hashable(args[0]) {
                return err;
            }
            let found = value::as_dict_data(obj).and_then(|dict| {
                dict.find(args[0])
                    .map(|position| dict.entries()[position].1)
            });
            match found {
                Some(value) => value,
                None => {
                    if args.len() == 2 {
                        args[1]
                    } else {
                        NONE
                    }
                }
            }
        }
        "setdefault" => {
            if let Some(err) = check_arity("dict", method, args.len(), 1, 2) {
                return err;
            }
            if let Some(err) = check_hashable(args[0]) {
                return err;
            }
            let key = args[0];
            let default = args.get(1).copied().unwrap_or(NONE);
            if let Some(position) = value::as_dict_data(obj).and_then(|dict| dict.find(key)) {
                return value::as_dict_data(obj)
                    .map(|dict| dict.entries()[position].1)
                    .unwrap_or(default);
            }
            if let Some(mut pairs) = value::dict_pairs_mut(obj) {
                container::dict_insert_barrier(obj, &mut pairs, key, default);
            }
            default
        }
        "keys" | "values" | "items" => {
            if let Some(err) = check_arity("dict", method, args.len(), 0, 0) {
                return err;
            }
            // Live views: no copy, no snapshot. The view observes the dict's
            // current contents for len/iteration/membership/repr.
            let kind = match method {
                "keys" => value::DictViewKind::Keys,
                "values" => value::DictViewKind::Values,
                _ => value::DictViewKind::Items,
            };
            value::dict_view_new(obj, kind)
        }
        "pop" => {
            if let Some(err) = check_arity("dict", method, args.len(), 1, 2) {
                return err;
            }
            if let Some(err) = check_hashable(args[0]) {
                return err;
            }
            let key = args[0];
            let mut pairs = match value::dict_pairs_mut(obj) {
                Some(pairs) => pairs,
                None => return attribute_error(obj, method),
            };
            match pairs.remove(key) {
                Some((_, value)) => value,
                None => {
                    // Drop the graph lock before allocating the exception.
                    drop(pairs);
                    if args.len() == 2 {
                        args[1]
                    } else {
                        // The missing key is the KeyError's argument object.
                        exc::raise_key_error(key)
                    }
                }
            }
        }
        "popitem" => {
            // `dict.popitem()` removes and returns the last inserted pair
            // (LIFO). Only the instance form is routed here; the unbound
            // `dict.popitem(mapping)` descriptor lives in `dict_native_method`,
            // which also accepts `defaultdict` and `dict` subclasses.
            if let Some(err) = check_arity("dict", method, args.len(), 0, 0) {
                return err;
            }
            dict_popitem(obj, obj)
        }
        "update" => {
            if let Some(err) = check_arity("dict", method, args.len(), 0, 1) {
                return err;
            }
            if args.is_empty() {
                return NONE;
            }
            if let Some(source) = value::as_dict(args[0]) {
                // Copy before mutating so `d.update(d)` cannot observe a moving
                // pair vector; existing keys keep their position, new ones
                // append.
                let source: Vec<(i64, i64)> = source.to_vec();
                if let Some(mut pairs) = value::dict_pairs_mut(obj) {
                    for (key, val) in source {
                        container::dict_insert_barrier(obj, &mut pairs, key, val);
                    }
                }
                return NONE;
            }
            dict_update_from_pairs(obj, args[0])
        }
        "copy" => {
            if let Some(err) = check_arity("dict", method, args.len(), 0, 0) {
                return err;
            }
            let pairs = value::as_dict(obj).unwrap_or(&[]).to_vec();
            value::dict_new(pairs)
        }
        "clear" => {
            if let Some(err) = check_arity("dict", method, args.len(), 0, 0) {
                return err;
            }
            if let Some(mut pairs) = value::dict_pairs_mut(obj) {
                pairs.clear();
            }
            NONE
        }
        _ => attribute_error(obj, method),
    }
}

// -------------------------------------------------------------------------
// Native `dict` subclasses
// -------------------------------------------------------------------------

/// Runs one unbound native `dict` mapping method.
///
/// `args[0]` is the mapping operand — a `dict`, a `defaultdict` or a native
/// `dict` subclass instance — and the rest are the method arguments. Keyword
/// pairs are accepted only by `__init__` and `update`. Every entry of the
/// native `dict` class is a bound-method value on a private marker class, so
/// the dispatcher routes `super().__setitem__(key, value)`,
/// `dict.__getitem__(mapping, key)` and `d.keys()` here (see
/// `value::dict_native_class`).
fn dict_native_method(method: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let Some(&receiver) = args.first() else {
        return type_error(format!(
            "descriptor '{method}' of 'dict' object needs an argument"
        ));
    };
    let rest = &args[1..];
    if method == "fromkeys" {
        return dict_fromkeys(receiver, rest);
    }
    let Some(storage) = dict_mapping_storage(receiver) else {
        return type_error(format!(
            "descriptor '{method}' for 'dict' objects doesn't apply to a '{}' object",
            value::type_name_of(receiver)
        ));
    };
    match method {
        "__init__" | "update" => dict_update(storage, rest, keywords),
        "__eq__" | "__ne__" => {
            if let Some(err) = check_arity("dict", method, rest.len(), 1, 1) {
                return err;
            }
            if let Some(err) = reject_dict_keywords(method, keywords) {
                return err;
            }
            let equal = match (
                value::mapping_pairs(receiver),
                value::mapping_pairs(rest[0]),
            ) {
                (Some(left), Some(right)) => dict_pairs_equal(left, right),
                _ => false,
            };
            value::bool_value(if method == "__eq__" { equal } else { !equal })
        }
        "__repr__" | "__str__" => {
            if let Some(err) = check_arity("dict", method, rest.len(), 0, 0) {
                return err;
            }
            if let Some(err) = reject_dict_keywords(method, keywords) {
                return err;
            }
            // A `dict` subclass renders exactly like a dict, never with the
            // subclass's own `<... object>` form.
            value::str_alloc(value::repr(storage))
        }
        "__iter__" => {
            if let Some(err) = check_arity("dict", method, rest.len(), 0, 0) {
                return err;
            }
            if let Some(err) = reject_dict_keywords(method, keywords) {
                return err;
            }
            crate::iter::iter_new(storage)
        }
        "__reversed__" => {
            if let Some(err) = check_arity("dict", method, rest.len(), 0, 0) {
                return err;
            }
            if let Some(err) = reject_dict_keywords(method, keywords) {
                return err;
            }
            dict_reversed_iter(storage)
        }
        "__or__" | "__ror__" => {
            if let Some(err) = check_arity("dict", method, rest.len(), 1, 1) {
                return err;
            }
            if let Some(err) = reject_dict_keywords(method, keywords) {
                return err;
            }
            let Some(other) = value::mapping_pairs(rest[0]) else {
                return value::NOT_IMPLEMENTED;
            };
            let other = other.to_vec();
            // `dict | other` builds a plain dict in CPython, never the subclass.
            let (first, second) = if method == "__or__" {
                (dict_pairs_snapshot(storage), other)
            } else {
                (other, dict_pairs_snapshot(storage))
            };
            let result = value::dict_new(first);
            let roots = crate::heap::root_values(std::slice::from_ref(&result));
            for (key, item) in second {
                container::dict_set(result, key, item);
                if exc::pending() {
                    break;
                }
            }
            crate::heap::release_roots(roots);
            result
        }
        "__ior__" => {
            if let Some(err) = check_arity("dict", method, rest.len(), 1, 1) {
                return err;
            }
            if let Some(err) = reject_dict_keywords(method, keywords) {
                return err;
            }
            let result = dict_update(storage, rest, &[]);
            if exc::pending() {
                return result;
            }
            receiver
        }
        "popitem" => {
            if let Some(err) = check_arity("dict", method, rest.len(), 0, 0) {
                return err;
            }
            if let Some(err) = reject_dict_keywords(method, keywords) {
                return err;
            }
            dict_popitem(receiver, storage)
        }
        // CPython's `dict.__getitem__` slot calls a subclass's `__missing__`
        // hook on a cache miss, so `collections.Counter`-style mappings and
        // `urllib.parse._Quoter` keep their lookups. A plain `dict` has no
        // hook and still raises `KeyError`.
        "__getitem__" => {
            if let Some(err) = reject_dict_keywords(method, keywords) {
                return err;
            }
            if let Some(err) = check_arity("dict", method, rest.len(), 1, 1) {
                return err;
            }
            let key = rest[0];
            if let Some(found) = value::as_dict_data(storage)
                .and_then(|dict| dict.find(key).map(|position| dict.entries()[position].1))
            {
                return found;
            }
            if exc::pending() {
                return NONE;
            }
            if value::as_instance(receiver).is_some() {
                if let Some(class) = value::instance_class_value(receiver) {
                    if let Some(value::ClassEntry::Method(_, function)) =
                        value::class_lookup(class, "__missing__")
                    {
                        if !value::is_native_dict_method(function) {
                            let arguments = [key];
                            return call(
                                receiver,
                                b"__missing__".as_ptr(),
                                11,
                                arguments.len(),
                                arguments.as_ptr(),
                            );
                        }
                    }
                }
            }
            exc::raise_key_error(key)
        }
        "__setitem__" | "__delitem__" | "__contains__" | "__len__" | "get" | "keys" | "values"
        | "items" | "setdefault" | "pop" | "copy" | "clear" => {
            if let Some(err) = reject_dict_keywords(method, keywords) {
                return err;
            }
            dict_method(storage, method, rest)
        }
        _ => attribute_error(receiver, method),
    }
}

/// Full-argv trampoline of the native `dict.__init__` entry.
///
/// The declared `(self, *args, **kwargs)` signature binds through
/// [`call_user_method_kw`] for class instantiation and `super().__init__(...)`
/// calls, which invoke this with the three bound slots.
pub(crate) extern "C" fn dict_init_entry(argv: *const i64) -> i64 {
    dict_keyword_entry(argv, "__init__")
}

/// Full-argv trampoline of the native `dict.update` entry.
pub(crate) extern "C" fn dict_update_entry(argv: *const i64) -> i64 {
    dict_keyword_entry(argv, "update")
}

fn dict_keyword_entry(argv: *const i64, method: &str) -> i64 {
    if argv.is_null() {
        return type_error(format!("dict.{method}() received no argument buffer"));
    }
    // SAFETY: the binder passes the three slots the signature declares.
    let slots = unsafe { std::slice::from_raw_parts(argv, 3) };
    let roots = crate::heap::root_values(slots);
    let mut args: Vec<i64> = Vec::with_capacity(2);
    args.push(slots[0]);
    // The shared binder installs `*args` as a list for native bodies but as
    // a tuple for `BoundMethod` values, whose body is not `Native` even when
    // its full entry is a native trampoline (these dict trampolines are the
    // only such values). Accept both representations.
    if let Some(items) = value::as_list(slots[1]).or_else(|| value::as_tuple(slots[1])) {
        args.extend_from_slice(items);
    }
    let keywords: Vec<(String, i64)> = value::as_dict(slots[2])
        .map(|pairs| {
            pairs
                .iter()
                .filter_map(|(name, item)| {
                    value::as_str(*name).map(|name| (name.to_string(), *item))
                })
                .collect()
        })
        .unwrap_or_default();
    let result = dict_native_method(method, &args, &keywords);
    crate::heap::release_roots(roots);
    result
}

/// The real dict holding a mapping operand's entries.
///
/// A plain `dict` is its own storage; a native `dict` subclass instance gets
/// its reserved storage dict, created on demand.
fn dict_mapping_storage(receiver: i64) -> Option<i64> {
    if value::as_dict_data(receiver).is_some() {
        return Some(receiver);
    }
    value::native_dict_data(receiver, true)
}

/// `dict.__init__`/`dict.update`: merge one optional source and the keywords.
///
/// `dict.__init__` never clears an existing mapping, so both entry points share
/// this merge; CPython keeps the entries of an already-initialised subclass.
fn dict_update(storage: i64, rest: &[i64], keywords: &[(String, i64)]) -> i64 {
    if rest.len() > 1 {
        return type_error(format!(
            "dict expected at most 1 argument, got {}",
            rest.len()
        ));
    }
    if let Some(&source) = rest.first() {
        // Any mapping source (`dict`, `defaultdict`, a `dict` subclass
        // instance) contributes pairs; everything else is an iterable of
        // two-item sequences.
        if let Some(pairs) = value::mapping_pairs(source) {
            let pairs = pairs.to_vec();
            if let Some(mut target) = value::dict_pairs_mut(storage) {
                for (key, item) in pairs {
                    container::dict_insert_barrier(storage, &mut target, key, item);
                }
            }
        } else {
            let result = dict_method(storage, "update", std::slice::from_ref(&source));
            if exc::pending() {
                return result;
            }
        }
    }
    for (name, item) in keywords {
        let key = value::str_alloc(name.clone());
        let roots = crate::heap::root_values(&[key, *item]);
        if let Some(mut pairs) = value::dict_pairs_mut(storage) {
            container::dict_insert_barrier(storage, &mut pairs, key, *item);
        }
        crate::heap::release_roots(roots);
        if exc::pending() {
            return NONE;
        }
    }
    NONE
}

fn dict_popitem(receiver: i64, storage: i64) -> i64 {
    let last = value::as_dict(storage).and_then(|pairs| pairs.last().map(|(key, _)| *key));
    let Some(key) = last else {
        return exc::raise_with_message(KEY_ERROR, "popitem(): dictionary is empty");
    };
    let Some(mut pairs) = value::dict_pairs_mut(storage) else {
        return attribute_error(receiver, "popitem");
    };
    match pairs.remove(key) {
        Some((key, item)) => {
            drop(pairs);
            // The pair no longer belongs to the mapping, so nothing else keeps
            // it reachable while the result tuple allocates.
            let roots = crate::heap::root_values(&[key, item]);
            let result = value::tuple_new(vec![key, item]);
            crate::heap::release_roots(roots);
            result
        }
        None => {
            drop(pairs);
            exc::raise_with_message(KEY_ERROR, "popitem(): dictionary is empty")
        }
    }
}

/// `reversed(d)`: an iterator over the mapping's keys from the last inserted.
fn dict_reversed_iter(storage: i64) -> i64 {
    let mut keys: Vec<i64> = value::as_dict(storage)
        .map(|pairs| pairs.iter().map(|(key, _)| *key).collect())
        .unwrap_or_default();
    keys.reverse();
    let items = value::list_new(keys);
    let roots = crate::heap::root_values(std::slice::from_ref(&items));
    let iterator = crate::iter::iter_new(items);
    crate::heap::release_roots(roots);
    iterator
}

/// `dict.fromkeys(iterable, value=None)`.
///
/// `dict.fromkeys` builds a plain dict, while a subclass's classmethod builds
/// an instance of that subclass, exactly like CPython.
fn dict_fromkeys(receiver: i64, rest: &[i64]) -> i64 {
    let Some(&source) = rest.first() else {
        return type_error(format!(
            "fromkeys expected at least 1 argument, got {}",
            rest.len()
        ));
    };
    let default = rest.get(1).copied().unwrap_or(NONE);
    // `dict.fromkeys` (the native class) builds a plain dict; a subclass binds
    // its own class and builds an instance of it.
    let class = if value::as_class(receiver).is_some() {
        if value::is_native_dict_class(receiver) {
            NONE
        } else {
            receiver
        }
    } else if value::as_dict(receiver).is_some() {
        // A plain dict instance reached through its classmethod builds a
        // plain dict, like `dict.fromkeys`.
        NONE
    } else if let Some(class) = value::instance_class_value(receiver) {
        class
    } else {
        return type_error(format!(
            "descriptor 'fromkeys' for 'dict' objects doesn't apply to a '{}' object",
            value::type_name_of(receiver)
        ));
    };
    if class != NONE {
        let instance = value::instance_new(class);
        let roots = crate::heap::root_values(std::slice::from_ref(&instance));
        let storage = value::native_dict_data(instance, true).unwrap_or(NONE);
        let filled = dict_store_keys(storage, source, default);
        crate::heap::release_roots(roots);
        return if exc::pending() { filled } else { instance };
    }
    let storage = value::dict_new(Vec::new());
    let roots = crate::heap::root_values(std::slice::from_ref(&storage));
    let result = dict_store_keys(storage, source, default);
    crate::heap::release_roots(roots);
    if exc::pending() {
        result
    } else {
        storage
    }
}

/// Inserts every item of `source` with `default`; returns `NONE` on success.
fn dict_store_keys(storage: i64, source: i64, default: i64) -> i64 {
    let iterator = crate::iter::iter_new(source);
    if exc::pending() {
        return NONE;
    }
    let roots = crate::heap::root_values(&[iterator, default]);
    loop {
        let mut item = NONE;
        let status = crate::iter::iter_next(iterator, &mut item);
        if exc::pending() {
            break;
        }
        if status == 0 {
            break;
        }
        container::dict_set(storage, item, default);
        if exc::pending() {
            break;
        }
    }
    crate::heap::release_roots(roots);
    NONE
}

fn dict_pairs_equal(left: &[(i64, i64)], right: &[(i64, i64)]) -> bool {
    left.len() == right.len()
        && left.iter().all(|(key, item)| {
            container::dict_find(right, *key)
                .map(|position| container::equals(*item, right[position].1))
                .unwrap_or(false)
        })
}

fn dict_pairs_snapshot(storage: i64) -> Vec<(i64, i64)> {
    value::as_dict(storage)
        .map(|pairs| pairs.to_vec())
        .unwrap_or_default()
}

/// Rejects keywords for a native `dict` method that declares none.
fn reject_dict_keywords(method: &str, keywords: &[(String, i64)]) -> Option<i64> {
    keywords
        .first()
        .map(|_| type_error(format!("dict.{method}() takes no keyword arguments")))
}

/// `d.update(iterable)`: copies an iterable of key/value pairs into `d`.
///
/// CPython accepts any iterable whose elements are two-item sequences, so each
/// element must be a list or tuple of exactly two values; other shapes report
/// the same `TypeError`/`ValueError` wording as `dict(iterable)`. Keys must be
/// hashable, and pairs are inserted as they are read, so an iterator that
/// yields from `d`'s own items observes the updates made so far.
fn dict_update_from_pairs(obj: i64, source: i64) -> i64 {
    let iterator = crate::iter::iter_new(source);
    if exc::pending() {
        return NONE;
    }
    let mut index = 0usize;
    loop {
        let mut item = NONE;
        let status = crate::iter::iter_next(iterator, &mut item);
        if exc::pending() {
            return NONE;
        }
        if status == 0 {
            break;
        }
        let Some(items) = value::as_list(item).or_else(|| value::as_tuple(item)) else {
            return type_error(format!(
                "cannot convert dictionary update sequence element #{} to a sequence",
                index
            ));
        };
        if items.len() != 2 {
            return exc::raise_with_message(
                VALUE_ERROR,
                &format!(
                    "dictionary update sequence element #{} has length {}; 2 is required",
                    index,
                    items.len()
                ),
            );
        }
        let (key, val) = (items[0], items[1]);
        if let Some(err) = check_hashable(key) {
            return err;
        }
        if let Some(mut pairs) = value::dict_pairs_mut(obj) {
            container::dict_insert_barrier(obj, &mut pairs, key, val);
        }
        index += 1;
    }
    NONE
}

/// Rejects dict keys that Python considers unhashable (`list`, `dict`,
/// `iterator`, a bytes-like mutable/view value, or a tuple containing one).
fn check_hashable(key: i64) -> Option<i64> {
    container::unhashable_name(key).map(|_| type_error(container::dict_key_unhashable_message(key)))
}

/// Rejects unhashable set elements with CPython 3.14's contextual message.
fn check_set_hashable(item: i64) -> Option<i64> {
    container::unhashable_name(item)
        .map(|_| type_error(container::set_element_unhashable_message(item)))
}

// lock (`_thread.allocate_lock()`)

/// Methods of a `_thread` lock. The object owns a `Mutex<bool>`/`Condvar`
/// pair, so a blocking `acquire()` waits on the condition variable and never
/// holds the heap mutex. While waiting it is parked for the stop-the-world
/// collector (via `heap::blocking_enter`/`blocking_leave`), so its live
/// values stay scannable and the collector never waits on an unaccounted
/// thread.
fn lock_method(obj: i64, method: &str, args: &[i64]) -> i64 {
    let Some(lock) = value::as_lock(obj) else {
        return attribute_error(obj, method);
    };
    match method {
        "__enter__" => {
            if let Some(err) = check_arity("lock", method, args.len(), 0, 0) {
                return err;
            }
            lock.acquire(true);
            obj
        }
        "__exit__" => {
            if let Some(err) = check_arity("lock", method, args.len(), 3, 3) {
                return err;
            }
            if !lock.release() {
                return exc::raise_with_message(RUNTIME_ERROR, "release unlocked lock");
            }
            NONE
        }
        "acquire" => {
            if let Some(err) = check_arity("lock", method, args.len(), 0, 2) {
                return err;
            }
            // CPython's default is blocking; any truthy value means blocking,
            // which is what `lock.acquire(False)` relies on. A trailing `None`
            // slot is how an omitted `blocking` keyword reaches us, so it keeps
            // the default rather than reading as false. `timeout` is an
            // optional number of seconds; a negative value means "no timeout".
            let blocking = match args.first().copied() {
                None | Some(NONE) => true,
                Some(v) => value::truthy(v),
            };
            let timeout = match args.get(1).copied() {
                None => None,
                Some(v) => match value::num_of(v) {
                    Some(value::Num::Int(n)) => Some(n as f64),
                    Some(value::Num::Float(f)) => Some(f),
                    None => {
                        return type_error(format!(
                            "'timeout' must be a number, not {}",
                            value::type_name(v)
                        ))
                    }
                },
            };
            if !blocking && timeout.is_some() {
                return exc::raise_with_message(
                    VALUE_ERROR,
                    "can't specify a timeout for a non-blocking call",
                );
            }
            value::bool_value(lock.acquire_timed(blocking, timeout))
        }
        "release" => {
            if let Some(err) = check_arity("lock", method, args.len(), 0, 0) {
                return err;
            }
            if lock.release() {
                NONE
            } else {
                let message = if lock.is_reentrant() {
                    "cannot release un-acquired lock"
                } else {
                    "release unlocked lock"
                };
                exc::raise_with_message(RUNTIME_ERROR, message)
            }
        }
        "locked" => {
            if let Some(err) = check_arity("lock", method, args.len(), 0, 0) {
                return err;
            }
            value::bool_value(lock.locked())
        }
        // `lock._at_fork_reinit()`: CPython resets a lock after `fork()`
        // (`concurrent.futures.thread` calls it while rebuilding its worker
        // queue). Both `Lock` and `RLock` accept it; it always returns None.
        "_at_fork_reinit" => {
            if let Some(err) = check_arity("lock", method, args.len(), 0, 0) {
                return err;
            }
            lock.at_fork_reinit();
            NONE
        }
        // `RLock._is_owned()`: whether the calling thread holds the lock.
        // A non-blocking acquire from the owner only raises the recursion
        // depth, so it is undone immediately; from another thread it fails.
        "_is_owned" => {
            if !lock.is_reentrant() {
                return attribute_error(obj, method);
            }
            if let Some(err) = check_arity("lock", method, args.len(), 0, 0) {
                return err;
            }
            if !lock.locked() {
                return value::FALSE;
            }
            if lock.acquire(false) {
                lock.release();
                value::TRUE
            } else {
                value::FALSE
            }
        }
        _ => attribute_error(obj, method),
    }
}

// threading.Thread / Event, queue.Queue, multiprocessing.Process / Queue

thread_local! {
    /// Event objects (which also back `threading.Condition`) entered or
    /// acquired by this thread, innermost last. The native Condition lock
    /// protocol is a no-op, so this stack supplies `_is_owned` and balances
    /// `with condition:` without changing the event flag used by `wait`.
    static OWNED_EVENTS: RefCell<Vec<i64>> = const { RefCell::new(Vec::new()) };
}

/// Parses an optional timeout: `None` stays `None`, numbers become a
/// non-negative duration.
fn timeout_argument(method: &str, v: i64) -> Result<Option<Duration>, i64> {
    if v == NONE {
        return Ok(None);
    }
    let seconds = match value::num_of(v) {
        Some(value::Num::Int(n)) => n as f64,
        Some(value::Num::Float(f)) => f,
        None => {
            return Err(type_error(format!(
                "{method}() timeout must be a number, not {}",
                value::type_name(v)
            )))
        }
    };
    if seconds.is_nan() || seconds < 0.0 {
        return Err(exc::raise_with_message(
            VALUE_ERROR,
            "'timeout' must be a non-negative number",
        ));
    }
    if !seconds.is_finite() || seconds >= MAX_TIMEOUT_SECONDS {
        return Err(exc::raise_with_message(
            OVERFLOW_ERROR,
            "timeout is too large",
        ));
    }
    Ok(Some(Duration::from_secs_f64(seconds)))
}

/// Upper bound for a parsed timeout (~31 years). Keeps `Instant + Duration`
/// and `Duration::from_secs_f64` far away from their overflow limits.
const MAX_TIMEOUT_SECONDS: f64 = 1_000_000_000.0;

fn thread_method(obj: i64, method: &str, args: &[i64]) -> i64 {
    let Some(thread) = value::as_thread(obj) else {
        return attribute_error(obj, method);
    };
    match method {
        "start" => {
            if let Some(err) = check_arity("Thread", method, args.len(), 0, 0) {
                return err;
            }
            if value::as_function(thread.target).is_none() {
                return type_error("thread target is not callable".to_string());
            }
            if thread.started.swap(true, Ordering::AcqRel) {
                return exc::raise_with_message(RUNTIME_ERROR, "threads can only be started once");
            }
            // Copy the owned inputs before spawning: the child registration
            // may switch the heap to shared mode, so no reference into the
            // Thread object is read across that call.
            let target = thread.target;
            let argv = thread.args.clone();
            let finished = thread.finished.clone();
            // Snapshot `daemon` with the other owned inputs: the child's
            // `current_thread()` placeholder reads it from the registry.
            let daemon = thread.daemon.load(Ordering::Acquire);
            match modules::spawn_thread(target, argv, Some(finished), daemon) {
                Ok(id) => {
                    // `obj` keeps the Thread object reachable; re-derive the
                    // reference instead of carrying one across the spawn.
                    if let Some(thread) = value::as_thread(obj) {
                        thread.id.store(id, Ordering::Release);
                    }
                    NONE
                }
                Err(message) => {
                    if let Some(thread) = value::as_thread(obj) {
                        thread.started.store(false, Ordering::Release);
                    }
                    exc::raise_with_message(RUNTIME_ERROR, &message)
                }
            }
        }
        "join" => {
            if let Some(err) = check_arity("Thread", method, args.len(), 0, 1) {
                return err;
            }
            if !thread.started.load(Ordering::Acquire) {
                return exc::raise_with_message(
                    RUNTIME_ERROR,
                    "cannot join thread before it is started",
                );
            }
            if thread.joined.load(Ordering::Acquire) {
                return NONE;
            }
            // `join(timeout)` waits only for the deadline and leaves the
            // thread joinable; the no-timeout form reaps it.
            if let Some(timeout) = args.first().copied() {
                let seconds = if let Some(integer) = value::as_integer(timeout) {
                    integer as f64
                } else if let Some(float) = value::as_float(timeout) {
                    float
                } else {
                    return type_error("Thread.join() timeout must be a number".to_string());
                };
                if seconds < 0.0 {
                    return exc::raise_with_message(VALUE_ERROR, "timeout value must be positive");
                }
                let deadline =
                    std::time::Instant::now() + std::time::Duration::from_secs_f64(seconds);
                while !thread.finished.load(Ordering::Acquire)
                    && std::time::Instant::now() < deadline
                {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                return NONE;
            }
            let id = thread.id.load(Ordering::Acquire);
            match modules::join_spawned(id) {
                Ok(()) => {
                    if let Some(thread) = value::as_thread(obj) {
                        thread.joined.store(true, Ordering::Release);
                    }
                    NONE
                }
                Err(message) => exc::raise_with_message(RUNTIME_ERROR, &message),
            }
        }
        "is_alive" => {
            if let Some(err) = check_arity("Thread", method, args.len(), 0, 0) {
                return err;
            }
            let alive = thread.started.load(Ordering::Acquire)
                && !thread.finished.load(Ordering::Acquire)
                && !thread.joined.load(Ordering::Acquire);
            value::bool_value(alive)
        }
        _ => attribute_error(obj, method),
    }
}

fn event_method(obj: i64, method: &str, args: &[i64]) -> i64 {
    let Some(event) = value::as_event(obj) else {
        return attribute_error(obj, method);
    };
    // The native Event also backs `threading.Condition`, whose lock protocol
    // is a no-op. Track this thread's entered/acquired event objects so
    // `_is_owned` and balanced `__enter__`/`__exit__` report real state
    // without touching the event flag that `wait`/`set` use.
    match method {
        "acquire" => {
            OWNED_EVENTS.with(|owned| owned.borrow_mut().push(obj));
            value::TRUE
        }
        "release" => {
            OWNED_EVENTS.with(|owned| {
                let mut owned = owned.borrow_mut();
                if let Some(index) = owned.iter().rposition(|id| *id == obj) {
                    owned.remove(index);
                }
            });
            NONE
        }
        "__enter__" => {
            OWNED_EVENTS.with(|owned| owned.borrow_mut().push(obj));
            obj
        }
        "__exit__" => {
            OWNED_EVENTS.with(|owned| {
                let mut owned = owned.borrow_mut();
                if let Some(index) = owned.iter().rposition(|id| *id == obj) {
                    owned.remove(index);
                }
            });
            NONE
        }
        "_is_owned" => {
            if let Some(err) = check_arity("Event", method, args.len(), 0, 0) {
                return err;
            }
            let owned = OWNED_EVENTS.with(|owned| owned.borrow().contains(&obj));
            value::bool_value(owned)
        }
        "notify" | "notify_all" => {
            event.set();
            NONE
        }
        "set" | "clear" | "is_set" => {
            if let Some(err) = check_arity("Event", method, args.len(), 0, 0) {
                return err;
            }
            match method {
                "set" => {
                    event.set();
                    NONE
                }
                "clear" => {
                    event.clear();
                    NONE
                }
                _ => value::bool_value(event.is_set()),
            }
        }
        "wait" => {
            if let Some(err) = check_arity("Event", method, args.len(), 0, 1) {
                return err;
            }
            let timeout = match args.first().copied() {
                Some(arg) => match timeout_argument(method, arg) {
                    Ok(timeout) => timeout,
                    Err(err) => return err,
                },
                None => None,
            };
            value::bool_value(event.wait(timeout))
        }
        _ => attribute_error(obj, method),
    }
}

/// Raises the `queue.Empty` / `queue.Full` class for a failed queue operation.
fn queue_error(error: value::QueueError) -> i64 {
    let name = match error {
        value::QueueError::Full => "Full",
        value::QueueError::Empty => "Empty",
    };
    exc::raise_value(crate::modules::queue::error_class(name))
}

fn queue_method(obj: i64, method: &str, args: &[i64]) -> i64 {
    let Some(queue) = value::as_queue(obj) else {
        return attribute_error(obj, method);
    };
    match method {
        "put" => {
            if let Some(err) = check_arity("Queue", method, args.len(), 1, 3) {
                return err;
            }
            let block = args.get(1).copied().map(value::truthy).unwrap_or(true);
            let timeout = match args.get(2).copied() {
                Some(arg) => match timeout_argument(method, arg) {
                    Ok(timeout) => timeout,
                    Err(err) => return err,
                },
                None => None,
            };
            match queue.put(args[0], block, timeout) {
                Ok(()) => NONE,
                Err(error) => queue_error(error),
            }
        }
        "put_nowait" => {
            if let Some(err) = check_arity("Queue", method, args.len(), 1, 1) {
                return err;
            }
            match queue.put(args[0], false, None) {
                Ok(()) => NONE,
                Err(error) => queue_error(error),
            }
        }
        "get" => {
            if let Some(err) = check_arity("Queue", method, args.len(), 0, 2) {
                return err;
            }
            let block = args.first().copied().map(value::truthy).unwrap_or(true);
            let timeout = match args.get(1).copied() {
                Some(arg) => match timeout_argument(method, arg) {
                    Ok(timeout) => timeout,
                    Err(err) => return err,
                },
                None => None,
            };
            match queue.get(block, timeout) {
                Ok(item) => item,
                Err(error) => queue_error(error),
            }
        }
        "get_nowait" => {
            if let Some(err) = check_arity("Queue", method, args.len(), 0, 0) {
                return err;
            }
            match queue.get(false, None) {
                Ok(item) => item,
                Err(error) => queue_error(error),
            }
        }
        "qsize" => {
            if let Some(err) = check_arity("Queue", method, args.len(), 0, 0) {
                return err;
            }
            ops::int_result(queue.qsize() as i64)
        }
        "empty" => {
            if let Some(err) = check_arity("Queue", method, args.len(), 0, 0) {
                return err;
            }
            value::bool_value(queue.empty())
        }
        "full" => {
            if let Some(err) = check_arity("Queue", method, args.len(), 0, 0) {
                return err;
            }
            value::bool_value(queue.full())
        }
        "task_done" => {
            if let Some(err) = check_arity("Queue", method, args.len(), 0, 0) {
                return err;
            }
            if queue.task_done() {
                NONE
            } else {
                exc::raise_with_message(VALUE_ERROR, "task_done() called too many times")
            }
        }
        "join" => {
            if let Some(err) = check_arity("Queue", method, args.len(), 0, 0) {
                return err;
            }
            queue.join();
            NONE
        }
        _ => attribute_error(obj, method),
    }
}

fn process_method(obj: i64, method: &str, args: &[i64]) -> i64 {
    let Some(process) = value::as_process(obj) else {
        return attribute_error(obj, method);
    };
    match method {
        "start" => {
            if let Some(err) = check_arity("Process", method, args.len(), 0, 0) {
                return err;
            }
            if value::as_function(process.target).is_none() {
                return type_error("process target is not callable".to_string());
            }
            match process::start_process(process) {
                Ok(()) => NONE,
                Err(message) => exc::raise_with_message(RUNTIME_ERROR, &message),
            }
        }
        "join" => {
            if let Some(err) = check_arity("Process", method, args.len(), 0, 0) {
                return err;
            }
            if !process.started.load(Ordering::Acquire) {
                return exc::raise_with_message(
                    RUNTIME_ERROR,
                    "cannot join process before it is started",
                );
            }
            if !process.joined.load(Ordering::Acquire) {
                process::wait_for_process(process);
                if let Some(process) = value::as_process(obj) {
                    process.joined.store(true, Ordering::Release);
                }
            }
            NONE
        }
        "terminate" => {
            if let Some(err) = check_arity("Process", method, args.len(), 0, 0) {
                return err;
            }
            match process::terminate_process(process) {
                Ok(()) => NONE,
                Err(message) => exc::raise_with_message(RUNTIME_ERROR, &message),
            }
        }
        "is_alive" => {
            if let Some(err) = check_arity("Process", method, args.len(), 0, 0) {
                return err;
            }
            value::bool_value(process::process_alive(process))
        }
        "exitcode" => {
            if let Some(err) = check_arity("Process", method, args.len(), 0, 0) {
                return err;
            }
            match process::process_exitcode(process) {
                Some(code) => ops::int_result(code),
                None => NONE,
            }
        }
        _ => attribute_error(obj, method),
    }
}

/// Maps a cross-process queue error to a pending exception.
fn mp_error(putting: bool, error: process::MpError) -> i64 {
    use crate::process::MpError;
    match error {
        MpError::Full => exc::raise_with_message(RUNTIME_ERROR, "queue.Full"),
        MpError::Empty => exc::raise_with_message(RUNTIME_ERROR, "queue.Empty"),
        MpError::Closed => exc::raise_with_message(RUNTIME_ERROR, "queue is closed"),
        MpError::Io(message) => exc::raise_with_message(RUNTIME_ERROR, &message),
        MpError::Pickle(error) => {
            let message = if putting {
                error.dumps_message()
            } else {
                error.loads_message()
            };
            let tag = match error {
                crate::serialize::PickleError::Unsupported(_) => TYPE_ERROR,
                _ => VALUE_ERROR,
            };
            exc::raise_with_message(tag, &message)
        }
    }
}

fn mp_queue_method(obj: i64, method: &str, args: &[i64]) -> i64 {
    let Some(queue) = value::as_mp_queue(obj) else {
        return attribute_error(obj, method);
    };
    match method {
        "put" => {
            if let Some(err) = check_arity("Queue", method, args.len(), 1, 3) {
                return err;
            }
            let block = args.get(1).copied().map(value::truthy).unwrap_or(true);
            let timeout = match args.get(2).copied() {
                Some(arg) => match timeout_argument(method, arg) {
                    Ok(timeout) => timeout,
                    Err(err) => return err,
                },
                None => None,
            };
            match process::queue_put(queue, args[0], block, timeout) {
                Ok(()) => NONE,
                Err(error) => mp_error(true, error),
            }
        }
        "put_nowait" => {
            if let Some(err) = check_arity("Queue", method, args.len(), 1, 1) {
                return err;
            }
            match process::queue_put(queue, args[0], false, None) {
                Ok(()) => NONE,
                Err(error) => mp_error(true, error),
            }
        }
        "get" => {
            if let Some(err) = check_arity("Queue", method, args.len(), 0, 2) {
                return err;
            }
            let block = args.first().copied().map(value::truthy).unwrap_or(true);
            let timeout = match args.get(1).copied() {
                Some(arg) => match timeout_argument(method, arg) {
                    Ok(timeout) => timeout,
                    Err(err) => return err,
                },
                None => None,
            };
            match process::queue_get(queue, block, timeout) {
                Ok(item) => item,
                Err(error) => mp_error(false, error),
            }
        }
        "get_nowait" => {
            if let Some(err) = check_arity("Queue", method, args.len(), 0, 0) {
                return err;
            }
            match process::queue_get(queue, false, None) {
                Ok(item) => item,
                Err(error) => mp_error(false, error),
            }
        }
        // `qsize`/`empty`/`full` need a cross-process item count, which the
        // metadata-only `maxsize` cannot provide: they are not exposed.
        _ => attribute_error(obj, method),
    }
}

fn pool_method(obj: i64, method: &str, args: &[i64]) -> i64 {
    let result = match method {
        "__enter__" => {
            if let Some(err) = check_arity("Pool", method, args.len(), 0, 0) {
                return err;
            }
            return obj;
        }
        "__exit__" => {
            if let Some(err) = check_arity("Pool", method, args.len(), 3, 3) {
                return err;
            }
            // `with Pool(...)` tears the workers down without suppressing the
            // exception (if any).
            return match pool::terminate(obj) {
                Ok(()) => NONE,
                Err(message) => exc::raise_with_message(RUNTIME_ERROR, &message),
            };
        }
        "map" => {
            if let Some(err) = check_arity("Pool", method, args.len(), 2, 2) {
                return err;
            }
            pool::map(obj, args[0], args[1])
        }
        "apply" => {
            if let Some(err) = check_arity("Pool", method, args.len(), 1, 2) {
                return err;
            }
            let argv = args.get(1).copied().unwrap_or(NONE);
            pool::apply(obj, args[0], argv)
        }
        "close" => {
            if let Some(err) = check_arity("Pool", method, args.len(), 0, 0) {
                return err;
            }
            return match pool::close(obj) {
                Ok(()) => NONE,
                Err(message) => exc::raise_with_message(RUNTIME_ERROR, &message),
            };
        }
        "join" => {
            if let Some(err) = check_arity("Pool", method, args.len(), 0, 0) {
                return err;
            }
            return match pool::join(obj) {
                Ok(()) => NONE,
                Err(message) => exc::raise_with_message(RUNTIME_ERROR, &message),
            };
        }
        "terminate" => {
            if let Some(err) = check_arity("Pool", method, args.len(), 0, 0) {
                return err;
            }
            return match pool::terminate(obj) {
                Ok(()) => NONE,
                Err(message) => exc::raise_with_message(RUNTIME_ERROR, &message),
            };
        }
        _ => return attribute_error(obj, method),
    };
    match result {
        Ok(value) => value,
        Err(message) => exc::raise_with_message(RUNTIME_ERROR, &message),
    }
}

/// Methods of the native standard streams.
///
/// `write(text)` appends the string and flushes (so output interleaves with
/// `print`), returning the number of characters; `flush()` flushes; `isatty()`
/// reports whether the descriptor is a terminal; `fileno()` returns the
/// descriptor (0, 1 or 2). `readline()` and `read(n=-1)` read text from
/// `std::io::stdin` and exist only on `sys.stdin`; writing to `sys.stdin` and
/// reading from the output streams report `OSError`, like CPython's
/// `io.UnsupportedOperation`. Standard streams are never closed and expose no
/// other attributes.
fn std_stream_method(obj: i64, method: &str, args: &[i64]) -> i64 {
    let Some(stream) = value::as_std_stream(obj) else {
        return attribute_error(obj, method);
    };
    match method {
        "write" => {
            if let Some(err) = check_arity(stream.name(), method, args.len(), 1, 1) {
                return err;
            }
            let Some(text) = value::as_str(args[0]) else {
                return type_error(format!(
                    "write() argument must be str, not {}",
                    value::type_name(args[0])
                ));
            };
            if stream.fd() == 0 {
                return exc::raise_with_message(OS_ERROR, "write: stream is not writable");
            }
            match write_std_stream(stream.fd(), text) {
                Ok(count) => ops::int_result(count as i64),
                Err(error) => exc::raise_with_message(OS_ERROR, &format!("write: {error}")),
            }
        }
        "flush" => {
            if let Some(err) = check_arity(stream.name(), method, args.len(), 0, 0) {
                return err;
            }
            match flush_std_stream(stream.fd()) {
                Ok(()) => NONE,
                Err(error) => exc::raise_with_message(OS_ERROR, &format!("flush: {error}")),
            }
        }
        "isatty" => {
            if let Some(err) = check_arity(stream.name(), method, args.len(), 0, 0) {
                return err;
            }
            value::bool_value(std_stream_is_tty(stream.fd()))
        }
        "fileno" => {
            if let Some(err) = check_arity(stream.name(), method, args.len(), 0, 0) {
                return err;
            }
            ops::int_result(i64::from(stream.fd()))
        }
        "readline" => {
            if let Some(err) = check_arity(stream.name(), method, args.len(), 0, 0) {
                return err;
            }
            if stream.fd() != 0 {
                return exc::raise_with_message(OS_ERROR, "readline: stream is not readable");
            }
            match read_std_stream_line() {
                Ok(text) => value::str_alloc(text),
                Err(error) => exc::raise_with_message(OS_ERROR, &format!("readline: {error}")),
            }
        }
        "reconfigure" => {
            if let Some(err) = check_arity(stream.name(), method, args.len(), 0, 5) {
                return err;
            }
            // `encoding`: Hydro's standard streams are fixed UTF-8, so a
            // request for another codec is reported instead of silently
            // ignoring it. `None` keeps the current encoding.
            if let Some(&encoding) = args.first().filter(|&&item| item != NONE) {
                let Some(encoding) = value::as_str(encoding) else {
                    return type_error(format!(
                        "reconfigure() argument 'encoding' must be str or None, not {}",
                        value::type_name(encoding)
                    ));
                };
                let normalized = encoding.to_ascii_lowercase().replace('_', "-");
                if normalized != "utf-8" && normalized != "utf8" {
                    return exc::raise_with_message(
                        exc::NOT_IMPLEMENTED_ERROR,
                        "TextIOWrapper.reconfigure: only UTF-8 is supported",
                    );
                }
            }
            // `errors`: recorded and exposed by the `errors` attribute. The
            // UTF-8 encoder is lossless, so any handler name is accepted.
            if let Some(&errors) = args.get(1).filter(|&&item| item != NONE) {
                let Some(errors) = value::as_str(errors) else {
                    return type_error(format!(
                        "reconfigure() argument 'errors' must be str or None, not {}",
                        value::type_name(errors)
                    ));
                };
                stream.set_errors(errors.to_string());
            }
            if let Some(&newline) = args.get(2).filter(|&&item| item != NONE) {
                let Some(newline) = value::as_str(newline) else {
                    return type_error(format!(
                        "reconfigure() argument 'newline' must be str or None, not {}",
                        value::type_name(newline)
                    ));
                };
                if !matches!(newline, "" | "\n" | "\r" | "\r\n") {
                    return exc::raise_with_message(
                        exc::VALUE_ERROR,
                        &format!("illegal newline value: {newline}"),
                    );
                }
            }
            // `line_buffering`/`write_through` are accepted for signature
            // compatibility; the native stream writes through immediately.
            NONE
        }
        "read" => {
            if let Some(err) = check_arity(stream.name(), method, args.len(), 0, 1) {
                return err;
            }
            let size = match args.first() {
                None => -1,
                Some(arg) => match value::as_integer(*arg) {
                    Some(size) => size,
                    None => {
                        return type_error(format!(
                            "read() argument must be an integer, not {}",
                            value::type_name(*arg)
                        ))
                    }
                },
            };
            if stream.fd() != 0 {
                return exc::raise_with_message(OS_ERROR, "read: stream is not readable");
            }
            match read_std_stream(size) {
                Ok(text) => value::str_alloc(text),
                Err(error) => exc::raise_with_message(OS_ERROR, &format!("read: {error}")),
            }
        }
        _ => attribute_error(obj, method),
    }
}

/// Reads one line (including its newline, if any) from `std::io::stdin`.
fn read_std_stream_line() -> std::io::Result<String> {
    let stdin = std::io::stdin();
    let mut input = stdin.lock();
    let mut bytes = Vec::new();
    input.read_until(b'\n', &mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Reads text from `std::io::stdin`.
///
/// A negative `size` reads everything up to EOF (Python's `read()` default);
/// a non-negative `size` bounds the number of bytes consumed. Invalid UTF-8 is
/// replaced rather than reported, so a size that splits a character cannot
/// fail.
fn read_std_stream(size: i64) -> std::io::Result<String> {
    let stdin = std::io::stdin();
    let mut input = stdin.lock();
    let mut bytes = Vec::new();
    if size < 0 {
        input.read_to_end(&mut bytes)?;
    } else {
        input.take(size as u64).read_to_end(&mut bytes)?;
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Writes `text` to fd 1/2 and flushes it; returns the character count.
fn write_std_stream(fd: i32, text: &str) -> std::io::Result<usize> {
    if fd == 2 {
        let stderr = std::io::stderr();
        let mut out = stderr.lock();
        out.write_all(text.as_bytes())?;
        out.flush()?;
    } else {
        let stdout = std::io::stdout();
        let mut out = stdout.lock();
        out.write_all(text.as_bytes())?;
        out.flush()?;
    }
    Ok(text.chars().count())
}

fn flush_std_stream(fd: i32) -> std::io::Result<()> {
    match fd {
        0 => Ok(()),
        2 => std::io::stderr().flush(),
        _ => std::io::stdout().flush(),
    }
}

fn std_stream_is_tty(fd: i32) -> bool {
    match fd {
        0 => std::io::stdin().is_terminal(),
        2 => std::io::stderr().is_terminal(),
        _ => std::io::stdout().is_terminal(),
    }
}

fn file_method(obj: i64, method: &str, args: &[i64]) -> i64 {
    let Some(file) = value::as_file(obj) else {
        return attribute_error(obj, method);
    };
    match method {
        "__enter__" => {
            if let Some(err) = check_arity("file", method, args.len(), 0, 0) {
                return err;
            }
            obj
        }
        "__exit__" => {
            if let Some(err) = check_arity("file", method, args.len(), 3, 3) {
                return err;
            }
            // The context-manager protocol never suppresses exceptions, so
            // the three exception arguments are ignored.
            file.close();
            NONE
        }
        "close" => {
            if let Some(err) = check_arity("file", method, args.len(), 0, 0) {
                return err;
            }
            // Idempotent: closing a closed file is a no-op.
            file.close();
            NONE
        }
        "closed" => {
            if let Some(err) = check_arity("file", method, args.len(), 0, 0) {
                return err;
            }
            value::bool_value(file.closed())
        }
        "read" => {
            if let Some(err) = check_arity("file", method, args.len(), 0, 1) {
                return err;
            }
            let limit = match file_count(method, args.first().copied()) {
                Ok(limit) => limit,
                Err(err) => return err,
            };
            if file.binary() {
                match file.read_bytes(limit) {
                    Ok(data) => value::bytes_new(data),
                    Err(error) => value::raise_file_error(error),
                }
            } else {
                match file.read(limit) {
                    Ok(text) => value::str_alloc(text),
                    Err(error) => value::raise_file_error(error),
                }
            }
        }
        "readall" => {
            if let Some(err) = check_arity("file", method, args.len(), 0, 0) {
                return err;
            }
            if file.binary() {
                match file.read_bytes(None) {
                    Ok(data) => value::bytes_new(data),
                    Err(error) => value::raise_file_error(error),
                }
            } else {
                match file.read(None) {
                    Ok(text) => value::str_alloc(text),
                    Err(error) => value::raise_file_error(error),
                }
            }
        }
        "readline" => {
            if let Some(err) = check_arity("file", method, args.len(), 0, 1) {
                return err;
            }
            let limit = match file_count(method, args.first().copied()) {
                Ok(limit) => limit,
                Err(err) => return err,
            };
            if file.binary() {
                match file.readline_bytes(limit) {
                    // `readline` returns b"" at end of file, unlike iteration.
                    Ok(line) => value::bytes_new(line.unwrap_or_default()),
                    Err(error) => value::raise_file_error(error),
                }
            } else {
                match file.readline(limit) {
                    // `readline` returns "" at end of file, unlike iteration.
                    Ok(line) => value::str_alloc(line.unwrap_or_default()),
                    Err(error) => value::raise_file_error(error),
                }
            }
        }
        "readlines" => {
            if let Some(err) = check_arity("file", method, args.len(), 0, 0) {
                return err;
            }
            // Build the result incrementally: the list must be reachable
            // before the per-line values are allocated.
            if file.binary() {
                let lines = match file.readlines_bytes() {
                    Ok(lines) => lines,
                    Err(error) => return value::raise_file_error(error),
                };
                let result = value::list_new(Vec::new());
                for line in lines {
                    let item = value::bytes_new(line);
                    container::list_append(result, item);
                    if exc::pending() {
                        return NONE;
                    }
                }
                result
            } else {
                let lines = match file.readlines() {
                    Ok(lines) => lines,
                    Err(error) => return value::raise_file_error(error),
                };
                let result = value::list_new(Vec::new());
                for line in lines {
                    let item = value::str_alloc(line);
                    container::list_append(result, item);
                    if exc::pending() {
                        return NONE;
                    }
                }
                result
            }
        }
        "write" => {
            if let Some(err) = check_arity("file", method, args.len(), 1, 1) {
                return err;
            }
            if file.binary() {
                // The binary write accepts every bytes-like exporter the
                // runtime models; a memoryview is materialised in view order.
                let data = match value::as_bytes(args[0]) {
                    Some(data) => std::borrow::Cow::Borrowed(data),
                    None => match value::as_memoryview(args[0]) {
                        Some(view) => match value::memoryview_bytes(view) {
                            Ok(data) => std::borrow::Cow::Owned(data),
                            Err(message) => {
                                return exc::raise_with_message(VALUE_ERROR, message);
                            }
                        },
                        None => {
                            return type_error(format!(
                                "a bytes-like object is required, not '{}'",
                                value::type_name(args[0])
                            ));
                        }
                    },
                };
                match file.write_bytes(&data) {
                    Ok(count) => ops::int_result(i64::try_from(count).unwrap_or(value::MAX_INT)),
                    Err(error) => value::raise_file_error(error),
                }
            } else {
                let text = match str_arg(method, 1, args[0]) {
                    Ok(text) => text,
                    Err(err) => return err,
                };
                match file.write(&text) {
                    Ok(count) => ops::int_result(i64::try_from(count).unwrap_or(value::MAX_INT)),
                    Err(error) => value::raise_file_error(error),
                }
            }
        }
        "writelines" => {
            if let Some(err) = check_arity("file", method, args.len(), 1, 1) {
                return err;
            }
            if file.binary() {
                let lines = match file_byte_lines(args[0]) {
                    Ok(lines) => lines,
                    Err(err) => return err,
                };
                for line in lines {
                    if let Err(error) = file.write_bytes(&line) {
                        return value::raise_file_error(error);
                    }
                }
            } else {
                let lines = match file_lines(args[0]) {
                    Ok(lines) => lines,
                    Err(err) => return err,
                };
                for line in lines {
                    if let Err(error) = file.write(&line) {
                        return value::raise_file_error(error);
                    }
                }
            }
            NONE
        }
        "flush" => {
            if let Some(err) = check_arity("file", method, args.len(), 0, 0) {
                return err;
            }
            match file.flush() {
                Ok(()) => NONE,
                Err(error) => value::raise_file_error(error),
            }
        }
        "tell" => {
            if let Some(err) = check_arity("file", method, args.len(), 0, 0) {
                return err;
            }
            match file.tell() {
                Ok(position) => ops::int_result(i64::try_from(position).unwrap_or(value::MAX_INT)),
                Err(error) => value::raise_file_error(error),
            }
        }
        "fileno" => {
            if let Some(err) = check_arity("file", method, args.len(), 0, 0) {
                return err;
            }
            match file.fileno() {
                Ok(fd) => value::encode_int(i64::from(fd)).unwrap_or(NONE),
                Err(error) => value::raise_file_error(error),
            }
        }
        "isatty" => {
            if let Some(err) = check_arity("file", method, args.len(), 0, 0) {
                return err;
            }
            match file.isatty() {
                Ok(tty) => value::bool_value(tty),
                Err(error) => value::raise_file_error(error),
            }
        }
        "seek" => {
            if let Some(err) = check_arity("file", method, args.len(), 1, 2) {
                return err;
            }
            let offset = match seek_int_arg(args[0]) {
                Ok(offset) => offset,
                Err(err) => return err,
            };
            let whence = match args.get(1).copied() {
                None | Some(NONE) => 0,
                Some(arg) => match seek_int_arg(arg) {
                    Ok(whence) => whence,
                    Err(err) => return err,
                },
            };
            match file.seek(offset, whence) {
                Ok(()) => NONE,
                Err(error) => value::raise_file_error(error),
            }
        }
        _ => attribute_error(obj, method),
    }
}

/// Reads the optional count argument of `read`/`readline`: characters in text
/// mode, bytes in binary mode. `None` (or a negative integer) means "read all
/// / no limit".
fn file_count(method: &str, arg: Option<i64>) -> Result<Option<i64>, i64> {
    match arg {
        None | Some(NONE) => Ok(None),
        Some(v) => match value::as_integer(v) {
            Some(n) => Ok(Some(n)),
            None => Err(type_error(format!(
                "{method}() argument must be an integer, not {}",
                value::type_name(v)
            ))),
        },
    }
}

/// Materialises the argument of `writelines` as owned strings. Every iterable
/// is consumed through the generic iterator protocol (a `dict` yields its
/// keys, a user class through `__iter__`); a `str` yields its characters,
/// each a one-character string, like CPython.
fn file_lines(v: i64) -> Result<Vec<String>, i64> {
    if let Some(text) = value::as_str(v) {
        return Ok(text.chars().map(|ch| ch.to_string()).collect());
    }
    let iterator = crate::iter::iter_of(v);
    if exc::pending() {
        return Err(value::NONE);
    }
    let roots = crate::heap::root_values(&[iterator]);
    let mut lines = Vec::new();
    loop {
        let mut item = value::NONE;
        let status = crate::iter::iter_next(iterator, &mut item);
        if exc::pending() {
            crate::heap::release_roots(roots);
            return Err(value::NONE);
        }
        if status == 0 {
            break;
        }
        let Some(text) = value::as_str(item) else {
            crate::heap::release_roots(roots);
            return Err(type_error(format!(
                "write() argument must be str, not {}",
                value::type_name(item)
            )));
        };
        lines.push(text.to_string());
    }
    crate::heap::release_roots(roots);
    Ok(lines)
}

/// Materialises the argument of `writelines` for a binary file. Every
/// iterable is consumed through the generic iterator protocol, and each item
/// must be `bytes` (or a `bytearray`, which shares the byte accessor),
/// exactly like `BinaryIO.writelines`.
fn file_byte_lines(v: i64) -> Result<Vec<Vec<u8>>, i64> {
    let iterator = crate::iter::iter_of(v);
    if exc::pending() {
        return Err(value::NONE);
    }
    let roots = crate::heap::root_values(&[iterator]);
    let mut lines = Vec::new();
    loop {
        let mut item = value::NONE;
        let status = crate::iter::iter_next(iterator, &mut item);
        if exc::pending() {
            crate::heap::release_roots(roots);
            return Err(value::NONE);
        }
        if status == 0 {
            break;
        }
        if let Some(data) = value::as_bytes(item) {
            lines.push(data.to_vec());
            continue;
        }
        if let Some(view) = value::as_memoryview(item) {
            match value::memoryview_bytes(view) {
                Ok(data) => {
                    lines.push(data);
                    continue;
                }
                Err(message) => {
                    crate::heap::release_roots(roots);
                    return Err(exc::raise_with_message(VALUE_ERROR, message));
                }
            }
        }
        crate::heap::release_roots(roots);
        return Err(type_error(format!(
            "a bytes-like object is required, not '{}'",
            value::type_name(item)
        )));
    }
    crate::heap::release_roots(roots);
    Ok(lines)
}

// pathlib.Path

/// Dynamic `pathlib.Path` method dispatch.
///
/// The attribute-like accessors (`name`, `stem`, `suffix`, `parent`, `path`)
/// are also exposed as data attributes through [`getattr`]; the zero-argument
/// methods stay available for backwards compatibility.
fn collect_glob(
    root: &std::path::Path,
    pattern: &str,
    recursive: bool,
    out: &mut Vec<std::path::PathBuf>,
) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if pattern == "*" || glob_match(pattern, &name) {
            out.push(path.clone());
        }
        if recursive && path.is_dir() {
            collect_glob(&path, pattern, recursive, out);
        }
    }
}

fn path_method(obj: i64, method: &str, args: &[i64]) -> i64 {
    let Some(state) = value::as_path(obj) else {
        return attribute_error(obj, method);
    };
    // Copy the receiver's path before any allocation: a reference into a heap
    // object must not be read after an allocation that may collect.
    let path = state.path().to_string();
    match method {
        "exists" | "is_file" | "is_dir" => {
            if let Some(err) = check_arity("Path", method, args.len(), 0, 0) {
                return err;
            }
            let target = fs_path(&path);
            let result = match method {
                "exists" => target.exists(),
                "is_file" => target.is_file(),
                _ => target.is_dir(),
            };
            value::bool_value(result)
        }
        "name" | "stem" | "suffix" => {
            if let Some(err) = check_arity("Path", method, args.len(), 0, 0) {
                return err;
            }
            let name = path_name(&path);
            let text = match method {
                "name" => name,
                "stem" => path_stem(&name),
                _ => path_suffix(&name),
            };
            value::str_alloc(text)
        }
        "suffixes" => {
            if let Some(err) = check_arity("Path", method, args.len(), 0, 0) {
                return err;
            }
            let names = path_suffixes(&path_name(&path));
            let list = value::list_new(Vec::new());
            let roots = crate::heap::root_values(std::slice::from_ref(&list));
            for name in names {
                let item = value::str_alloc(name);
                container::list_append(list, item);
            }
            crate::heap::release_roots(roots);
            list
        }
        "parent" => {
            if let Some(err) = check_arity("Path", method, args.len(), 0, 0) {
                return err;
            }
            value::path_new(path_parent(&path))
        }
        "joinpath" => {
            let mut joined = path;
            for &arg in args {
                let Some(part) = value::as_path_like(arg) else {
                    return type_error(format!(
                        "joinpath() argument must be str or Path, not {}",
                        value::type_name(arg)
                    ));
                };
                // Copy before the next iteration can allocate.
                let part = part.to_string();
                joined = value::join_paths(&joined, &part);
            }
            value::path_new(joined)
        }
        "as_posix" => {
            if let Some(err) = check_arity("Path", method, args.len(), 0, 0) {
                return err;
            }
            let text = if cfg!(windows) {
                path.replace('\\', "/")
            } else {
                path
            };
            value::str_alloc(text)
        }
        "as_uri" => {
            if let Some(err) = check_arity("Path", method, args.len(), 0, 0) {
                return err;
            }
            if !std::path::Path::new(&path).is_absolute() {
                return exc::raise_with_message(
                    VALUE_ERROR,
                    "relative path can't be expressed as a file URI",
                );
            }
            // `Path.as_uri()` builds `file://` plus the path percent-encoded
            // with `/` kept literal, like `urllib.parse.quote(..., safe='/')`.
            let mut uri = String::with_capacity(path.len() + 7);
            uri.push_str("file://");
            if cfg!(windows) {
                uri.push('/');
            }
            for byte in path.bytes() {
                if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'/')
                {
                    uri.push(byte as char);
                } else if cfg!(windows) && byte == b'\\' {
                    uri.push('/');
                } else {
                    uri.push_str(&format!("%{byte:02X}"));
                }
            }
            value::str_alloc(uri)
        }
        // `os.PathLike` protocol: a path exposes its text through
        // `__fspath__` (the native payload also satisfies `os.fspath`
        // directly).
        "__fspath__" => {
            if let Some(err) = check_arity("Path", method, args.len(), 0, 0) {
                return err;
            }
            value::str_alloc(path)
        }
        "absolute" => {
            if let Some(err) = check_arity("Path", method, args.len(), 0, 0) {
                return err;
            }
            value::path_new(path_absolute(&path))
        }
        "resolve" => {
            if let Some(err) = check_arity("Path", method, args.len(), 0, 1) {
                return err;
            }
            // `resolve(strict=False)`: a missing target keeps its absolute
            // form, while `strict=True` reports the failed lookup.
            let strict = match args.first().copied() {
                None | Some(NONE) => false,
                Some(arg) => match path_bool_arg(method, "strict", arg) {
                    Ok(strict) => strict,
                    Err(err) => return err,
                },
            };
            // The file need not exist: fall back to the absolute form.
            match std::fs::canonicalize(fs_path(&path)) {
                Ok(resolved) => value::path_new(resolved.to_string_lossy().into_owned()),
                Err(error) if strict => {
                    let tag = if error.kind() == std::io::ErrorKind::NotFound {
                        crate::exc::FILE_NOT_FOUND_ERROR
                    } else {
                        crate::exc::OS_ERROR
                    };
                    exc::raise_with_message(tag, &format!("{error}: '{path}'"))
                }
                Err(_) => value::path_new(path_absolute(&path)),
            }
        }
        "stat" => {
            if let Some(err) = check_arity("Path", method, args.len(), 0, 0) {
                return err;
            }
            let path_value = value::str_alloc(path);
            let roots = crate::heap::root_values(std::slice::from_ref(&path_value));
            let result = crate::modules::call_native("os", "stat", 1, &path_value as *const i64);
            crate::heap::release_roots(roots);
            result
        }
        "relative_to" => {
            if let Some(err) = check_arity("Path", method, args.len(), 1, 1) {
                return err;
            }
            let Some(other) = value::as_path_like(args[0]) else {
                return type_error(format!(
                    "relative_to() argument must be str or Path, not {}",
                    value::type_name(args[0])
                ));
            };
            match std::path::Path::new(&path).strip_prefix(other) {
                Ok(relative) => value::path_new(relative.to_string_lossy().into_owned()),
                Err(_) => exc::raise_with_message(
                    crate::exc::VALUE_ERROR,
                    &format!("'{path}' is not in the subpath of '{other}'"),
                ),
            }
        }
        "rglob" => {
            if let Some(err) = check_arity("Path", method, args.len(), 1, 1) {
                return err;
            }
            let Some(pattern) = value::as_str(args[0]) else {
                return type_error("glob() pattern must be str".to_string());
            };
            let recursive = method == "rglob" || pattern.contains("**");
            let pattern = pattern.trim_start_matches("**/").to_string();
            let mut entries = Vec::new();
            collect_glob(fs_path(&path), &pattern, recursive, &mut entries);
            entries.sort();
            let paths: Vec<i64> = entries
                .into_iter()
                .map(|entry| value::path_new(entry.to_string_lossy().into_owned()))
                .collect();
            crate::core::iter::iter_new(value::list_new(paths))
        }
        "touch" => {
            if let Some(err) = check_arity("Path", method, args.len(), 0, 2) {
                return err;
            }
            // `Path.touch(mode=0o666, exist_ok=True)`: creating/opening the
            // file is enough to refresh metadata for the supported surface;
            // an explicit `exist_ok=False` rejects an existing file.
            let exist_ok = args.get(1).copied().map(value::truthy).unwrap_or(true);
            if !exist_ok && std::path::Path::new(&path).exists() {
                return exc::raise_with_message(
                    crate::exc::FILE_EXISTS_ERROR,
                    &format!("[Errno 17] File exists: '{path}'"),
                );
            }
            match std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .open(fs_path(&path))
            {
                Ok(_) => NONE,
                Err(error) => path_os_error(&path, &error),
            }
        }
        "read_text" => {
            if let Some(err) = check_arity("Path", method, args.len(), 0, 1) {
                return err;
            }
            if let Err(err) = path_encoding(method, args.first().copied()) {
                return err;
            }
            match std::fs::read_to_string(fs_path(&path)) {
                Ok(text) => value::str_alloc(text),
                Err(error) => path_os_error(&path, &error),
            }
        }
        "write_text" => {
            if let Some(err) = check_arity("Path", method, args.len(), 1, 2) {
                return err;
            }
            let text = match str_arg("write_text", 1, args[0]) {
                Ok(text) => text,
                Err(err) => return err,
            };
            if let Err(err) = path_encoding(method, args.get(1).copied()) {
                return err;
            }
            match std::fs::write(fs_path(&path), text.as_bytes()) {
                // `write_text` reports the number of characters written.
                Ok(()) => path_count(text.chars().count()),
                Err(error) => path_os_error(&path, &error),
            }
        }
        "read_bytes" => {
            if let Some(err) = check_arity("Path", method, args.len(), 0, 0) {
                return err;
            }
            match std::fs::read(fs_path(&path)) {
                Ok(data) => value::bytes_new(data),
                Err(error) => path_os_error(&path, &error),
            }
        }
        "write_bytes" => {
            if let Some(err) = check_arity("Path", method, args.len(), 1, 1) {
                return err;
            }
            let data = match bytes_arg("write_bytes", 1, args[0]) {
                Ok(data) => data,
                Err(err) => return err,
            };
            match std::fs::write(fs_path(&path), &data) {
                Ok(()) => path_count(data.len()),
                Err(error) => path_os_error(&path, &error),
            }
        }
        "open" => {
            if let Some(err) = check_arity("Path", method, args.len(), 0, 5) {
                return err;
            }
            // `Path.open` forwards its positional slots to `io.open`, whose
            // parameters are file, mode, buffering, encoding, errors and
            // newline. Omitted trailing slots keep their io defaults.
            let mut io_args = Vec::with_capacity(args.len() + 1);
            io_args.push(value::str_alloc(path));
            io_args.extend_from_slice(args);
            modules::io_open(&io_args)
        }
        "mkdir" => {
            if let Some(err) = check_arity("Path", method, args.len(), 0, 2) {
                return err;
            }
            let parents = match args.first().copied() {
                None | Some(NONE) => false,
                Some(arg) => match path_bool_arg(method, "parents", arg) {
                    Ok(value) => value,
                    Err(err) => return err,
                },
            };
            let exist_ok = match args.get(1).copied() {
                None | Some(NONE) => false,
                Some(arg) => match path_bool_arg(method, "exist_ok", arg) {
                    Ok(value) => value,
                    Err(err) => return err,
                },
            };
            let target = fs_path(&path);
            // `create_dir_all` never fails for an existing directory, so an
            // explicit `exist_ok=False` has to check first.
            if parents && !exist_ok && target.exists() {
                return exc::raise_with_message(
                    crate::exc::FILE_EXISTS_ERROR,
                    &format!("[Errno 17] File exists: '{path}'"),
                );
            }
            let result = if parents {
                std::fs::create_dir_all(target)
            } else {
                std::fs::create_dir(target)
            };
            match result {
                Ok(()) => NONE,
                Err(error) if exist_ok && error.kind() == std::io::ErrorKind::AlreadyExists => NONE,
                Err(error) => path_os_error(&path, &error),
            }
        }
        "iterdir" => {
            if let Some(err) = check_arity("Path", method, args.len(), 0, 0) {
                return err;
            }
            let entries = match std::fs::read_dir(fs_path(&path)) {
                Ok(entries) => entries,
                Err(error) => return path_os_error(&path, &error),
            };
            let mut names = Vec::new();
            for entry in entries {
                match entry {
                    Ok(entry) => match entry.file_name().to_str() {
                        Some(name) => names.push(name.to_string()),
                        None => continue,
                    },
                    Err(error) => return path_os_error(&path, &error),
                }
            }
            names.sort();
            let paths = names
                .iter()
                .map(|name| value::join_paths(&path, name))
                .collect();
            path_list(paths)
        }
        "glob" => {
            if let Some(err) = check_arity("Path", method, args.len(), 1, 1) {
                return err;
            }
            let pattern = match str_arg("glob", 1, args[0]) {
                Ok(pattern) => pattern,
                Err(err) => return err,
            };
            if pattern.is_empty() {
                return path_list(Vec::new());
            }
            // `"."` is transparent so results match CPython's relative form.
            let base = if path.is_empty() || path.as_str() == "." {
                std::path::PathBuf::new()
            } else {
                std::path::PathBuf::from(&path)
            };
            let mut found = Vec::new();
            glob_walk(&base, &pattern, &mut found);
            found.sort();
            found.dedup();
            path_list(found)
        }
        _ => attribute_error(obj, method),
    }
}

/// Filesystem view of a path string; an empty path means the current
/// directory.
fn fs_path(path: &str) -> &std::path::Path {
    if path.is_empty() {
        std::path::Path::new(".")
    } else {
        std::path::Path::new(path)
    }
}

/// Encodes a write count as a Python integer.
fn path_count(count: usize) -> i64 {
    ops::int_result(i64::try_from(count).unwrap_or(value::MAX_INT))
}

/// Raises `OSError` naming the failing path.
fn path_os_error(path: &str, error: &std::io::Error) -> i64 {
    exc::raise_with_message(crate::exc::OS_ERROR, &format!("{error}: '{path}'"))
}

/// Validates the optional `encoding` argument of the text helpers. Only UTF-8
/// is implemented; `None` selects it.
fn path_encoding(method: &str, arg: Option<i64>) -> Result<(), i64> {
    let Some(argument) = arg else {
        return Ok(());
    };
    if argument == NONE {
        return Ok(());
    }
    let Some(text) = value::as_str(argument) else {
        return Err(type_error(format!(
            "{method}() argument 'encoding' must be str or None, not {}",
            value::type_name(argument)
        )));
    };
    let normalized = text.to_ascii_lowercase();
    if normalized != "utf-8" && normalized != "utf8" {
        return Err(exc::raise_with_message(
            VALUE_ERROR,
            &format!("unsupported encoding: '{text}'"),
        ));
    }
    Ok(())
}

/// Decodes an optional boolean argument (`mkdir`'s `parents`/`exist_ok`).
fn path_bool_arg(method: &str, name: &str, arg: i64) -> Result<bool, i64> {
    if arg == value::TRUE {
        return Ok(true);
    }
    if arg == value::FALSE {
        return Ok(false);
    }
    Err(type_error(format!(
        "{method}() argument '{name}' must be bool, not {}",
        value::type_name(arg)
    )))
}

/// Last component of `path` after pathlib's normalisation (empty separators
/// and `"."` components dropped), like `PurePath.name`.
fn path_name(path: &str) -> String {
    path.split('/')
        .rfind(|part| !part.is_empty() && *part != ".")
        .unwrap_or_default()
        .to_string()
}

/// `PurePath.suffix`: the extension including its dot, empty when the name has
/// no dot or only a leading/trailing one.
fn path_suffix(name: &str) -> String {
    match name.rfind('.') {
        Some(index) if index > 0 && index < name.len() - 1 => name[index..].to_string(),
        _ => String::new(),
    }
}

/// `PurePath.suffixes`: every extension of the final component, including
/// interior empty suffixes (`"a..b"` -> `[".", ".b"]`), while leading dots are
/// ignored (`".hidden"` has no suffix).
fn path_suffixes(name: &str) -> Vec<String> {
    if name.is_empty() {
        return Vec::new();
    }
    let trimmed = name.trim_start_matches('.');
    trimmed
        .split('.')
        .skip(1)
        .map(|suffix| format!(".{suffix}"))
        .collect()
}

/// `PurePath.stem`: the name without its suffix.
fn path_stem(name: &str) -> String {
    match name.rfind('.') {
        Some(index) if index > 0 && index < name.len() - 1 => name[..index].to_string(),
        _ => name.to_string(),
    }
}

/// `PurePath.parent`: the path without its last component. The current
/// directory is its own parent and a root keeps its root.
fn path_parent(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut parts: Vec<&str> = path
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    parts.pop();
    let joined = parts.join("/");
    if joined.is_empty() {
        if absolute {
            "/".to_string()
        } else {
            ".".to_string()
        }
    } else if absolute {
        format!("/{joined}")
    } else {
        joined
    }
}

/// Absolute form of `path`, joining the current directory for relative paths.
fn path_absolute(path: &str) -> String {
    let candidate = std::path::Path::new(path);
    if candidate.is_absolute() {
        return path.to_string();
    }
    match std::env::current_dir() {
        Ok(cwd) => cwd.join(candidate).to_string_lossy().into_owned(),
        Err(_) => path.to_string(),
    }
}

/// Builds a list of freshly allocated `Path` objects incrementally so the
/// conservative collector traces every element already appended.
fn path_list(paths: Vec<String>) -> i64 {
    let result = value::list_new(Vec::new());
    for path in paths {
        let item = value::path_new(path);
        if let Some(mut items) = value::list_items_mut(result) {
            items.push(item);
            crate::heap::write_barrier_edge(result, item);
        }
    }
    result
}

/// Walks one `glob` pattern segment at a time. `*` matches any run within a
/// file name and `?` exactly one character; `**` is not special (it behaves
/// like `*`). Missing directories yield no matches.
fn glob_walk(current: &std::path::Path, pattern: &str, out: &mut Vec<String>) {
    if pattern.is_empty() {
        let text = current.to_string_lossy().into_owned();
        if !text.is_empty() && std::path::Path::new(&text).exists() {
            out.push(text);
        }
        return;
    }
    let (segment, rest) = match pattern.split_once('/') {
        Some((segment, rest)) => (segment, rest),
        None => (pattern, ""),
    };
    // Repeated separators and `"."` segments are transparent.
    if segment.is_empty() || segment == "." {
        glob_walk(current, rest, out);
        return;
    }
    if !segment.contains('*') && !segment.contains('?') {
        glob_walk(&current.join(segment), rest, out);
        return;
    }
    let dir = if current.as_os_str().is_empty() {
        std::path::Path::new(".")
    } else {
        current
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut names = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if glob_match(segment, name) {
            names.push(name.to_string());
        }
    }
    names.sort();
    for name in names {
        glob_walk(&current.join(&name), rest, out);
    }
}

/// Shell-style wildcard match used by `glob` (per file-name segment).
fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    glob_match_chars(&pattern, &text)
}

fn glob_match_chars(pattern: &[char], text: &[char]) -> bool {
    match pattern.split_first() {
        None => text.is_empty(),
        Some((&'*', rest)) => (0..=text.len()).any(|end| glob_match_chars(rest, &text[end..])),
        Some((&'?', rest)) => match text.split_first() {
            Some((_, tail)) => glob_match_chars(rest, tail),
            None => false,
        },
        Some((&expected, rest)) => match text.split_first() {
            Some((&ch, tail)) => ch == expected && glob_match_chars(rest, tail),
            None => false,
        },
    }
}

/// Methods of a generator object (`generator.send/throw/close`).
///
/// Only positional arguments are supported. `throw` accepts the legacy
/// `(type[, value[, traceback]])` forms too: like CPython they emit a
/// `DeprecationWarning`, and an instance may not carry a separate value.
fn generator_method(obj: i64, method: &str, args: &[i64]) -> i64 {
    match method {
        // Generators are their own iterators.
        "__iter__" => {
            if let Some(err) = check_arity("generator", method, args.len(), 0, 0) {
                return err;
            }
            obj
        }
        "__next__" => {
            if let Some(err) = check_arity("generator", method, args.len(), 0, 0) {
                return err;
            }
            crate::core::iter::next_value(obj, NONE, false)
        }
        "send" => {
            if let Some(err) = check_arity("generator", method, args.len(), 1, 1) {
                return err;
            }
            crate::fiber::send_value(obj, args[0])
        }
        "throw" => {
            if let Some(err) = check_arity("generator", method, args.len(), 1, 3) {
                return err;
            }
            if args.len() > 1 {
                warn_throw_signature("throw");
            }
            let val = args.get(1).copied().unwrap_or(NONE);
            let tb = args.get(2).copied().unwrap_or(NONE);
            let exception = exception_from_throw(args[0], val, tb);
            if exc::pending() {
                return NONE;
            }
            crate::fiber::throw_value(obj, exception)
        }
        "close" => {
            if let Some(err) = check_arity("generator", method, args.len(), 0, 0) {
                return err;
            }
            crate::fiber::close_value(obj)
        }
        _ => attribute_error(obj, method),
    }
}

/// Methods of an async generator object.
fn async_generator_method(obj: i64, method: &str, args: &[i64]) -> i64 {
    match method {
        "__aiter__" => {
            if let Some(err) = check_arity("async_generator", method, args.len(), 0, 0) {
                return err;
            }
            crate::fiber::async_generator_aiter(obj)
        }
        "__anext__" => {
            if let Some(err) = check_arity("async_generator", method, args.len(), 0, 0) {
                return err;
            }
            crate::fiber::async_generator_anext_awaitable(obj)
        }
        "asend" => {
            if let Some(err) = check_arity("async_generator", method, args.len(), 1, 1) {
                return err;
            }
            crate::fiber::asend_value(obj, args[0])
        }
        "athrow" => {
            if let Some(err) = check_arity("async_generator", method, args.len(), 1, 3) {
                return err;
            }
            athrow_method(obj, args)
        }
        "aclose" => {
            if let Some(err) = check_arity("async_generator", method, args.len(), 0, 0) {
                return err;
            }
            // Always a real awaitable, like CPython's `async_generator_athrow`
            // in `aclose()` mode: it runs the close (and its `finally` awaits)
            // when awaited or sent into, and warns when collected unawaited.
            crate::fiber::aclose_value(obj)
        }
        "__name__" | "__qualname__" => {
            if let Some(err) = check_arity("async_generator", method, args.len(), 0, 0) {
                return err;
            }
            let name = value::fiber_state_mut(obj)
                .map(|state| state.name.clone())
                .unwrap_or_default();
            value::str_alloc(name)
        }
        _ => attribute_error(obj, method),
    }
}

// -------------------------------------------------------------------------
// Async-generator method awaitables (`agen.__anext__()`/`asend()`/...)
// -------------------------------------------------------------------------

/// Class-namespace marker identifying an async-generator method awaitable.
const AGEN_METHOD_MARKER: &str = "__asyncgen_method__";
/// `0` while the awaitable has not run, `1` while driving, `2` once closed.
const AGEN_METHOD_STATE: &str = "_state";
/// The async generator the awaitable drives.
const AGEN_METHOD_GENERATOR: &str = "_generator";
/// Awaitable kind: `anext`, `asend`, `athrow` or `aclose`.
const AGEN_METHOD_NAME: &str = "_method";
/// Initial send value (`asend(value)`), or `None`.
const AGEN_METHOD_SENDVAL: &str = "_sendval";
/// Exception raised at the first resume (`athrow(exception)`), or `None`.
const AGEN_METHOD_INJECT: &str = "_inject";
/// Whether this is an `aclose()` awaitable (CPython's aclose mode).
const AGEN_METHOD_CLOSING: &str = "_closing";

const AGEN_METHOD_INIT: i64 = 0;
const AGEN_METHOD_ITER: i64 = 1;
const AGEN_METHOD_CLOSED: i64 = 2;

fn agen_int(value: i64) -> i64 {
    ops::int_result(value)
}

fn agen_self_parameter() -> value::ParamMeta {
    value::ParamMeta {
        name: "self".to_string(),
        kind: ParamKind::Positional,
        default: None,
    }
}

fn agen_parameter(name: &str) -> value::ParamMeta {
    value::ParamMeta {
        name: name.to_string(),
        kind: ParamKind::Positional,
        default: None,
    }
}

fn agen_default_parameter(name: &str) -> value::ParamMeta {
    value::ParamMeta {
        name: name.to_string(),
        kind: ParamKind::Positional,
        default: Some(NONE),
    }
}

fn agen_native_method(
    name: &str,
    function: &'static str,
    entry: extern "C" fn(*const i64) -> i64,
    signature: Vec<value::ParamMeta>,
) -> (String, i64, MethodKind) {
    let function_value = value::native_function_new("builtins", function, usize::MAX);
    value::function_set_signature(function_value, signature);
    value::function_set_full_entry(function_value, entry as *const () as usize);
    (name.to_string(), function_value, MethodKind::Normal)
}

/// The cached awaitable class for an async-generator method.
///
/// `asend` selects CPython's `async_generator_asend` (the object returned by
/// `__anext__()`/`asend()`); otherwise the `async_generator_athrow` class
/// (`athrow()` and `aclose()`) is built.
fn asyncgen_method_class(asend: bool) -> i64 {
    let key = if asend {
        "asyncio.AsyncGenASend"
    } else {
        "asyncio.AsyncGenAThrow"
    };
    if let Some(cached) = crate::core::globals::registry_get(key) {
        return cached;
    }
    let mut methods = vec![
        agen_native_method(
            "send",
            "_asyncgen_method_send",
            agen_method_send_entry,
            vec![agen_self_parameter(), agen_parameter("value")],
        ),
        agen_native_method(
            "throw",
            "_asyncgen_method_throw",
            agen_method_throw_entry,
            vec![
                agen_self_parameter(),
                agen_parameter("typ"),
                agen_default_parameter("val"),
                agen_default_parameter("tb"),
            ],
        ),
        agen_native_method(
            "close",
            "_asyncgen_method_close",
            agen_method_close_entry,
            vec![agen_self_parameter()],
        ),
        agen_native_method(
            "__await__",
            "_asyncgen_method_await",
            agen_method_await_entry,
            vec![agen_self_parameter()],
        ),
        agen_native_method(
            "__del__",
            "_asyncgen_method_del",
            agen_method_del_entry,
            vec![agen_self_parameter()],
        ),
    ];
    if asend {
        methods.push(agen_native_method(
            "__next__",
            "_asyncgen_method_next",
            agen_method_next_entry,
            vec![agen_self_parameter()],
        ));
    }
    let values: Vec<i64> = methods.iter().map(|(_, function, _)| *function).collect();
    let roots = crate::heap::root_values(&values);
    let name = if asend {
        "async_generator_asend"
    } else {
        "async_generator_athrow"
    };
    let class = value::class_new_full(
        name.to_string(),
        NONE,
        methods,
        vec![(AGEN_METHOD_MARKER.to_string(), value::TRUE)],
    );
    let class_roots = crate::heap::root_values(std::slice::from_ref(&class));
    crate::core::globals::registry_set(key, class);
    crate::heap::release_roots(class_roots);
    crate::heap::release_roots(roots);
    class
}

/// Builds the awaitable for one async-generator method call.
pub(crate) fn asyncgen_method_awaitable(
    generator: i64,
    method: &'static str,
    sendval: i64,
    inject: i64,
    closing: bool,
) -> i64 {
    let asend = matches!(method, "anext" | "asend");
    let class = asyncgen_method_class(asend);
    let roots = crate::heap::root_values(&[class, generator, sendval, inject]);
    let instance = value::instance_new(class);
    let instance_roots = crate::heap::root_values(&[instance]);
    value::instance_setattr(
        instance,
        AGEN_METHOD_STATE.to_string(),
        agen_int(AGEN_METHOD_INIT),
    );
    value::instance_setattr(instance, AGEN_METHOD_GENERATOR.to_string(), generator);
    value::instance_setattr(
        instance,
        AGEN_METHOD_NAME.to_string(),
        value::str_alloc(method.to_string()),
    );
    value::instance_setattr(instance, AGEN_METHOD_SENDVAL.to_string(), sendval);
    value::instance_setattr(instance, AGEN_METHOD_INJECT.to_string(), inject);
    value::instance_setattr(
        instance,
        AGEN_METHOD_CLOSING.to_string(),
        value::bool_value(closing),
    );
    crate::heap::release_roots(instance_roots);
    crate::heap::release_roots(roots);
    instance
}

/// Whether `value` is one of the async-generator method awaitables.
fn is_asyncgen_method(value: i64) -> bool {
    let Some(instance) = value::as_instance(value) else {
        return false;
    };
    matches!(
        value::class_lookup(instance.class, AGEN_METHOD_MARKER),
        Some(value::ClassEntry::Attr(marker)) if marker == value::TRUE
    )
}

fn agen_attr(instance: i64, name: &str) -> i64 {
    value::instance_attr(instance, name).unwrap_or(NONE)
}

fn agen_state(instance: i64) -> i64 {
    value::as_integer(agen_attr(instance, AGEN_METHOD_STATE)).unwrap_or(AGEN_METHOD_INIT)
}

fn agen_set_state(instance: i64, state: i64) {
    value::instance_setattr(instance, AGEN_METHOD_STATE.to_string(), agen_int(state));
}

fn agen_method_name(instance: i64) -> String {
    value::as_str(agen_attr(instance, AGEN_METHOD_NAME))
        .map(str::to_string)
        .unwrap_or_else(|| "aclose".to_string())
}

fn agen_is_closing(instance: i64) -> bool {
    value::truthy(agen_attr(instance, AGEN_METHOD_CLOSING))
}

fn agen_generator(instance: i64) -> i64 {
    agen_attr(instance, AGEN_METHOD_GENERATOR)
}

fn agen_reuse_message(instance: i64) -> &'static str {
    match agen_method_name(instance).as_str() {
        "anext" | "asend" => "cannot reuse already awaited __anext__()/asend()",
        _ => "cannot reuse already awaited aclose()/athrow()",
    }
}

fn agen_running_message(instance: i64) -> &'static str {
    match agen_method_name(instance).as_str() {
        "anext" | "asend" => "anext(): asynchronous generator is already running",
        "aclose" => "aclose(): asynchronous generator is already running",
        _ => "athrow(): asynchronous generator is already running",
    }
}

/// Marks the awaitable closed and, when it was driving the generator, releases
/// its ownership (`ag_running_async`).
fn agen_close_out(instance: i64) {
    let generator = agen_generator(instance);
    // A wrapper that failed its `INIT` running check never owned the
    // generator; clearing the flag here would steal it from the active owner.
    if agen_state(instance) == AGEN_METHOD_ITER {
        crate::fiber::set_agen_running_async(generator, false);
    }
    agen_set_state(instance, AGEN_METHOD_CLOSED);
}

fn agen_detached(tag: u32, message: &str) -> i64 {
    exc::raise_with_message(tag, message);
    let value = exc::pending_value();
    let _ = exc::clear();
    value
}

fn agen_raise_detached(error: i64) -> i64 {
    let roots = crate::heap::root_values(&[error]);
    exc::raise_value_unchained(error);
    crate::heap::release_roots(roots);
    NONE
}

/// Whether an error ending an `aclose()` awaitable means a normal close.
fn agen_close_suppresses(error: i64) -> bool {
    matches!(
        value::exception_data(error).map(|data| data.tag),
        Some(exc::GENERATOR_EXIT) | Some(exc::STOP_ASYNC_ITERATION)
    )
}

/// One resume of the awaitable's async generator.
enum AgenWrapperStep {
    /// The generator suspended on an `await`; the value is handed outward.
    Sent(i64),
    /// The generator yielded one of its own items.
    Item(i64),
    /// The generator suspended on an asyncio wait request.
    Request,
    /// The generator finished.
    Done(i64),
    /// The resume raised; the exception was detached from the fiber.
    Failed(i64),
}

/// Resumes the awaitable. `value` is the send value, `thrown` an exception to
/// raise at the suspension point (`NONE` when none).
fn agen_wrapper_step(instance: i64, value: i64, thrown: i64) -> AgenWrapperStep {
    let generator = agen_generator(instance);
    let closing = agen_is_closing(instance);
    let state = agen_state(instance);
    if state == AGEN_METHOD_CLOSED {
        return AgenWrapperStep::Failed(agen_detached(RUNTIME_ERROR, agen_reuse_message(instance)));
    }
    let (sent, inject) = if state == AGEN_METHOD_INIT {
        if crate::fiber::agen_running_async(generator) {
            agen_set_state(instance, AGEN_METHOD_CLOSED);
            return AgenWrapperStep::Failed(agen_detached(
                RUNTIME_ERROR,
                agen_running_message(instance),
            ));
        }
        if closing {
            crate::fiber::agen_mark_closed(generator);
        }
        agen_set_state(instance, AGEN_METHOD_ITER);
        if thrown != NONE {
            (NONE, thrown)
        } else if closing {
            (NONE, agen_detached(exc::GENERATOR_EXIT, ""))
        } else {
            let sendval = agen_attr(instance, AGEN_METHOD_SENDVAL);
            let inject = agen_attr(instance, AGEN_METHOD_INJECT);
            (if value != NONE { value } else { sendval }, inject)
        }
    } else if thrown != NONE {
        (NONE, thrown)
    } else {
        (value, NONE)
    };
    // CPython's awaitables claim the generator before resuming it, so a
    // second awaitable started from the running body reports "already
    // running" instead of trying to resume the executing fiber.
    crate::fiber::set_agen_running_async(generator, true);
    match crate::fiber::async_gen_step(generator, sent, inject, closing) {
        crate::fiber::AsyncGenStep::Item(item) => AgenWrapperStep::Item(item),
        crate::fiber::AsyncGenStep::Awaited(value) => AgenWrapperStep::Sent(value),
        crate::fiber::AsyncGenStep::Request => AgenWrapperStep::Request,
        crate::fiber::AsyncGenStep::Done(result) => AgenWrapperStep::Done(result),
        crate::fiber::AsyncGenStep::Failed(error) => AgenWrapperStep::Failed(error),
    }
}

/// Whether this is an `athrow()` awaitable already facing an async generator
/// that ran to completion.
///
/// CPython's `async_gen_athrow_send` checks `FRAME_STATE_FINISHED` before it
/// claims the generator and reports `StopIteration`, so awaiting
/// `athrow()`/`aclose()` on an exhausted generator completes normally, while
/// an `asend()`/`__anext__()` awaitable still reports `StopAsyncIteration`.
fn agen_athrow_on_finished(instance: i64) -> bool {
    !agen_is_closing(instance)
        && crate::fiber::agen_is_finished(agen_generator(instance))
        && agen_method_name(instance) == "athrow"
}

/// `send`/`throw`/`__next__` of an async-generator method awaitable.
fn agen_wrapper_resume(instance: i64, value: i64, thrown: i64) -> i64 {
    let generator = agen_generator(instance);
    let closing = agen_is_closing(instance);
    let finished_athrow = agen_athrow_on_finished(instance);
    match agen_wrapper_step(instance, value, thrown) {
        AgenWrapperStep::Sent(value) => {
            crate::fiber::set_agen_running_async(generator, true);
            value
        }
        AgenWrapperStep::Item(item) => {
            agen_close_out(instance);
            exc::raise_stop_iteration(item)
        }
        AgenWrapperStep::Request => {
            crate::fiber::set_agen_running_async(generator, true);
            NONE
        }
        AgenWrapperStep::Done(_) => {
            agen_close_out(instance);
            if closing || finished_athrow {
                exc::raise_stop_iteration(NONE)
            } else {
                exc::raise_with_message(exc::STOP_ASYNC_ITERATION, "")
            }
        }
        AgenWrapperStep::Failed(error) => {
            agen_close_out(instance);
            if closing && agen_close_suppresses(error) {
                exc::raise_stop_iteration(NONE)
            } else {
                agen_raise_detached(error)
            }
        }
    }
}

/// Awaits an async-generator method awaitable to completion.
///
/// This is `hydro_await`'s path for these objects: values yielded by an
/// `await` inside the generator body are propagated outward through the
/// awaiting fiber, and wait requests suspend it with the same request so the
/// enclosing asyncio driver services it.
pub(crate) fn await_asyncgen_method(value: i64) -> Option<i64> {
    if !is_asyncgen_method(value) {
        return None;
    }
    Some(agen_wrapper_await(value))
}

fn agen_wrapper_await(instance: i64) -> i64 {
    let mut next_send = NONE;
    let mut next_throw = NONE;
    // Captured before the first resume: CPython's athrow awaitable only
    // completes normally when the generator was *already* finished.
    let finished_athrow = agen_athrow_on_finished(instance);
    loop {
        let generator = agen_generator(instance);
        let state = agen_state(instance);
        if state == AGEN_METHOD_CLOSED {
            return exc::raise_with_message(RUNTIME_ERROR, agen_reuse_message(instance));
        }
        let closing = agen_is_closing(instance);
        let thrown = std::mem::replace(&mut next_throw, NONE);
        match agen_wrapper_step(instance, next_send, thrown) {
            AgenWrapperStep::Sent(value) => {
                crate::fiber::set_agen_running_async(generator, true);
                next_throw = NONE;
                match crate::fiber::await_yield(value) {
                    Some(sent) => {
                        if exc::pending() {
                            // The driver threw into the awaiting coroutine at
                            // its suspension point: forward that exception to
                            // the async generator, exactly like CPython's
                            // asend awaitable (`gen_throw`).
                            next_throw = exc::pending_value();
                            let _ = exc::clear();
                            next_send = NONE;
                            continue;
                        }
                        next_send = sent;
                    }
                    None => next_send = NONE,
                }
            }
            AgenWrapperStep::Item(item) => {
                agen_close_out(instance);
                return item;
            }
            AgenWrapperStep::Request => {
                let request = crate::fiber::take_request(generator);
                if let Some(request) = request {
                    crate::fiber::set_agen_running_async(generator, true);
                    let _ = crate::fiber::suspend_current(Some(request));
                    if exc::pending() {
                        // The asyncio driver resolved the wait by throwing
                        // into the awaiting coroutine (task cancellation):
                        // deliver that exception to the async generator's
                        // suspension point so its `finally` blocks run,
                        // mirroring the awaitable's `throw()`.
                        next_throw = exc::pending_value();
                        let _ = exc::clear();
                        next_send = NONE;
                        continue;
                    }
                }
                next_send = NONE;
            }
            AgenWrapperStep::Done(_) => {
                agen_close_out(instance);
                if closing || finished_athrow {
                    return NONE;
                }
                return exc::raise_with_message(exc::STOP_ASYNC_ITERATION, "");
            }
            AgenWrapperStep::Failed(error) => {
                agen_close_out(instance);
                if closing && agen_close_suppresses(error) {
                    let _ = exc::clear();
                    return NONE;
                }
                return agen_raise_detached(error);
            }
        }
    }
}

extern "C" fn agen_method_send_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, value]`.
    let (instance, value) = unsafe { (*argv, *argv.add(1)) };
    agen_wrapper_resume(instance, value, NONE)
}

extern "C" fn agen_method_next_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    agen_wrapper_resume(unsafe { *argv }, NONE, NONE)
}

extern "C" fn agen_method_throw_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, typ, val, tb]`.
    let (instance, typ, val, tb) = unsafe { (*argv, *argv.add(1), *argv.add(2), *argv.add(3)) };
    let exception = exception_from_throw(typ, val, tb);
    if exc::pending() {
        return NONE;
    }
    agen_wrapper_resume(instance, NONE, exception)
}

extern "C" fn agen_method_close_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let instance = unsafe { *argv };
    if agen_state(instance) == AGEN_METHOD_CLOSED {
        return NONE;
    }
    let exception = agen_detached(exc::GENERATOR_EXIT, "");
    match agen_wrapper_step(instance, NONE, exception) {
        AgenWrapperStep::Sent(_) | AgenWrapperStep::Item(_) => {
            agen_close_out(instance);
            exc::raise_with_message(RUNTIME_ERROR, "coroutine ignored GeneratorExit")
        }
        AgenWrapperStep::Request | AgenWrapperStep::Done(_) => {
            agen_close_out(instance);
            NONE
        }
        AgenWrapperStep::Failed(error) => {
            agen_close_out(instance);
            if agen_close_suppresses(error) {
                let _ = exc::clear();
                NONE
            } else {
                agen_raise_detached(error)
            }
        }
    }
}

extern "C" fn agen_method_await_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    unsafe { *argv }
}

extern "C" fn agen_method_del_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let instance = unsafe { *argv };
    if agen_state(instance) != AGEN_METHOD_INIT {
        return NONE;
    }
    agen_set_state(instance, AGEN_METHOD_CLOSED);
    let generator = agen_generator(instance);
    let method = match agen_method_name(instance).as_str() {
        // CPython's `__anext__()` awaitable is an `asend` object and warns
        // with that method name.
        "anext" => "asend".to_string(),
        other => other.to_string(),
    };
    let qualname = value::fiber_state_mut(generator)
        .map(|state| state.name.clone())
        .unwrap_or_default();
    let message = format!("coroutine method '{method}' of '{qualname}' was never awaited");
    crate::modules::warnings::warn_category(&message, exc::RUNTIME_WARNING);
    NONE
}

// -------------------------------------------------------------------------
// Fiber type classes (`type(gen).__next__`, `type(agen).__anext__`)
// -------------------------------------------------------------------------

/// One unbound protocol method on a fiber's native class.
///
/// The class is read directly (`type(it).__anext__`) and the resulting
/// function value is called with the receiver explicitly, so it must be a
/// plain wrapper function (`FunctionBody::Wrapper`) whose entry reads
/// `argv[0]`, not a native full-entry method (those only work when bound to an
/// instance).
fn fiber_type_method(
    name: &str,
    entry: extern "C" fn(*const i64) -> i64,
    arity: usize,
) -> (String, i64, MethodKind) {
    (
        name.to_string(),
        value::function_new(entry as *const () as usize, arity, name.to_string()),
        MethodKind::Normal,
    )
}

/// Builds the native class `type()` reports for a generator, coroutine or
/// async generator, with the protocol methods as unbound callables.
pub(crate) fn fiber_type_class(name: &str) -> i64 {
    let mut methods: Vec<(String, i64, MethodKind)> = Vec::new();
    match name {
        "async_generator" => {
            methods.push(fiber_type_method("__aiter__", fiber_type_aiter_entry, 1));
            methods.push(fiber_type_method("__anext__", fiber_type_anext_entry, 1));
            methods.push(fiber_type_method("asend", fiber_type_asend_entry, 2));
            methods.push(fiber_type_method("athrow", fiber_type_athrow_entry, 2));
            methods.push(fiber_type_method("aclose", fiber_type_aclose_entry, 1));
        }
        "generator" => {
            methods.push(fiber_type_method("__iter__", fiber_type_self_entry, 1));
            methods.push(fiber_type_method("__next__", fiber_type_gen_next_entry, 1));
            methods.push(fiber_type_method("send", fiber_type_gen_send_entry, 2));
            methods.push(fiber_type_method("throw", fiber_type_gen_throw_entry, 2));
            methods.push(fiber_type_method("close", fiber_type_gen_close_entry, 1));
        }
        "coroutine" => {
            methods.push(fiber_type_method(
                "__await__",
                fiber_type_coro_await_entry,
                1,
            ));
            methods.push(fiber_type_method("send", fiber_type_gen_send_entry, 2));
            methods.push(fiber_type_method("throw", fiber_type_gen_throw_entry, 2));
            methods.push(fiber_type_method("close", fiber_type_gen_close_entry, 1));
        }
        _ => return value::object_class(),
    }
    let values: Vec<i64> = methods.iter().map(|(_, function, _)| *function).collect();
    let roots = crate::heap::root_values(&values);
    let class = value::class_new_full(name.to_string(), NONE, methods, Vec::new());
    crate::heap::release_roots(roots);
    class
}

extern "C" fn fiber_type_aiter_entry(argv: *const i64) -> i64 {
    // SAFETY: the wrapper arity is 1 and the caller supplies the receiver.
    crate::fiber::async_generator_aiter(unsafe { *argv })
}

extern "C" fn fiber_type_anext_entry(argv: *const i64) -> i64 {
    // SAFETY: the wrapper arity is 1 and the caller supplies the receiver.
    crate::fiber::async_generator_anext_awaitable(unsafe { *argv })
}

extern "C" fn fiber_type_asend_entry(argv: *const i64) -> i64 {
    // SAFETY: the wrapper arity is 2.
    let (generator, value) = unsafe { (*argv, *argv.add(1)) };
    crate::fiber::asend_value(generator, value)
}

extern "C" fn fiber_type_athrow_entry(argv: *const i64) -> i64 {
    // SAFETY: the wrapper arity is 2.
    let (generator, typ) = unsafe { (*argv, *argv.add(1)) };
    let exception = exception_from_throw(typ, NONE, NONE);
    if exc::pending() {
        return NONE;
    }
    crate::fiber::athrow_value(generator, exception)
}

extern "C" fn fiber_type_aclose_entry(argv: *const i64) -> i64 {
    // SAFETY: the wrapper arity is 1.
    crate::fiber::aclose_value(unsafe { *argv })
}

extern "C" fn fiber_type_self_entry(argv: *const i64) -> i64 {
    // SAFETY: the wrapper arity is 1.
    unsafe { *argv }
}

extern "C" fn fiber_type_gen_next_entry(argv: *const i64) -> i64 {
    // SAFETY: the wrapper arity is 1.
    crate::fiber::send_value(unsafe { *argv }, NONE)
}

extern "C" fn fiber_type_gen_send_entry(argv: *const i64) -> i64 {
    // SAFETY: the wrapper arity is 2.
    let (generator, value) = unsafe { (*argv, *argv.add(1)) };
    crate::fiber::send_value(generator, value)
}

extern "C" fn fiber_type_gen_throw_entry(argv: *const i64) -> i64 {
    // SAFETY: the wrapper arity is 2.
    let (generator, typ) = unsafe { (*argv, *argv.add(1)) };
    let exception = exception_from_throw(typ, NONE, NONE);
    if exc::pending() {
        return NONE;
    }
    crate::fiber::throw_value(generator, exception)
}

extern "C" fn fiber_type_gen_close_entry(argv: *const i64) -> i64 {
    // SAFETY: the wrapper arity is 1.
    crate::fiber::close_value(unsafe { *argv })
}

extern "C" fn fiber_type_coro_await_entry(argv: *const i64) -> i64 {
    // SAFETY: the wrapper arity is 1.
    coroutine_wrapper_new(unsafe { *argv })
}

// -------------------------------------------------------------------------
// Coroutine awaitable wrapper (`coro.__await__()`)
// -------------------------------------------------------------------------

/// The coroutine the wrapper drives.
const CORO_WRAPPER_TARGET: &str = "_coroutine";

fn coroutine_wrapper_class() -> i64 {
    let key = "asyncio.CoroutineWrapper";
    if let Some(cached) = crate::core::globals::registry_get(key) {
        return cached;
    }
    let methods = vec![
        agen_native_method(
            "send",
            "_coro_wrapper_send",
            coroutine_wrapper_send_entry,
            vec![agen_self_parameter(), agen_parameter("value")],
        ),
        agen_native_method(
            "throw",
            "_coro_wrapper_throw",
            coroutine_wrapper_throw_entry,
            vec![
                agen_self_parameter(),
                agen_parameter("typ"),
                agen_default_parameter("val"),
                agen_default_parameter("tb"),
            ],
        ),
        agen_native_method(
            "close",
            "_coro_wrapper_close",
            coroutine_wrapper_close_entry,
            vec![agen_self_parameter()],
        ),
        agen_native_method(
            "__iter__",
            "_coro_wrapper_iter",
            coroutine_wrapper_self_entry,
            vec![agen_self_parameter()],
        ),
        agen_native_method(
            "__next__",
            "_coro_wrapper_next",
            coroutine_wrapper_next_entry,
            vec![agen_self_parameter()],
        ),
        agen_native_method(
            "__await__",
            "_coro_wrapper_await",
            coroutine_wrapper_self_entry,
            vec![agen_self_parameter()],
        ),
    ];
    let values: Vec<i64> = methods.iter().map(|(_, function, _)| *function).collect();
    let roots = crate::heap::root_values(&values);
    let class = value::class_new_full(
        "coroutine_wrapper".to_string(),
        NONE,
        methods,
        vec![("__coroutine_wrapper__".to_string(), value::TRUE)],
    );
    let class_roots = crate::heap::root_values(std::slice::from_ref(&class));
    crate::core::globals::registry_set(key, class);
    crate::heap::release_roots(class_roots);
    crate::heap::release_roots(roots);
    class
}

/// Builds `coro.__await__()`: an iterator that drives `coroutine`.
pub(crate) fn coroutine_wrapper_new(coroutine: i64) -> i64 {
    let class = coroutine_wrapper_class();
    let roots = crate::heap::root_values(&[class, coroutine]);
    let instance = value::instance_new(class);
    value::instance_setattr(instance, CORO_WRAPPER_TARGET.to_string(), coroutine);
    crate::heap::release_roots(roots);
    instance
}

fn coroutine_wrapper_target(instance: i64) -> i64 {
    value::instance_attr(instance, CORO_WRAPPER_TARGET).unwrap_or(NONE)
}

extern "C" fn coroutine_wrapper_send_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, value]`.
    let (instance, value) = unsafe { (*argv, *argv.add(1)) };
    crate::fiber::send_value(coroutine_wrapper_target(instance), value)
}

extern "C" fn coroutine_wrapper_throw_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self, typ, val, tb]`.
    let (instance, typ, val, tb) = unsafe { (*argv, *argv.add(1), *argv.add(2), *argv.add(3)) };
    let exception = exception_from_throw(typ, val, tb);
    if exc::pending() {
        return NONE;
    }
    crate::fiber::throw_value(coroutine_wrapper_target(instance), exception)
}

extern "C" fn coroutine_wrapper_close_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let instance = unsafe { *argv };
    crate::fiber::close_value(coroutine_wrapper_target(instance))
}

extern "C" fn coroutine_wrapper_self_entry(argv: *const i64) -> i64 {
    unsafe { *argv }
}

extern "C" fn coroutine_wrapper_next_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    let instance = unsafe { *argv };
    crate::fiber::send_value(coroutine_wrapper_target(instance), NONE)
}

/// Reports CPython's deprecation of the legacy `(type, exc, tb)` signature.
fn warn_throw_signature(method: &str) {
    crate::modules::warnings::warn_category(
        &format!(
            "the (type, exc, tb) signature of {method}() is deprecated, \
             use the single-arg signature instead."
        ),
        exc::DEPRECATION_WARNING,
    );
}

/// Coerces `throw(typ[, val[, tb]])` / `athrow(typ[, val[, tb]])` to a value
/// to raise.
///
/// Mirrors CPython's `_gen_throw`/`_PyErr_NormalizeException`: the traceback
/// slot must hold a traceback object (or `None`), an exception instance may
/// not carry a separate value, a class is instantiated through the usual
/// normalization rules (a matching instance is reused unchanged, a tuple is
/// unpacked into the constructor, anything else becomes its only argument),
/// and any other value reports CPython's `TypeError` naming its type.
///
/// Errors that CPython raises from `throw()` itself (the traceback check, the
/// instance/value conflict and the non-exception value) are left pending so
/// the caller reports them without resuming the generator. A constructor that
/// raises, or that returns something other than a `BaseException` instance,
/// yields the resulting exception *value* instead: CPython throws it at the
/// suspension point.
fn exception_from_throw(typ: i64, val: i64, tb: i64) -> i64 {
    if tb != NONE && !exc::is_traceback(tb) {
        exc::raise_with_message(
            TYPE_ERROR,
            "throw() third argument must be a traceback object",
        );
        return NONE;
    }
    if value::exception_data(typ).is_some() {
        if val != NONE {
            exc::raise_with_message(
                TYPE_ERROR,
                "instance exception may not have a separate value",
            );
            return NONE;
        }
        if tb != NONE {
            exc::set_exception_traceback(typ, tb);
        }
        return typ;
    }
    if exc::is_exception_class(typ) {
        if val != NONE {
            let matches = builtins::isinstance(val, typ);
            if exc::pending() {
                return NONE;
            }
            if value::truthy(matches) {
                if tb != NONE {
                    exc::set_exception_traceback(val, tb);
                }
                return val;
            }
        }
        let raised = if val == NONE {
            builtins::call(typ, 0, std::ptr::null())
        } else if let Some(items) = value::as_tuple(val) {
            let roots = crate::heap::root_values(items);
            let raised = builtins::call(typ, items.len(), items.as_ptr());
            crate::heap::release_roots(roots);
            raised
        } else {
            builtins::call(typ, 1, &val)
        };
        if exc::pending() {
            // A constructor that raised: CPython throws its error into the
            // generator rather than reporting it from the `throw()` call.
            let error = exc::pending_value();
            let _ = exc::clear();
            return error;
        }
        if value::exception_data(raised).is_none() {
            let type_name = if value::as_class(raised).is_some() {
                "type".to_string()
            } else {
                value::type_name_of(raised)
            };
            let message = format!(
                "calling {} should have returned an instance of BaseException, not {type_name}",
                value::repr(typ)
            );
            return agen_detached(TYPE_ERROR, &message);
        }
        if tb != NONE {
            exc::set_exception_traceback(raised, tb);
        }
        return raised;
    }
    let type_name = if value::as_class(typ).is_some() {
        "type".to_string()
    } else {
        value::type_name_of(typ)
    };
    exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "exceptions must be classes or instances deriving from BaseException, not {type_name}"
        ),
    );
    NONE
}

/// `agen.athrow(typ[, val[, tb]])`: builds the athrow awaitable.
fn athrow_method(generator: i64, args: &[i64]) -> i64 {
    if args.len() > 1 {
        warn_throw_signature("athrow");
    }
    if args[0] == NONE {
        // CPython keeps the raw argument tuple and only rejects `None` when
        // the awaitable is first driven; Hydro stores the initial exception,
        // so keep it as "no exception" until then.
        return crate::fiber::athrow_value(generator, NONE);
    }
    let val = args.get(1).copied().unwrap_or(NONE);
    let tb = args.get(2).copied().unwrap_or(NONE);
    let exception = exception_from_throw(args[0], val, tb);
    if exc::pending() {
        return NONE;
    }
    crate::fiber::athrow_value(generator, exception)
}

/// Methods of a task (a coroutine fiber scheduled by asyncio).
fn coroutine_method(obj: i64, method: &str, args: &[i64]) -> i64 {
    // A plain coroutine object (not an asyncio Task) exposes the generator
    // protocol: `send(value)`, `throw(exception)` and `close()`. Awaiting the
    // object drives these same primitives.
    if value::as_fiber(obj).is_some_and(|fiber| !fiber.owned) {
        match method {
            "send" => {
                if let Some(err) = check_arity("coroutine", method, args.len(), 1, 1) {
                    return err;
                }
                return crate::fiber::send_value(obj, args[0]);
            }
            "throw" => {
                if let Some(err) = check_arity("coroutine", method, args.len(), 1, 1) {
                    return err;
                }
                return crate::fiber::throw_value(obj, args[0]);
            }
            "close" => {
                if let Some(err) = check_arity("coroutine", method, args.len(), 0, 0) {
                    return err;
                }
                return crate::fiber::close_value(obj);
            }
            _ => {}
        }
    }
    match method {
        "cancel" => {
            if let Some(err) = check_arity("Task", method, args.len(), 0, 1) {
                return err;
            }
            crate::fiber::cancel_value(obj)
        }
        "done" => {
            if let Some(err) = check_arity("Task", method, args.len(), 0, 0) {
                return err;
            }
            if crate::fiber::is_done(obj) {
                value::TRUE
            } else {
                value::FALSE
            }
        }
        "cancelled" => {
            if let Some(err) = check_arity("Task", method, args.len(), 0, 0) {
                return err;
            }
            if crate::fiber::is_cancelled(obj) {
                value::TRUE
            } else {
                value::FALSE
            }
        }
        "result" => {
            if let Some(err) = check_arity("Task", method, args.len(), 0, 0) {
                return err;
            }
            if !crate::fiber::is_done(obj) {
                return exc::raise_with_message(RUNTIME_ERROR, "task is not done");
            }
            crate::fiber::finish_value(obj)
        }
        "exception" => {
            if let Some(err) = check_arity("Task", method, args.len(), 0, 0) {
                return err;
            }
            if !crate::fiber::is_done(obj) {
                return exc::raise_with_message(RUNTIME_ERROR, "task is not done");
            }
            if crate::fiber::is_cancelled(obj) {
                return crate::fiber::raise_error(obj);
            }
            crate::fiber::exception_value(obj)
        }
        // A plain coroutine (not a scheduler-owned task) exposes the raw
        // coroutine protocol: `send`, `throw`, `close` and `__await__`.
        "send" if !is_task_fiber(obj) => {
            if let Some(err) = check_arity("coroutine", method, args.len(), 1, 1) {
                return err;
            }
            crate::fiber::send_value(obj, args[0])
        }
        "throw" if !is_task_fiber(obj) => {
            if let Some(err) = check_arity("coroutine", method, args.len(), 1, 3) {
                return err;
            }
            if args.len() > 1 {
                warn_throw_signature("throw");
            }
            let val = args.get(1).copied().unwrap_or(NONE);
            let tb = args.get(2).copied().unwrap_or(NONE);
            let exception = exception_from_throw(args[0], val, tb);
            if exc::pending() {
                return NONE;
            }
            crate::fiber::throw_value(obj, exception)
        }
        "close" if !is_task_fiber(obj) => {
            if let Some(err) = check_arity("coroutine", method, args.len(), 0, 0) {
                return err;
            }
            crate::fiber::close_value(obj)
        }
        "__await__" if !is_task_fiber(obj) => {
            if let Some(err) = check_arity("coroutine", method, args.len(), 0, 0) {
                return err;
            }
            coroutine_wrapper_new(obj)
        }
        _ => attribute_error(obj, method),
    }
}

/// Whether `value` is an asyncio task (a scheduler-owned coroutine fiber).
fn is_task_fiber(value: i64) -> bool {
    value::as_fiber(value)
        .map(|fiber| fiber.owned)
        .unwrap_or(false)
}

/// Converts a `co_*` integer argument, or raises `TypeError`.
fn code_count(item: i64, field: &str) -> Option<usize> {
    match value::as_integer(item).and_then(|n| usize::try_from(n).ok()) {
        Some(n) => Some(n),
        None => {
            exc::raise_with_message(
                TYPE_ERROR,
                &format!("{field} must be a non-negative integer"),
            );
            None
        }
    }
}

/// Converts a tuple of strings (`co_varnames`, `co_names`, ...), or raises.
fn code_strings(item: i64, field: &str) -> Option<Vec<String>> {
    let Some(items) = value::as_tuple(item) else {
        exc::raise_with_message(TYPE_ERROR, &format!("{field} must be a tuple"));
        return None;
    };
    let mut out = Vec::with_capacity(items.len());
    for &entry in items {
        match value::as_str(entry) {
            Some(text) => out.push(text.to_string()),
            None => {
                exc::raise_with_message(TYPE_ERROR, &format!("{field} must be a tuple of str"));
                return None;
            }
        }
    }
    Some(out)
}

/// `code.replace(**changes)`: a code object with the named fields replaced.
///
/// Hydro code objects are derived metadata with no bytecode, so the
/// instruction/line/exception tables are accepted and not stored; every field
/// the runtime does model is copied unchanged unless the caller replaces it.
fn code_replace(code: i64, args: &[i64], changes: &[(String, i64)]) -> i64 {
    if !args.is_empty() {
        return type_error("code.replace() takes no positional arguments".to_string());
    }
    let Some(state) = value::as_code(code) else {
        return attribute_error(code, "replace");
    };
    let mut next = value::CodeState {
        name: state.name.clone(),
        qualname: state.qualname.clone(),
        filename: state.filename.clone(),
        first_line: state.first_line,
        argcount: state.argcount,
        posonlyargcount: state.posonlyargcount,
        kwonlyargcount: state.kwonlyargcount,
        flags: state.flags,
        nlocals: state.nlocals,
        varnames: state.varnames.clone(),
        source: state.source.clone(),
    };
    let text = |field: &str, item: i64| -> Option<String> {
        match value::as_str(item) {
            Some(text) => Some(text.to_string()),
            None => {
                exc::raise_with_message(TYPE_ERROR, &format!("{field} must be a str"));
                None
            }
        }
    };
    for (name, item) in changes {
        match name.as_str() {
            "co_name" => match text("co_name", *item) {
                Some(value) => next.name = value,
                None => return NONE,
            },
            "co_qualname" => match text("co_qualname", *item) {
                Some(value) => next.qualname = value,
                None => return NONE,
            },
            "co_filename" => match text("co_filename", *item) {
                Some(value) => next.filename = value,
                None => return NONE,
            },
            "co_firstlineno" => match code_count(*item, "co_firstlineno") {
                Some(value) => next.first_line = value as u32,
                None => return NONE,
            },
            "co_argcount" => match code_count(*item, "co_argcount") {
                Some(value) => next.argcount = value,
                None => return NONE,
            },
            "co_posonlyargcount" => match code_count(*item, "co_posonlyargcount") {
                Some(value) => next.posonlyargcount = value,
                None => return NONE,
            },
            "co_kwonlyargcount" => match code_count(*item, "co_kwonlyargcount") {
                Some(value) => next.kwonlyargcount = value,
                None => return NONE,
            },
            "co_nlocals" => match code_count(*item, "co_nlocals") {
                Some(value) => next.nlocals = value,
                None => return NONE,
            },
            "co_flags" => match code_count(*item, "co_flags") {
                Some(value) => next.flags = value as u32,
                None => return NONE,
            },
            "co_varnames" => match code_strings(*item, "co_varnames") {
                Some(value) => next.varnames = value,
                None => return NONE,
            },
            // Accepted for CPython compatibility. The runtime keeps no
            // bytecode, constants, cell/free variable tables, line table or
            // exception table, so these fields have no stored counterpart.
            "co_code" | "co_consts" | "co_names" | "co_freevars" | "co_cellvars"
            | "co_linetable" | "co_exceptiontable" | "co_stacksize" => {}
            _ => {
                return type_error(format!(
                    "code.replace() got an unexpected keyword argument '{name}'"
                ))
            }
        }
    }
    let new_code = value::code_new(next);
    // A replaced code object is still the same compiled unit: `exec()`/`eval()`
    // resolve code values through the dynamic-compilation table, so register
    // the new object as an alias of the original before returning it. Without
    // the alias `exec(code.replace(...))` raises "not a runtime-compiled unit".
    crate::core::compile_runtime::register_code_alias(new_code, code);
    new_code
}

/// Keyword-aware dispatch for code-object methods.
fn code_method_kw(obj: i64, method: &str, args: &[i64], changes: &[(String, i64)]) -> i64 {
    match method {
        "replace" => code_replace(obj, args, changes),
        _ => {
            if changes.is_empty() {
                code_method(obj, method, args.len(), args.as_ptr())
            } else {
                type_error(format!("code.{method}() takes no keyword arguments"))
            }
        }
    }
}

/// Methods of a code object.
fn code_method(obj: i64, method: &str, argc: usize, argv: *const i64) -> i64 {
    let args: &[i64] = if argc == 0 {
        &[]
    } else if argv.is_null() {
        return type_error(format!(
            "code.{method}() received {argc} argument(s) without an argument buffer"
        ));
    } else {
        // SAFETY: the ABI guarantees `argv..argv+argc` is readable.
        unsafe { std::slice::from_raw_parts(argv, argc) }
    };
    match method {
        // The runtime's code objects describe no instructions, so the line
        // and position iterators are empty; the calls still exist and return
        // the documented iterable shape.
        "co_lines" | "co_positions" => {
            if let Some(err) = check_arity("code", method, args.len(), 0, 0) {
                return err;
            }
            value::list_new(Vec::new())
        }
        "replace" => code_replace(obj, args, &[]),
        _ => attribute_error(obj, method),
    }
}

#[cfg(test)]
mod tests {
    use super::{call, call_kw, delete_attr, getattr, setattr};
    use crate::container;
    use crate::value::{self, encode_int, FALSE, NONE, TRUE};
    use hydro_ir::{MethodKind, ParamKind};
    use num_bigint::BigInt;

    fn int(n: i64) -> i64 {
        encode_int(n).expect("representable")
    }

    fn string(s: &str) -> i64 {
        value::str_from_bytes(s.as_bytes())
    }

    fn list(items: &[i64]) -> i64 {
        value::list_new(items.to_vec())
    }

    fn dict(pairs: &[(i64, i64)]) -> i64 {
        value::dict_new(pairs.to_vec())
    }

    fn tuple(items: &[i64]) -> i64 {
        value::tuple_new(items.to_vec())
    }

    fn set(items: &[i64]) -> i64 {
        value::set_new(items.to_vec())
    }

    fn reset() {
        // A reset frees every object in the process-wide heap, so it must not
        // overlap another test that is resetting (or a test that holds the
        // heap for its whole body, e.g. the stdlib surface test).
        let _heap_guard = crate::heap::heap_reset_test_guard();
        crate::exc::init();
        crate::heap::reset();
        value::clear_shared_function_attributes();
    }

    fn invoke(obj: i64, name: &str, args: &[i64]) -> i64 {
        call(obj, name.as_ptr(), name.len(), args.len(), args.as_ptr())
    }

    fn message() -> String {
        let v = crate::exc::pending_value();
        value::exception_data(v)
            .map(|d| d.msg.clone())
            .unwrap_or_default()
    }

    fn error_tag() -> i64 {
        crate::exc::pending_tag()
    }

    fn text(v: i64) -> String {
        value::as_str(v).expect("string result").to_string()
    }

    fn items(v: i64) -> Vec<i64> {
        value::as_list(v).expect("list result").to_vec()
    }

    fn rendered_list(v: i64) -> String {
        value::to_string(v)
    }

    #[test]
    fn case_mapping_and_whitespace() {
        reset();
        assert_eq!(
            text(invoke(string("Hello World"), "upper", &[])),
            "HELLO WORLD"
        );
        assert_eq!(
            text(invoke(string("Hello World"), "lower", &[])),
            "hello world"
        );
        // Full Unicode case mapping (ß -> SS).
        assert_eq!(text(invoke(string("straße"), "upper", &[])), "STRASSE");

        let padded = string("  \u{2003}Hi\u{2003}  ");
        assert_eq!(text(invoke(padded, "strip", &[])), "Hi");
        assert_eq!(text(invoke(padded, "lstrip", &[])), "Hi\u{2003}  ");
        assert_eq!(text(invoke(padded, "rstrip", &[])), "  \u{2003}Hi");
        assert!(!crate::exc::pending());
    }

    #[test]
    fn strip_character_sets() {
        reset();
        // The optional argument is a set of characters, not a substring.
        let dotted = string("..hello..");
        assert_eq!(text(invoke(dotted, "strip", &[string(".")])), "hello");
        assert_eq!(text(invoke(dotted, "lstrip", &[string(".")])), "hello..");
        assert_eq!(text(invoke(dotted, "rstrip", &[string(".")])), "..hello");
        assert_eq!(
            text(invoke(string("xyxhelloyxy"), "strip", &[string("xy")])),
            "hello"
        );
        // Characters are matched whole, never byte-wise.
        assert_eq!(
            text(invoke(
                string("\u{2003}\u{2003}data\u{2003}"),
                "strip",
                &[string("\u{2003}")]
            )),
            "data"
        );
        // An empty set strips nothing; `None` selects whitespace stripping.
        assert_eq!(
            text(invoke(string("  ab  "), "strip", &[string("")])),
            "  ab  "
        );
        assert_eq!(text(invoke(string("  ab  "), "strip", &[NONE])), "ab");
        assert_eq!(text(invoke(string("\t ab \n"), "lstrip", &[NONE])), "ab \n");
        assert_eq!(
            text(invoke(string("  ab  "), "rstrip", &[string(" ")])),
            "  ab"
        );
        // Stripping a string made only of the set leaves an empty string.
        assert_eq!(text(invoke(string("..."), "strip", &[string(".")])), "");
        assert!(!crate::exc::pending());
    }

    #[test]
    fn strip_argument_errors() {
        reset();
        invoke(string("ab"), "strip", &[int(1)]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "strip arg must be None or str");

        reset();
        invoke(string("ab"), "lstrip", &[int(1)]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "lstrip arg must be None or str");

        reset();
        invoke(string("ab"), "rstrip", &[string("."), string(".")]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "rstrip() takes at most 1 argument (2 given)");
    }

    #[test]
    fn padding_methods() {
        reset();
        assert_eq!(text(invoke(string("ab"), "rjust", &[int(5)])), "   ab");
        assert_eq!(
            text(invoke(string("ab"), "rjust", &[int(5), string("-")])),
            "---ab"
        );
        assert_eq!(text(invoke(string("ab"), "ljust", &[int(5)])), "ab   ");
        assert_eq!(
            text(invoke(string("ab"), "ljust", &[int(5), string("-")])),
            "ab---"
        );
        // An odd amount of padding keeps the extra character on the right.
        assert_eq!(text(invoke(string("a"), "center", &[int(6)])), "  a   ");
        assert_eq!(
            text(invoke(string("ab"), "center", &[int(5), string("-")])),
            "--ab-"
        );
        assert_eq!(text(invoke(string("abc"), "center", &[int(3)])), "abc");
        // Width is a code-point count, and the fill character may be any
        // single character, including a non-ASCII one.
        assert_eq!(
            text(invoke(string("äöü"), "rjust", &[int(4), string("·")])),
            "·äöü"
        );
        assert_eq!(
            text(invoke(string("é"), "center", &[int(4), string("é")])),
            "éééé"
        );
        // A width no greater than the current length returns the string
        // unchanged, including a negative width.
        assert_eq!(text(invoke(string("abc"), "rjust", &[int(2)])), "abc");
        assert_eq!(text(invoke(string("abc"), "ljust", &[int(-1)])), "abc");
        assert_eq!(text(invoke(string(""), "center", &[int(0)])), "");

        assert_eq!(text(invoke(string("42"), "zfill", &[int(5)])), "00042");
        assert_eq!(text(invoke(string("-42"), "zfill", &[int(5)])), "-0042");
        assert_eq!(text(invoke(string("+42"), "zfill", &[int(5)])), "+0042");
        assert_eq!(text(invoke(string("-42"), "zfill", &[int(2)])), "-42");
        assert_eq!(text(invoke(string(""), "zfill", &[int(2)])), "00");
        assert!(!crate::exc::pending());
    }

    #[test]
    fn padding_errors() {
        reset();
        invoke(string("a"), "rjust", &[string("3")]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "'str' object cannot be interpreted as an integer"
        );

        reset();
        invoke(string("a"), "ljust", &[int(3), string("")]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "The fill character must be exactly one character long"
        );

        reset();
        invoke(string("a"), "center", &[int(3), string("xy")]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "The fill character must be exactly one character long"
        );

        reset();
        invoke(string("a"), "rjust", &[int(3), int(5)]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "The fill character must be a unicode character, not int"
        );

        reset();
        invoke(string("a"), "rjust", &[]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "rjust() takes at least 1 argument (0 given)");

        reset();
        invoke(string("a"), "center", &[int(1), string(" "), string(" ")]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "center() takes at most 2 arguments (3 given)");

        reset();
        invoke(string("a"), "zfill", &[int(2), string("0")]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "str.zfill() takes exactly one argument (2 given)"
        );
    }

    #[test]
    fn split_forms() {
        reset();
        assert_eq!(
            rendered_list(invoke(string("a b  c"), "split", &[])),
            "['a', 'b', 'c']"
        );
        assert_eq!(
            rendered_list(invoke(string("a,,b"), "split", &[string(",")])),
            "['a', '', 'b']"
        );
        assert_eq!(
            rendered_list(invoke(string(""), "split", &[string(",")])),
            "['']"
        );
        assert_eq!(rendered_list(invoke(string("   "), "split", &[])), "[]");

        let value = invoke(string("abc"), "split", &[string("")]);
        assert_eq!(value, NONE);
        assert_eq!(error_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(message(), "empty separator");

        reset();
        invoke(string("abc"), "split", &[int(1)]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "must be str or None, not int");
    }

    #[test]
    fn join_results_and_errors() {
        reset();
        let joined = invoke(
            string("-"),
            "join",
            &[list(&[string("a"), string("b"), string("c")])],
        );
        assert_eq!(text(joined), "a-b-c");
        assert_eq!(text(invoke(string(""), "join", &[list(&[])])), "");

        // Tuples are iterables too.
        assert_eq!(
            text(invoke(
                string("-"),
                "join",
                &[tuple(&[string("a"), string("b"), string("c")])]
            )),
            "a-b-c"
        );

        // Every other iterable is consumed through the iterator ABI.
        let iterator = crate::core::iter::iter_new(list(&[string("a"), string("b")]));
        assert_eq!(text(invoke(string("+"), "join", &[iterator])), "a+b");

        let generator = value::fiber_generator_new(
            yields_join_parts as *const () as usize,
            "join_parts".to_string(),
            Vec::new(),
        )
        .expect("generator");
        assert_eq!(text(invoke(string("/"), "join", &[generator])), "a/b");

        invoke(string("a"), "join", &[list(&[int(1), int(2)])]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "sequence item 0: expected str instance, int found"
        );

        reset();
        invoke(string("a"), "join", &[tuple(&[string("a"), int(1)])]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "sequence item 1: expected str instance, int found"
        );

        reset();
        let generator = value::fiber_generator_new(
            yields_join_int as *const () as usize,
            "join_int".to_string(),
            Vec::new(),
        )
        .expect("generator");
        invoke(string("a"), "join", &[generator]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "sequence item 0: expected str instance, int found"
        );

        reset();
        invoke(string("a"), "join", &[int(1)]);
        assert_eq!(message(), "'int' object is not iterable");
    }

    /// Generator body yielding the string parts `a`, `b` for the join tests.
    extern "C" fn yields_join_parts(_argv: *const i64) -> i64 {
        crate::fiber::yield_value(string("a"));
        crate::fiber::yield_value(string("b"));
        NONE
    }

    /// Generator body yielding a non-string item, rejected by `str.join`.
    extern "C" fn yields_join_int(_argv: *const i64) -> i64 {
        crate::fiber::yield_value(int(1));
        NONE
    }

    #[test]
    fn generator_name_slots_are_writable_and_gi_suspended_reads_false() {
        reset();
        let generator = value::fiber_generator_new(
            yields_join_parts as *const () as usize,
            "join_parts".to_string(),
            Vec::new(),
        )
        .expect("generator");
        let roots = crate::heap::root_values(&[generator]);
        assert_eq!(
            text(getattr(generator, b"__name__".as_ptr(), 8)),
            "join_parts"
        );
        assert_eq!(
            text(getattr(generator, b"__qualname__".as_ptr(), 12)),
            "join_parts"
        );
        // A started-but-not-resumed generator is not suspended either.
        assert_eq!(getattr(generator, b"gi_suspended".as_ptr(), 12), FALSE);

        // Assigning the name replaces the generator's own copy; the qualname
        // stays as the generator was born with it.
        assert_eq!(
            setattr(generator, b"__name__".as_ptr(), 8, string("renamed")),
            NONE
        );
        assert!(!crate::exc::pending());
        assert_eq!(text(getattr(generator, b"__name__".as_ptr(), 8)), "renamed");
        assert_eq!(
            text(getattr(generator, b"__qualname__".as_ptr(), 12)),
            "join_parts"
        );

        // Non-string assignments and deletion report the setter's TypeError.
        assert_eq!(setattr(generator, b"__name__".as_ptr(), 8, int(1)), NONE);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "__name__ must be set to a string object");
        crate::exc::clear();
        assert_eq!(delete_attr(generator, b"__name__".as_ptr(), 8), NONE);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        crate::exc::clear();

        // The introspection slots are read-only getsets.
        assert_eq!(setattr(generator, b"gi_running".as_ptr(), 10, int(1)), NONE);
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
        assert_eq!(
            message(),
            "attribute 'gi_running' of 'generator' objects is not writable"
        );
        crate::exc::clear();
        crate::heap::release_roots(roots);
    }

    #[test]
    fn replace_counts() {
        reset();
        let all = invoke(string("banana"), "replace", &[string("a"), string("o")]);
        assert_eq!(text(all), "bonono");
        let two = invoke(
            string("banana"),
            "replace",
            &[string("a"), string("o"), int(2)],
        );
        assert_eq!(text(two), "bonona");
        let none = invoke(
            string("banana"),
            "replace",
            &[string("a"), string("o"), int(0)],
        );
        assert_eq!(text(none), "banana");
        let negative = invoke(
            string("banana"),
            "replace",
            &[string("a"), string("o"), int(-3)],
        );
        assert_eq!(text(negative), "bonono");
        // Empty needle inserts between characters, like CPython.
        assert_eq!(
            text(invoke(string("abc"), "replace", &[string(""), string("-")])),
            "-a-b-c-"
        );

        invoke(string("x"), "replace", &[int(1), string("y")]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "replace() argument 1 must be str, not int");
    }

    #[test]
    fn find_and_count() {
        reset();
        let hay = string("banana");
        assert_eq!(invoke(hay, "find", &[string("na")]), int(2));
        assert_eq!(invoke(hay, "find", &[string("zz")]), int(-1));
        assert_eq!(invoke(hay, "find", &[string("")]), int(0));
        assert_eq!(invoke(hay, "count", &[string("na")]), int(2));
        assert_eq!(invoke(hay, "count", &[string("")]), int(7));

        // Character (not byte) index for non-ASCII text.
        assert_eq!(invoke(string("äöüx"), "find", &[string("x")]), int(3));
        assert_eq!(invoke(string("ää"), "count", &[string("ä")]), int(2));
    }

    #[test]
    fn count_bounds() {
        reset();
        let hay = string("banana");
        // `start`/`end` are character indices and clamp like slices.
        assert_eq!(invoke(hay, "count", &[string("na"), int(2)]), int(2));
        assert_eq!(
            invoke(hay, "count", &[string("na"), int(0), int(4)]),
            int(1)
        );
        assert_eq!(invoke(hay, "count", &[string("na"), int(-2)]), int(1));
        assert_eq!(invoke(hay, "count", &[string(""), int(2), int(4)]), int(3));
        // `start == end` is an empty slice, which holds exactly one empty
        // match; `start > end` holds none.
        assert_eq!(invoke(hay, "count", &[string(""), int(3), int(3)]), int(1));
        assert_eq!(invoke(hay, "count", &[string(""), int(4), int(2)]), int(0));
        // Out-of-range bounds clamp instead of raising.
        assert_eq!(invoke(hay, "count", &[string("a"), int(99)]), int(0));
        assert_eq!(
            invoke(hay, "count", &[string("a"), int(-99), int(99)]),
            int(3)
        );

        // Non-ASCII receivers count characters, not bytes.
        assert_eq!(
            invoke(string("äää"), "count", &[string("ä"), int(1), int(2)]),
            int(1)
        );

        crate::exc::clear();
        invoke(hay, "count", &[string("a"), string("x")]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "slice indices must be integers or None or have an __index__ method"
        );

        crate::exc::clear();
        // An explicit `None` bound means "omitted", as in CPython.
        assert_eq!(invoke(hay, "count", &[string("a"), int(0), NONE]), int(3));

        // `bytes.count` takes the same optional bounds.
        let data = value::bytes_new(b"banana".to_vec());
        let needle = value::bytes_new(b"na".to_vec());
        assert_eq!(invoke(data, "count", &[needle, int(0), int(4)]), int(1));
        assert_eq!(invoke(data, "count", &[needle, int(-2)]), int(1));
    }

    #[test]
    fn bytes_expandtabs_matches_cpython() {
        reset();
        let data = value::bytes_new(b"ab\tc\td\ne\rf".to_vec());
        assert_eq!(
            value::as_bytes(invoke(data, "expandtabs", &[int(4)])),
            Some(&b"ab  c   d\ne\rf"[..])
        );
        assert_eq!(
            value::as_bytes(invoke(data, "expandtabs", &[])),
            Some(&b"ab      c       d\ne\rf"[..])
        );
        // Non-positive sizes delete tabs, and 0x0b/0x0c do not reset columns.
        assert_eq!(
            value::as_bytes(invoke(data, "expandtabs", &[int(-1)])),
            Some(&b"abcd\ne\rf"[..])
        );
    }

    #[test]
    fn str_expandtabs_matches_cpython() {
        reset();
        // The default tab size is 8.
        assert_eq!(text(invoke(string("a\tb"), "expandtabs", &[])), "a       b");
        // A tab at the start of a line fills the whole tab stop.
        assert_eq!(text(invoke(string("\t"), "expandtabs", &[int(4)])), "    ");
        // Non-positive sizes delete tabs entirely.
        assert_eq!(text(invoke(string("\t"), "expandtabs", &[int(0)])), "");
        assert_eq!(text(invoke(string("a\tb"), "expandtabs", &[int(-1)])), "ab");
        assert_eq!(text(invoke(string("a\tb"), "expandtabs", &[int(1)])), "a b");
        assert_eq!(
            text(invoke(string("a\tb\tc"), "expandtabs", &[int(8)])),
            "a       b       c"
        );
        // LF and CR both reset the column.
        assert_eq!(
            text(invoke(string("a\n\tb"), "expandtabs", &[int(4)])),
            "a\n    b"
        );
        assert_eq!(
            text(invoke(string("a\r\tb"), "expandtabs", &[int(4)])),
            "a\r    b"
        );
        // Every Unicode scalar occupies one column.
        assert_eq!(
            text(invoke(string("ä\tb"), "expandtabs", &[int(4)])),
            "ä   b"
        );
        // No tabs: the string is unchanged.
        assert_eq!(text(invoke(string(""), "expandtabs", &[])), "");
        assert_eq!(text(invoke(string("abc"), "expandtabs", &[])), "abc");

        // `tabsize` is positional-or-keyword, like Argument Clinic's signature.
        let pairs = [string("tabsize"), int(4)];
        assert_eq!(
            text(call_kw(
                string("a\tb"),
                b"expandtabs".as_ptr(),
                10,
                0,
                std::ptr::null(),
                1,
                pairs.as_ptr(),
            )),
            "a   b"
        );

        // Wrong types and arity report the usual errors.
        invoke(string("a"), "expandtabs", &[string("4")]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "'str' object cannot be interpreted as an integer"
        );
        crate::exc::clear();
        invoke(string("a"), "expandtabs", &[int(4), int(4)]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        crate::exc::clear();
    }

    #[test]
    fn int_is_integer_and_round() {
        reset();
        assert_eq!(invoke(int(-1), "is_integer", &[]), TRUE);
        assert_eq!(invoke(int(0), "is_integer", &[]), TRUE);
        assert_eq!(invoke(TRUE, "is_integer", &[]), TRUE);
        assert!(!crate::exc::pending());

        let bound = getattr(int(4), b"is_integer".as_ptr(), 10);
        assert_eq!(crate::builtins::call(bound, 0, std::ptr::null()), TRUE);

        invoke(int(1), "is_integer", &[int(1)]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        crate::exc::clear();

        // `__round__` accepts `None`/omitted `ndigits` and rounds integers at
        // negative decimal places using CPython's half-to-even rule.
        assert_eq!(invoke(int(1), "__round__", &[NONE]), int(1));
        assert_eq!(invoke(int(1), "__round__", &[]), int(1));
        assert_eq!(invoke(int(5), "__round__", &[int(-1)]), int(0));
        let bound = getattr(int(1), b"__round__".as_ptr(), 9);
        assert_eq!(crate::builtins::call(bound, 1, [NONE].as_ptr()), int(1));
        // The `round` builtin shares the same integer semantics.
        assert_eq!(crate::builtins::round_value(int(5), int(-1)), int(0));
        assert!(!crate::exc::pending());
    }

    #[test]
    fn dict_copy_and_empty_update() {
        reset();
        let copy = invoke(dict(&[]), "copy", &[]);
        assert!(!crate::exc::pending());
        assert_eq!(rendered_list(copy), "{}");

        let d = dict(&[(string("a"), int(1))]);
        let copy = invoke(d, "copy", &[]);
        assert_eq!(rendered_list(copy), "{'a': 1}");
        assert_ne!(copy, d);
        // A shallow copy is independent of later mutations.
        invoke(copy, "update", &[dict(&[(string("b"), int(2))])]);
        assert_eq!(rendered_list(copy), "{'a': 1, 'b': 2}");
        assert_eq!(rendered_list(d), "{'a': 1}");

        // `update()` with no source and no keywords is a no-op.
        assert_eq!(invoke(d, "update", &[]), NONE);
        assert_eq!(rendered_list(d), "{'a': 1}");
        assert!(!crate::exc::pending());
    }

    fn bytes_parts(result: i64) -> Vec<Vec<u8>> {
        value::as_list(result)
            .expect("split returns a list")
            .iter()
            .map(|&item| {
                value::as_bytes(item)
                    .expect("split items are bytes")
                    .to_vec()
            })
            .collect()
    }

    /// `bytes.split`/`rsplit` default to ASCII whitespace, accept an optional
    /// `maxsplit`, and keep the unsplit remainder on the side the direction
    /// leaves untouched.
    #[test]
    fn bytes_split_and_rsplit_match_cpython() {
        reset();
        let data = value::bytes_new(b" a b c ".to_vec());
        assert_eq!(
            bytes_parts(invoke(data, "split", &[])),
            vec![b"a".to_vec(), b"b".to_vec(), b"c".to_vec()]
        );
        assert_eq!(
            bytes_parts(invoke(data, "split", &[NONE, int(1)])),
            vec![b"a".to_vec(), b"b c ".to_vec()]
        );
        assert_eq!(
            bytes_parts(invoke(data, "split", &[NONE, int(0)])),
            vec![b"a b c ".to_vec()]
        );
        assert_eq!(
            bytes_parts(invoke(data, "rsplit", &[NONE, int(1)])),
            vec![b" a b".to_vec(), b"c".to_vec()]
        );
        assert_eq!(
            bytes_parts(invoke(data, "rsplit", &[NONE, int(0)])),
            vec![b" a b c".to_vec()]
        );

        let commas = value::bytes_new(b"a,b,c".to_vec());
        let sep = value::bytes_new(b",".to_vec());
        assert_eq!(
            bytes_parts(invoke(commas, "split", &[sep, int(1)])),
            vec![b"a".to_vec(), b"b,c".to_vec()]
        );
        assert_eq!(
            bytes_parts(invoke(commas, "split", &[sep, int(0)])),
            vec![b"a,b,c".to_vec()]
        );
        assert_eq!(
            bytes_parts(invoke(commas, "rsplit", &[sep, int(1)])),
            vec![b"a,b".to_vec(), b"c".to_vec()]
        );
        assert_eq!(
            bytes_parts(invoke(commas, "rsplit", &[sep, int(0)])),
            vec![b"a,b,c".to_vec()]
        );

        // A repeated separator is consumed non-overlapping from the right.
        let aaa = value::bytes_new(b"aaa".to_vec());
        let aa = value::bytes_new(b"aa".to_vec());
        assert_eq!(
            bytes_parts(invoke(aaa, "rsplit", &[aa])),
            vec![b"a".to_vec(), b"".to_vec()]
        );
        assert_eq!(
            bytes_parts(invoke(value::bytes_new(Vec::new()), "rsplit", &[sep])),
            vec![b"".to_vec()]
        );

        crate::exc::clear();
        invoke(commas, "split", &[value::bytes_new(Vec::new())]);
        assert_eq!(error_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(message(), "empty separator");
    }

    /// `bytes.hex`/`bytearray.hex` follow CPython's separator rules: positive
    /// group sizes count from the right, negative ones from the left, and both
    /// arguments are validated even for empty data.
    #[test]
    fn bytes_hex_separators_match_cpython() {
        reset();
        let data = value::bytes_new(b"abcdef".to_vec());
        assert_eq!(text(invoke(data, "hex", &[])), "616263646566");
        assert_eq!(
            text(invoke(data, "hex", &[string("-")])),
            "61-62-63-64-65-66"
        );
        assert_eq!(
            text(invoke(data, "hex", &[string("-"), int(2)])),
            "6162-6364-6566"
        );
        assert_eq!(
            text(invoke(data, "hex", &[string("-"), int(-2)])),
            "6162-6364-6566"
        );
        // A remainder group sits at the far end the sign selects.
        let odd = value::bytes_new(b"abcde".to_vec());
        assert_eq!(
            text(invoke(odd, "hex", &[string("-"), int(2)])),
            "61-6263-6465"
        );
        assert_eq!(
            text(invoke(odd, "hex", &[string("-"), int(-2)])),
            "6162-6364-65"
        );
        // Group sizes of zero or at least the data length insert nothing.
        assert_eq!(
            text(invoke(data, "hex", &[string("-"), int(0)])),
            "616263646566"
        );
        assert_eq!(
            text(invoke(data, "hex", &[string("-"), int(6)])),
            "616263646566"
        );
        assert_eq!(
            text(invoke(data, "hex", &[string("-"), int(-99)])),
            "616263646566"
        );
        // Empty bytes produce an empty string, but the arguments still validate.
        let empty = value::bytes_new(Vec::new());
        assert_eq!(text(invoke(empty, "hex", &[string("-"), int(2)])), "");
        invoke(empty, "hex", &[string("::")]);
        assert_eq!(error_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(message(), "sep must be length 1.");
        crate::exc::clear();

        // Keywords bind both optional positional-or-keyword parameters.
        let pairs = [string("sep"), string("-"), string("bytes_per_sep"), int(2)];
        let keyword_result = call_kw(
            data,
            b"hex".as_ptr(),
            3,
            0,
            std::ptr::null(),
            2,
            pairs.as_ptr(),
        );
        assert_eq!(text(keyword_result), "6162-6364-6566");
        let sep_only = [string("sep"), string("-")];
        assert_eq!(
            text(call_kw(
                data,
                b"hex".as_ptr(),
                3,
                0,
                std::ptr::null(),
                1,
                sep_only.as_ptr(),
            )),
            "61-62-63-64-65-66"
        );

        // `sep` must be a one-character ASCII str or a one-byte ASCII bytes.
        invoke(data, "hex", &[value::bytes_new(b"--".to_vec())]);
        assert_eq!(error_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(message(), "sep must be length 1.");
        crate::exc::clear();
        invoke(data, "hex", &[string("é")]);
        assert_eq!(error_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(message(), "sep must be ASCII.");
        crate::exc::clear();
        invoke(data, "hex", &[value::bytes_new(b"\xff".to_vec())]);
        assert_eq!(error_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(message(), "sep must be ASCII.");
        crate::exc::clear();
        invoke(data, "hex", &[value::bytearray_new(b"-".to_vec())]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "sep must be str or bytes.");
        crate::exc::clear();
        // Explicit `None` is not the omitted default: CPython reports the
        // missing length protocol, not a "str or bytes" type error.
        invoke(data, "hex", &[NONE]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "object of type 'NoneType' has no len()");
        crate::exc::clear();

        // `bytes_per_sep` is a C int: floats and out-of-range integers report
        // the conversion errors.
        invoke(data, "hex", &[string("-"), value::float_new(2.0)]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "'float' object cannot be interpreted as an integer"
        );
        crate::exc::clear();
        invoke(data, "hex", &[string("-"), int(1 << 40)]);
        assert_eq!(error_tag(), crate::exc::OVERFLOW_ERROR as i64);
        assert_eq!(message(), "Python int too large to convert to C int");
        crate::exc::clear();
        invoke(data, "hex", &[string("-"), int(1), int(2)]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "hex() takes at most 2 arguments (3 given)");
        crate::exc::clear();

        // bytearray.hex shares the formatting and returns a str.
        let mutable = value::bytearray_new(b"abcde".to_vec());
        assert_eq!(
            text(invoke(mutable, "hex", &[string("-"), int(2)])),
            "61-6263-6465"
        );
    }

    #[test]
    fn remove_prefix_and_suffix() {
        reset();
        assert_eq!(
            text(invoke(
                string("filename.txt"),
                "removeprefix",
                &[string("file")]
            )),
            "name.txt"
        );
        // Only a real prefix is removed; otherwise the receiver is returned.
        assert_eq!(
            text(invoke(
                string("filename.txt"),
                "removeprefix",
                &[string("name")]
            )),
            "filename.txt"
        );
        // An empty affix matches, and identical affixes empty the string.
        assert_eq!(
            text(invoke(string("abc"), "removeprefix", &[string("")])),
            "abc"
        );
        assert_eq!(
            text(invoke(string("abc"), "removeprefix", &[string("abc")])),
            ""
        );
        // Multi-byte affixes never split a character.
        assert_eq!(
            text(invoke(string("äöü"), "removeprefix", &[string("ä")])),
            "öü"
        );

        assert_eq!(
            text(invoke(
                string("filename.txt"),
                "removesuffix",
                &[string(".txt")]
            )),
            "filename"
        );
        assert_eq!(
            text(invoke(
                string("filename.txt"),
                "removesuffix",
                &[string(".md")]
            )),
            "filename.txt"
        );
        assert_eq!(
            text(invoke(string("abc"), "removesuffix", &[string("")])),
            "abc"
        );
        assert_eq!(
            text(invoke(string("abc"), "removesuffix", &[string("abc")])),
            ""
        );

        invoke(string("abc"), "removeprefix", &[int(1)]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "removeprefix() argument 1 must be str, not int");

        crate::exc::clear();
        invoke(string("abc"), "removesuffix", &[string("c"), string("d")]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "str.removesuffix() takes exactly one argument (2 given)"
        );
    }

    #[test]
    fn affix_and_count_keywords() {
        reset();
        let prefix_pairs = [string("prefix"), string("abc")];
        assert_eq!(
            text(call_kw(
                string("abcd"),
                b"removeprefix".as_ptr(),
                12,
                0,
                std::ptr::null(),
                1,
                prefix_pairs.as_ptr(),
            )),
            "d"
        );
        let suffix_pairs = [string("suffix"), string("cd")];
        assert_eq!(
            text(call_kw(
                string("abcd"),
                b"removesuffix".as_ptr(),
                12,
                0,
                std::ptr::null(),
                1,
                suffix_pairs.as_ptr(),
            )),
            "ab"
        );
        // `count` binds `sub`, `start` and `end` by name.
        let count_pairs = [
            string("sub"),
            string("a"),
            string("start"),
            int(1),
            string("end"),
            int(3),
        ];
        assert_eq!(
            call_kw(
                string("banana"),
                b"count".as_ptr(),
                5,
                0,
                std::ptr::null(),
                3,
                count_pairs.as_ptr(),
            ),
            int(1)
        );
    }

    #[test]
    fn prefix_suffix_and_predicates() {
        reset();
        assert_eq!(invoke(string("hello"), "startswith", &[string("he")]), TRUE);
        assert_eq!(
            invoke(string("hello"), "startswith", &[string("lo")]),
            FALSE
        );
        assert_eq!(invoke(string("hello"), "endswith", &[string("lo")]), TRUE);
        assert_eq!(invoke(string("hello"), "endswith", &[string("he")]), FALSE);

        assert_eq!(invoke(string("123"), "isdigit", &[]), TRUE);
        assert_eq!(invoke(string("²"), "isdigit", &[]), TRUE);
        assert_eq!(invoke(string("abc"), "isalpha", &[]), TRUE);
        assert_eq!(invoke(string("a1"), "isalnum", &[]), TRUE);
        assert_eq!(invoke(string("a1!"), "isalnum", &[]), FALSE);
        assert_eq!(invoke(string(" \t"), "isspace", &[]), TRUE);
        // The empty string is false for every predicate.
        for method in ["isdigit", "isalpha", "isalnum", "isspace"] {
            assert_eq!(invoke(string(""), method, &[]), FALSE);
        }
    }

    #[test]
    fn zero_arg_string_predicate_fast_path_matches_dispatch() {
        reset();
        let methods = [
            "isdigit",
            "isalpha",
            "isalnum",
            "isspace",
            "isascii",
            "isdecimal",
            "isnumeric",
            "istitle",
            "isupper",
            "islower",
        ];
        let texts = [
            "",
            "abc",
            "ABC",
            "a1",
            "12",
            "1a",
            " ",
            "\t\n",
            "ÀÉ",
            "àé",
            "\u{0661}\u{0662}",
            "²",
            "Hello World",
            "Hello world",
            "HELLO",
            "hello",
            "ß",
            "ǅ",
            "Ⅷ",
        ];
        for method in methods {
            for text in texts {
                let obj = string(text);
                // `invoke` reaches `str_zero_arg_predicate`; `str_method` is
                // the full arm this fast path must reproduce exactly.
                let fast = invoke(obj, method, &[]);
                let full = super::str_method(obj, text.to_string(), method, &[]);
                assert_eq!(fast, full, "method={method} text={text:?}");
            }
        }
    }

    #[test]
    fn isascii_predicate() {
        reset();
        assert_eq!(invoke(string("hello"), "isascii", &[]), TRUE);
        assert_eq!(invoke(string("abc123!~ \t\r\n"), "isascii", &[]), TRUE);
        // DEL (U+007F) is still ASCII.
        assert_eq!(invoke(string("\u{7f}"), "isascii", &[]), TRUE);
        // Latin-1, general Unicode, and astral characters are not.
        assert_eq!(invoke(string("é"), "isascii", &[]), FALSE);
        assert_eq!(invoke(string("abcé"), "isascii", &[]), FALSE);
        assert_eq!(invoke(string("αβγ"), "isascii", &[]), FALSE);
        assert_eq!(invoke(string("😀"), "isascii", &[]), FALSE);
        // The empty string is ASCII.
        assert_eq!(invoke(string(""), "isascii", &[]), TRUE);
    }

    #[test]
    fn upper_lower_predicates() {
        reset();
        assert_eq!(invoke(string("EDOM"), "isupper", &[]), TRUE);
        assert_eq!(invoke(string("EPERM2"), "isupper", &[]), TRUE);
        assert_eq!(invoke(string("ÄÖÜ"), "isupper", &[]), TRUE);
        assert_eq!(invoke(string("Error"), "isupper", &[]), FALSE);
        assert_eq!(invoke(string("123"), "isupper", &[]), FALSE);
        assert_eq!(invoke(string("__dict__"), "isupper", &[]), FALSE);
        assert_eq!(invoke(string(""), "isupper", &[]), FALSE);

        assert_eq!(invoke(string("errorcode"), "islower", &[]), TRUE);
        assert_eq!(invoke(string("abc2!"), "islower", &[]), TRUE);
        assert_eq!(invoke(string("αβγ"), "islower", &[]), TRUE);
        assert_eq!(invoke(string("aBc"), "islower", &[]), FALSE);
        assert_eq!(invoke(string("123"), "islower", &[]), FALSE);
        assert_eq!(invoke(string(""), "islower", &[]), FALSE);
        assert!(!crate::exc::pending());
    }

    #[test]
    fn title_capitalize_and_swapcase() {
        reset();
        let text = |value: i64| value::as_str(value).unwrap_or("").to_string();
        assert_eq!(
            text(invoke(string("hello world"), "title", &[])),
            "Hello World"
        );
        assert_eq!(
            text(invoke(string("HELLO_world"), "title", &[])),
            "Hello_World"
        );
        assert_eq!(
            text(invoke(string("hELLO wORLD"), "capitalize", &[])),
            "Hello world"
        );
        assert_eq!(
            text(invoke(string("Hello World"), "swapcase", &[])),
            "hELLO wORLD"
        );
        assert!(!crate::exc::pending());
    }

    #[test]
    fn list_append_extend_insert() {
        reset();
        let xs = list(&[int(1), int(2)]);
        invoke(xs, "append", &[int(3)]);
        assert_eq!(items(xs), vec![int(1), int(2), int(3)]);

        invoke(xs, "extend", &[list(&[int(4), int(5)])]);
        assert_eq!(items(xs), vec![int(1), int(2), int(3), int(4), int(5)]);

        // Self-extend sees the original contents only.
        let ys = list(&[int(1), int(2)]);
        invoke(ys, "extend", &[ys]);
        assert_eq!(items(ys), vec![int(1), int(2), int(1), int(2)]);

        invoke(xs, "insert", &[int(0), int(0)]);
        assert_eq!(items(xs)[0], int(0));
        // Negative and oversized indices clamp.
        invoke(xs, "insert", &[int(-100), int(9)]);
        assert_eq!(items(xs)[0], int(9));
        invoke(xs, "insert", &[int(100), int(7)]);
        assert_eq!(*items(xs).last().unwrap(), int(7));
        invoke(xs, "insert", &[int(-1), int(8)]);
        assert_eq!(items(xs)[items(xs).len() - 2], int(8));
    }

    #[test]
    fn list_subclass_instances_keep_attributes_and_native_methods() {
        reset();
        // `class L(list): pass`
        let native_list = value::native_class("list");
        let subclass = value::class_new("L".to_string(), native_list, Vec::new());
        let instance = value::instance_new(subclass);
        value::instance_set_container_payload(instance, list(&[int(1), int(2)]));
        assert_eq!(crate::builtins::isinstance(instance, native_list), TRUE);
        assert_eq!(value::type_class(instance), subclass);
        assert_eq!(crate::builtins::len(instance), int(2));

        // Plain instance attributes live beside the container payload.
        assert_eq!(setattr(instance, b"x".as_ptr(), 1, int(5)), NONE);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(getattr(instance, b"x".as_ptr(), 1), int(5));
        assert_eq!(value::instance_attr(instance, "x"), Some(int(5)));
        let namespace = getattr(instance, b"__dict__".as_ptr(), 8);
        assert!(!crate::exc::pending(), "{}", message());
        let namespace_pairs = value::as_dict(namespace)
            .map(|pairs| pairs.to_vec())
            .expect("instance namespace");
        assert_eq!(namespace_pairs.len(), 1);
        assert_eq!(value::as_str(namespace_pairs[0].0), Some("x"));
        assert_eq!(namespace_pairs[0].1, int(5));

        // A bound list method mutates the payload and keeps the instance as
        // its receiver.
        let append = getattr(instance, b"append".as_ptr(), 6);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(getattr(append, b"__self__".as_ptr(), 8), instance);
        let appended = [int(3)];
        assert_eq!(crate::builtins::call(append, 1, appended.as_ptr()), NONE);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(items(instance), vec![int(1), int(2), int(3)]);

        let extend = getattr(instance, b"extend".as_ptr(), 6);
        let extension = [list(&[int(4), int(5)])];
        assert_eq!(crate::builtins::call(extend, 1, extension.as_ptr()), NONE);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(
            items(instance),
            vec![int(1), int(2), int(3), int(4), int(5)]
        );

        let setitem = getattr(instance, b"__setitem__".as_ptr(), 11);
        assert!(!crate::exc::pending(), "{}", message());
        let item_args = [int(0), int(9)];
        assert_eq!(crate::builtins::call(setitem, 2, item_args.as_ptr()), NONE);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(items(instance)[0], int(9));

        // The unbound type spelling takes the instance as its first argument.
        let list_builtin = value::builtin_function_new(hydro_ir::Builtin::List);
        let unbound_append = getattr(list_builtin, b"append".as_ptr(), 6);
        assert!(!crate::exc::pending(), "{}", message());
        let unbound_args = [instance, int(6)];
        assert_eq!(
            crate::builtins::call(unbound_append, 2, unbound_args.as_ptr()),
            NONE
        );
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(*items(instance).last().unwrap(), int(6));

        let unbound_setitem = getattr(list_builtin, b"__setitem__".as_ptr(), 11);
        assert!(!crate::exc::pending(), "{}", message());
        let unbound_item_args = [instance, int(1), int(8)];
        assert_eq!(
            crate::builtins::call(unbound_setitem, 3, unbound_item_args.as_ptr()),
            NONE
        );
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(items(instance)[1], int(8));

        let unbound_extend = getattr(list_builtin, b"extend".as_ptr(), 6);
        assert!(!crate::exc::pending(), "{}", message());
        let unbound_extension = [instance, list(&[int(10)])];
        assert_eq!(
            crate::builtins::call(unbound_extend, 2, unbound_extension.as_ptr()),
            NONE
        );
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(*items(instance).last().unwrap(), int(10));

        // The inherited `copy` slot copies the payload instead of recursing
        // back into the subclass instance.
        let copy = invoke(instance, "copy", &[]);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(items(copy), items(instance));
        assert_eq!(value::type_class(copy), native_list);
    }

    #[test]
    fn list_remove_pop_and_errors() {
        reset();
        let xs = list(&[int(1), int(2), int(3)]);
        invoke(xs, "remove", &[int(2)]);
        assert_eq!(items(xs), vec![int(1), int(3)]);

        invoke(xs, "remove", &[int(42)]);
        assert_eq!(error_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(message(), "list.remove(x): x not in list");

        crate::exc::clear();
        assert_eq!(invoke(xs, "pop", &[]), int(3));
        assert_eq!(items(xs), vec![int(1)]);
        let ys = list(&[int(1), int(2), int(3)]);
        assert_eq!(invoke(ys, "pop", &[int(-1)]), int(3));
        assert_eq!(invoke(ys, "pop", &[int(0)]), int(1));

        crate::exc::clear();
        invoke(list(&[]), "pop", &[]);
        assert_eq!(error_tag(), crate::exc::INDEX_ERROR as i64);
        assert_eq!(message(), "pop from empty list");

        crate::exc::clear();
        invoke(list(&[int(1)]), "pop", &[int(5)]);
        assert_eq!(error_tag(), crate::exc::INDEX_ERROR as i64);
        assert_eq!(message(), "pop index out of range");
    }

    #[test]
    fn list_clear_reverse_copy_count_index() {
        reset();
        let xs = list(&[int(4), int(3), int(1), int(0)]);
        invoke(xs, "reverse", &[]);
        assert_eq!(items(xs), vec![int(0), int(1), int(3), int(4)]);
        assert_eq!(invoke(xs, "count", &[int(1)]), int(1));
        assert_eq!(invoke(xs, "count", &[int(9)]), int(0));
        assert_eq!(invoke(xs, "index", &[int(3)]), int(2));

        let copy = invoke(xs, "copy", &[]);
        assert_eq!(items(copy), items(xs));
        invoke(copy, "append", &[int(99)]);
        assert_ne!(items(copy), items(xs));

        invoke(xs, "clear", &[]);
        assert_eq!(items(xs), Vec::<i64>::new());

        reset();
        invoke(list(&[int(1)]), "index", &[string("x")]);
        assert_eq!(error_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(message(), "'x' is not in list");
    }

    #[test]
    fn startswith_endswith_accept_tuples_and_bounds() {
        reset();
        let prefixes = tuple(&[string("he"), string("hi")]);
        assert_eq!(invoke(string("hello"), "startswith", &[prefixes]), TRUE);
        assert_eq!(
            invoke(
                string("hello"),
                "startswith",
                &[tuple(&[string("x"), string("y")])]
            ),
            FALSE
        );
        // The empty tuple never matches, not even the empty prefix.
        assert_eq!(invoke(string("hello"), "startswith", &[tuple(&[])]), FALSE);
        assert_eq!(invoke(string("hello"), "endswith", &[prefixes]), FALSE);
        assert_eq!(
            invoke(
                string("hello"),
                "endswith",
                &[tuple(&[string("lo"), string("x")])]
            ),
            TRUE
        );
        // `start`/`end` select a character slice, with slice-index semantics.
        assert_eq!(
            invoke(
                string("hello"),
                "startswith",
                &[string("ell"), int(1), int(4)]
            ),
            TRUE
        );
        assert_eq!(
            invoke(
                string("hello"),
                "startswith",
                &[string("ell"), int(1), int(3)]
            ),
            FALSE
        );
        assert_eq!(
            invoke(string("hello"), "startswith", &[string(""), int(2), int(2)]),
            TRUE
        );
        // `start > end` selects nothing, even for the empty prefix.
        assert_eq!(
            invoke(string("hello"), "startswith", &[string(""), int(4), int(2)]),
            FALSE
        );

        // A tuple element of the wrong type raises CPython's TypeError.
        crate::exc::clear();
        invoke(
            string("hello"),
            "startswith",
            &[tuple(&[string("he"), int(1)])],
        );
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "tuple for startswith must only contain str, not int"
        );
        crate::exc::clear();
        invoke(string("hello"), "startswith", &[int(1)]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);

        // bytes follows the same rules.
        let data = value::bytes_new(b"hello".to_vec());
        let bytes_prefixes = tuple(&[
            value::bytes_new(b"he".to_vec()),
            value::bytes_new(b"hi".to_vec()),
        ]);
        assert_eq!(invoke(data, "startswith", &[bytes_prefixes]), TRUE);
        assert_eq!(
            invoke(
                data,
                "endswith",
                &[tuple(&[value::bytes_new(b"lo".to_vec())])]
            ),
            TRUE
        );
        assert_eq!(
            invoke(
                data,
                "startswith",
                &[value::bytes_new(b"ell".to_vec()), int(1), int(4)]
            ),
            TRUE
        );
        crate::exc::clear();
        invoke(
            data,
            "startswith",
            &[tuple(&[value::bytes_new(b"he".to_vec()), int(1)])],
        );
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "tuple for startswith must only contain bytes, not int"
        );
    }

    #[test]
    fn str_index_and_rindex_raise_on_missing_substring() {
        reset();
        assert_eq!(invoke(string("banana"), "index", &[string("na")]), int(2));
        assert_eq!(
            invoke(string("banana"), "index", &[string("na"), int(3)]),
            int(4)
        );
        assert_eq!(invoke(string("banana"), "rindex", &[string("na")]), int(4));
        assert_eq!(
            invoke(string("banana"), "rindex", &[string("na"), int(0), int(4)]),
            int(2)
        );

        crate::exc::clear();
        assert_eq!(invoke(string("banana"), "index", &[string("zz")]), NONE);
        assert_eq!(error_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(message(), "substring not found");
        crate::exc::clear();
        assert_eq!(
            invoke(string("banana"), "rindex", &[string("na"), int(0), int(2)]),
            NONE
        );
        assert_eq!(error_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(message(), "substring not found");
        // `find`/`rfind` still return -1 and never raise.
        crate::exc::clear();
        assert_eq!(invoke(string("banana"), "find", &[string("zz")]), int(-1));
        assert_eq!(invoke(string("banana"), "rfind", &[string("zz")]), int(-1));
        assert!(!crate::exc::pending());
    }

    #[test]
    fn set_and_dict_contains_are_callable_methods() {
        reset();
        let items = set(&[int(1), int(2)]);
        assert_eq!(invoke(items, "__contains__", &[int(2)]), TRUE);
        assert_eq!(invoke(items, "__contains__", &[int(3)]), FALSE);
        assert_eq!(invoke(items, "__len__", &[]), int(2));

        let mapping = dict(&[(string("a"), int(1))]);
        assert_eq!(invoke(mapping, "__contains__", &[string("a")]), TRUE);
        assert_eq!(invoke(mapping, "__contains__", &[string("b")]), FALSE);
    }

    #[test]
    fn dict_get_keys_values_and_pop() {
        reset();
        let d = dict(&[(string("a"), int(1)), (string("b"), int(2))]);
        assert_eq!(invoke(d, "get", &[string("a")]), int(1));
        assert_eq!(invoke(d, "get", &[string("z")]), NONE);
        assert_eq!(invoke(d, "get", &[string("z"), int(0)]), int(0));
        // Lookups must not mutate, and the views report their own type.
        let keys = invoke(d, "keys", &[]);
        let values = invoke(d, "values", &[]);
        assert_eq!(value::type_name(keys), "dict_keys");
        assert_eq!(value::type_name(values), "dict_values");
        assert_eq!(rendered_list(keys), "dict_keys(['a', 'b'])");
        assert_eq!(rendered_list(values), "dict_values([1, 2])");

        assert_eq!(invoke(d, "pop", &[string("a")]), int(1));
        assert_eq!(rendered_list(d), "{'b': 2}");
        assert_eq!(invoke(d, "pop", &[string("z"), int(-1)]), int(-1));

        crate::exc::clear();
        invoke(d, "pop", &[string("z")]);
        assert_eq!(error_tag(), crate::exc::KEY_ERROR as i64);
        assert_eq!(message(), "'z'");

        crate::exc::clear();
        // The view is live: it observes dict mutations and is not a list.
        invoke(d, "__setitem__", &[string("c"), int(3)]);
        assert_eq!(rendered_list(keys), "dict_keys(['b', 'c'])");
        assert_eq!(rendered_list(values), "dict_values([2, 3])");
        invoke(keys, "append", &[string("z")]);
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
        crate::exc::clear();
        // Membership and length go through the view.
        assert_eq!(invoke(keys, "__contains__", &[string("b")]), TRUE);
        assert_eq!(invoke(keys, "__len__", &[]), int(2));
        assert!(!crate::exc::pending());
    }

    #[test]
    fn dict_items_view_is_live_and_yields_tuples() {
        reset();
        let d = dict(&[(string("a"), int(1)), (string("b"), int(2))]);
        let pairs = invoke(d, "items", &[]);
        assert_eq!(value::type_name(pairs), "dict_items");
        assert_eq!(rendered_list(pairs), "dict_items([('a', 1), ('b', 2)])");
        // Iteration materialises fresh two-element tuples in insertion order.
        let entries = items(crate::builtins::list_from(pairs));
        assert_eq!(entries.len(), 2);
        assert_eq!(value::to_string(entries[0]), "('a', 1)");
        assert_eq!(value::type_name(entries[0]), "tuple");
        // Deleting a key is visible through the live view.
        invoke(d, "pop", &[string("a")]);
        assert_eq!(rendered_list(pairs), "dict_items([('b', 2)])");
        assert!(!crate::exc::pending());
    }

    #[test]
    fn tuple_count_and_index() {
        reset();
        let t = tuple(&[int(1), int(2), int(1)]);
        assert_eq!(invoke(t, "count", &[int(1)]), int(2));
        assert_eq!(invoke(t, "count", &[int(9)]), int(0));
        assert_eq!(invoke(t, "index", &[int(2)]), int(1));
        assert_eq!(invoke(t, "index", &[int(1)]), int(0));
        assert!(!crate::exc::pending());

        invoke(t, "index", &[int(9)]);
        assert_eq!(error_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(message(), "tuple.index(x): x not in tuple");

        crate::exc::clear();
        invoke(t, "count", &[]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "tuple.count() takes exactly one argument (0 given)"
        );

        crate::exc::clear();
        invoke(t, "append", &[int(1)]);
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
        assert_eq!(message(), "'tuple' object has no attribute 'append'");
    }

    #[test]
    fn dict_update_and_clear() {
        reset();
        let d = dict(&[(string("a"), int(1))]);
        invoke(
            d,
            "update",
            &[dict(&[(string("b"), int(2)), (string("a"), int(3))])],
        );
        // Existing key keeps its position, value is overwritten.
        assert_eq!(rendered_list(d), "{'a': 3, 'b': 2}");

        let self_update = dict(&[(string("x"), int(1)), (string("y"), int(2))]);
        invoke(self_update, "update", &[self_update]);
        assert_eq!(rendered_list(self_update), "{'x': 1, 'y': 2}");

        invoke(d, "clear", &[]);
        assert_eq!(rendered_list(d), "{}");
    }

    #[test]
    fn dict_update_accepts_an_iterable_of_pairs() {
        reset();
        let d = dict(&[(string("a"), int(1))]);
        // A list of pairs behaves like a mapping: existing keys keep their
        // position and take the new value, new keys append.
        invoke(
            d,
            "update",
            &[list(&[
                tuple(&[string("b"), int(2)]),
                tuple(&[string("a"), int(3)]),
            ])],
        );
        assert_eq!(rendered_list(d), "{'a': 3, 'b': 2}");
        assert!(!crate::exc::pending());

        // Pairs nested in a tuple iterable are accepted too.
        invoke(d, "update", &[tuple(&[tuple(&[string("c"), int(4)])])]);
        assert_eq!(rendered_list(d), "{'a': 3, 'b': 2, 'c': 4}");

        reset();
        invoke(dict(&[]), "update", &[list(&[int(1)])]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "cannot convert dictionary update sequence element #0 to a sequence"
        );

        reset();
        invoke(
            dict(&[]),
            "update",
            &[list(&[tuple(&[int(1), int(2), int(3)])])],
        );
        assert_eq!(error_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(
            message(),
            "dictionary update sequence element #0 has length 3; 2 is required"
        );

        reset();
        invoke(dict(&[]), "update", &[list(&[tuple(&[list(&[]), int(1)])])]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "cannot use 'list' as a dict key (unhashable type: 'list')"
        );

        reset();
        invoke(dict(&[]), "update", &[int(1)]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "'int' object is not iterable");
    }

    #[test]
    fn dict_unhashable_keys_are_rejected() {
        reset();
        invoke(dict(&[]), "get", &[list(&[])]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "cannot use 'list' as a dict key (unhashable type: 'list')"
        );

        reset();
        invoke(dict(&[]), "pop", &[dict(&[])]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "cannot use 'dict' as a dict key (unhashable type: 'dict')"
        );
    }

    #[test]
    fn method_keyword_binder_reports_positional_only_arguments() {
        reset();
        // `class C: def f(self, a, /, b): ...`
        let function = value::native_function_new("test", "f", usize::MAX);
        value::function_set_signature(
            function,
            vec![
                value::ParamMeta {
                    name: "self".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
                value::ParamMeta {
                    name: "a".to_string(),
                    kind: ParamKind::PosOnly,
                    default: None,
                },
                value::ParamMeta {
                    name: "b".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
            ],
        );
        // The binder runs before the entry is invoked; a real full entry
        // routes the keyword call through it (it receives the bound slots).
        value::function_set_full_entry(function, first_argument as *const () as usize);
        let class = value::class_new_full(
            "C".to_string(),
            NONE,
            vec![("f".to_string(), function, MethodKind::Normal)],
            Vec::new(),
        );
        let instance = value::instance_new(class);

        // `c.f(1, a=2)` names the positional-only `a`: CPython collects the
        // names and reports them with the method's qualified spelling.
        let pairs = [string("a"), int(2)];
        let arg = int(1);
        let result = call_kw(
            instance,
            b"f".as_ptr(),
            1,
            1,
            &arg as *const i64,
            1,
            pairs.as_ptr(),
        );
        assert_eq!(result, NONE);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "C.f() got some positional-only arguments passed as keyword arguments: 'a'"
        );

        // A normal positional-or-keyword parameter still binds.
        crate::exc::clear();
        let pairs = [string("b"), int(3)];
        let result = call_kw(
            instance,
            b"f".as_ptr(),
            1,
            1,
            &arg as *const i64,
            1,
            pairs.as_ptr(),
        );
        assert_eq!(result, instance);
        assert!(!crate::exc::pending(), "{}", message());
    }

    #[test]
    fn descriptor_objects_expose_the_wrapped_function() {
        reset();
        // `@staticmethod def tricky(...)` leaves a descriptor object at module
        // scope; CPython exposes the function through `__func__` and
        // `__wrapped__`, and `test_dis` reads `tricky.__func__.__code__`.
        let target = value::function_new(
            first_argument as *const () as usize,
            1,
            "tricky".to_string(),
        );
        value::function_set_signature(
            target,
            vec![value::ParamMeta {
                name: "x".to_string(),
                kind: ParamKind::Positional,
                default: None,
            }],
        );
        value::function_set_full_entry(target, first_argument as *const () as usize);
        for descriptor in [
            value::staticmethod_new(target),
            value::classmethod_new(target),
        ] {
            assert_eq!(getattr(descriptor, b"__func__".as_ptr(), 8), target);
            assert_eq!(getattr(descriptor, b"__wrapped__".as_ptr(), 11), target);
            assert!(!crate::exc::pending(), "{}", message());
        }

        // The wrapped function keeps its signature-derived code metadata.
        let code = getattr(target, b"__code__".as_ptr(), 8);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(
            value::as_integer(getattr(code, b"co_argcount".as_ptr(), 11)),
            Some(1)
        );
        assert!(!crate::exc::pending(), "{}", message());
    }

    #[test]
    fn method_keyword_binder_rejects_duplicate_and_unknown_names() {
        reset();
        // `class C: def f(self, a, b, /, c, *, d, e): ...`
        let function = value::function_new(keyword_six as *const () as usize, 6, "f".to_string());
        value::function_set_signature(
            function,
            vec![
                value::ParamMeta {
                    name: "self".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
                value::ParamMeta {
                    name: "a".to_string(),
                    kind: ParamKind::PosOnly,
                    default: None,
                },
                value::ParamMeta {
                    name: "b".to_string(),
                    kind: ParamKind::PosOnly,
                    default: None,
                },
                value::ParamMeta {
                    name: "c".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
                value::ParamMeta {
                    name: "d".to_string(),
                    kind: ParamKind::KwOnly,
                    default: None,
                },
                value::ParamMeta {
                    name: "e".to_string(),
                    kind: ParamKind::KwOnly,
                    default: None,
                },
            ],
        );
        value::function_set_full_entry(function, keyword_six as *const () as usize);
        let class = value::class_new_full(
            "C".to_string(),
            NONE,
            vec![("f".to_string(), function, MethodKind::Normal)],
            Vec::new(),
        );
        let instance = value::instance_new(class);
        let args = [int(1), int(2), int(3)];

        // A keyword naming a positional-only parameter reports the collected
        // conflict, even when the positional slot already holds a value.
        let pairs = [string("a"), int(9)];
        let result = call_kw(
            instance,
            b"f".as_ptr(),
            1,
            args.len(),
            args.as_ptr(),
            1,
            pairs.as_ptr(),
        );
        assert_eq!(result, NONE);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "C.f() got some positional-only arguments passed as keyword arguments: 'a'"
        );

        // A positional-or-keyword parameter supplied both ways is a duplicate.
        crate::exc::clear();
        let pairs = [string("c"), int(4)];
        let result = call_kw(
            instance,
            b"f".as_ptr(),
            1,
            args.len(),
            args.as_ptr(),
            1,
            pairs.as_ptr(),
        );
        assert_eq!(result, NONE);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "C.f() got multiple values for argument 'c'");

        // An unknown keyword without a `**kwargs` slot is rejected.
        crate::exc::clear();
        let pairs = [string("z"), int(0)];
        let result = call_kw(
            instance,
            b"f".as_ptr(),
            1,
            args.len(),
            args.as_ptr(),
            1,
            pairs.as_ptr(),
        );
        assert_eq!(result, NONE);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "C.f() got an unexpected keyword argument 'z'");
    }

    #[test]
    fn method_keyword_binder_forwards_positional_only_names_to_kwargs() {
        reset();
        // `class C: def g(self, a, /, b=None, **kwargs): ...` — a keyword
        // naming the positional-only `a` goes into `**kwargs` like CPython,
        // instead of reporting the positional-only conflict.
        let function = value::function_new(keyword_quad as *const () as usize, 4, "g".to_string());
        value::function_set_signature(
            function,
            vec![
                value::ParamMeta {
                    name: "self".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
                value::ParamMeta {
                    name: "a".to_string(),
                    kind: ParamKind::PosOnly,
                    default: None,
                },
                value::ParamMeta {
                    name: "b".to_string(),
                    kind: ParamKind::Positional,
                    default: Some(NONE),
                },
                value::ParamMeta {
                    name: "kwargs".to_string(),
                    kind: ParamKind::KwArg,
                    default: None,
                },
            ],
        );
        value::function_set_full_entry(function, keyword_quad as *const () as usize);
        let class = value::class_new_full(
            "C".to_string(),
            NONE,
            vec![("g".to_string(), function, MethodKind::Normal)],
            Vec::new(),
        );
        let instance = value::instance_new(class);
        let arg = int(1);
        let pairs = [string("a"), int(2)];
        let result = call_kw(
            instance,
            b"g".as_ptr(),
            1,
            1,
            &arg as *const i64,
            1,
            pairs.as_ptr(),
        );
        assert!(!crate::exc::pending(), "{}", message());
        let slots = value::as_tuple(result).expect("tuple result");
        assert_eq!(slots[0], instance);
        assert_eq!(slots[1], int(1));
        assert_eq!(slots[2], NONE);
        assert_eq!(value::to_string(slots[3]), "{'a': 2}");
    }

    #[test]
    fn list_subclass_method_override_binds_keywords() {
        reset();
        // `class S(list): def a(self, x, **kwargs): ...` — the instance owns a
        // native list payload, so the native list branch used to claim the
        // call and reject `colorize`; the user method's `**kwargs` must bind.
        let function =
            value::function_new(keyword_triple as *const () as usize, 3, "a".to_string());
        value::function_set_signature(
            function,
            vec![
                value::ParamMeta {
                    name: "self".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
                value::ParamMeta {
                    name: "x".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
                value::ParamMeta {
                    name: "kwargs".to_string(),
                    kind: ParamKind::KwArg,
                    default: None,
                },
            ],
        );
        value::function_set_full_entry(function, keyword_triple as *const () as usize);
        let class = value::class_new_full(
            "S".to_string(),
            value::native_class("list"),
            vec![("a".to_string(), function, MethodKind::Normal)],
            Vec::new(),
        );
        let instance = value::instance_new(class);
        value::instance_set_container_payload(instance, list(&[int(1)]));
        let arg = int(1);
        let pairs = [string("colorize"), FALSE];
        let result = call_kw(
            instance,
            b"a".as_ptr(),
            1,
            1,
            &arg as *const i64,
            1,
            pairs.as_ptr(),
        );
        assert!(!crate::exc::pending(), "{}", message());
        let slots = value::as_tuple(result).expect("tuple result");
        assert_eq!(slots[0], instance);
        assert_eq!(slots[1], int(1));
        assert_eq!(value::to_string(slots[2]), "{'colorize': False}");
    }

    #[test]
    fn list_subclass_inherits_native_sort_keywords() {
        reset();
        // `class L(list): pass; L([1, 3, 2]).sort(reverse=True)` keeps the
        // native keyword surface: only a user override takes precedence.
        let class = value::class_new_full(
            "L".to_string(),
            value::native_class("list"),
            Vec::new(),
            Vec::new(),
        );
        let instance = value::instance_new(class);
        value::instance_set_container_payload(instance, list(&[int(1), int(3), int(2)]));
        let pairs = [string("reverse"), TRUE];
        call_kw(
            instance,
            b"sort".as_ptr(),
            4,
            0,
            std::ptr::null(),
            1,
            pairs.as_ptr(),
        );
        assert!(!crate::exc::pending(), "{}", message());
        let sorted = value::as_list(instance).expect("list payload").to_vec();
        assert_eq!(sorted, vec![int(3), int(2), int(1)]);
    }

    #[test]
    fn str_subclass_method_override_binds_keywords() {
        reset();
        // `class S(str): def format(self, **kwargs): ...` — the scalar payload
        // answers `value::as_str`, so the native `str.format` branch would
        // otherwise swallow the call instead of binding the user method.
        let function =
            value::function_new(keyword_pair as *const () as usize, 2, "format".to_string());
        value::function_set_signature(
            function,
            vec![
                value::ParamMeta {
                    name: "self".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
                value::ParamMeta {
                    name: "kwargs".to_string(),
                    kind: ParamKind::KwArg,
                    default: None,
                },
            ],
        );
        value::function_set_full_entry(function, keyword_pair as *const () as usize);
        let class = value::class_new_full(
            "S".to_string(),
            value::native_class("str"),
            vec![("format".to_string(), function, MethodKind::Normal)],
            Vec::new(),
        );
        let instance = value::instance_new(class);
        value::instance_set_scalar_payload(instance, string("x"));
        let pairs = [string("colorize"), FALSE];
        let result = call_kw(
            instance,
            b"format".as_ptr(),
            6,
            0,
            std::ptr::null(),
            1,
            pairs.as_ptr(),
        );
        assert!(!crate::exc::pending(), "{}", message());
        let slots = value::as_tuple(result).expect("tuple result");
        assert_eq!(slots[0], instance);
        assert_eq!(value::to_string(slots[1]), "{'colorize': False}");
    }

    #[test]
    fn instance_attribute_class_constructor_binds_keywords() {
        reset();
        // `class Outer: class Dummy: def __init__(self, value=None): ...`
        // reached through `self.Dummy(value=...)`: the attribute holds the
        // class value, so the call must bind the keywords on the nested
        // class's `__init__` instead of reporting an unknown name.
        let init = value::function_new(
            keyword_pair as *const () as usize,
            2,
            "__init__".to_string(),
        );
        value::function_set_signature(
            init,
            vec![
                value::ParamMeta {
                    name: "self".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
                value::ParamMeta {
                    name: "value".to_string(),
                    kind: ParamKind::Positional,
                    default: Some(NONE),
                },
            ],
        );
        value::function_set_full_entry(init, keyword_pair as *const () as usize);
        let inner = value::class_new_full(
            "Dummy".to_string(),
            NONE,
            vec![("__init__".to_string(), init, MethodKind::Normal)],
            Vec::new(),
        );
        let outer = value::class_new_full(
            "Outer".to_string(),
            NONE,
            Vec::new(),
            vec![("Dummy".to_string(), inner)],
        );
        let instance = value::instance_new(outer);
        let pairs = [string("value"), int(7)];
        let result = call_kw(
            instance,
            b"Dummy".as_ptr(),
            5,
            0,
            std::ptr::null(),
            1,
            pairs.as_ptr(),
        );
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(value::instance_class_value(result), Some(inner));
    }

    #[test]
    fn native_container_subclass_attributes_bind_descriptors() {
        reset();
        // `class D(dict): pr = property(lambda self: self); plain = 7`
        let getter = value::function_new(first_argument as *const () as usize, 1, "pr".to_string());
        let base = value::dict_class();
        let derived = value::class_new_full(
            "D".to_string(),
            base,
            Vec::new(),
            vec![
                ("pr".to_string(), value::property_new(getter, NONE, NONE)),
                ("plain".to_string(), int(7)),
            ],
        );
        let instance = value::instance_new(derived);

        // The property binds to the instance (the getter returns `self`)
        // instead of exposing the descriptor object through the container
        // subclass fast path; plain class attributes are returned unchanged.
        assert_eq!(getattr(instance, b"pr".as_ptr(), 2), instance);
        assert_eq!(getattr(instance, b"plain".as_ptr(), 5), int(7));
        assert!(!crate::exc::pending(), "{}", message());
    }

    #[test]
    fn user_dict_subclasses_own_real_mapping_storage() {
        reset();
        // `class D(dict): pass`
        let base = value::dict_class();
        let derived = value::class_new_full("D".to_string(), base, Vec::new(), Vec::new());
        let instance = value::instance_new(derived);

        // `d['a'] = 1` and `d['a']` need no override: the native slots run.
        assert_eq!(
            container::subscript_set(instance, string("a"), int(1)),
            NONE
        );
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(container::subscript(instance, string("a")), int(1));
        assert_eq!(crate::builtins::len(instance), int(1));
        assert_eq!(invoke(instance, "__contains__", &[string("a")]), TRUE);
        assert_eq!(invoke(instance, "get", &[string("z")]), NONE);
        assert_eq!(invoke(instance, "get", &[string("z"), int(5)]), int(5));
        assert_eq!(
            invoke(instance, "setdefault", &[string("b"), int(2)]),
            int(2)
        );
        assert_eq!(crate::builtins::len(instance), int(2));
        assert_eq!(invoke(instance, "pop", &[string("b")]), int(2));
        assert_eq!(crate::builtins::len(instance), int(1));
        assert!(!crate::exc::pending(), "{}", message());

        // `dict.__getitem__(d, 'a')` is the unbound native slot.
        let dict_builtin = value::builtin_function_new(hydro_ir::Builtin::Dict);
        let getitem = getattr(dict_builtin, b"__getitem__".as_ptr(), 11);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(
            crate::builtins::call(getitem, 2, [instance, string("a")].as_ptr()),
            int(1)
        );

        // The mapping renders, compares and iterates like a dict, and a
        // `dict` subclass instance is unhashable.
        assert_eq!(value::repr(instance), "{'a': 1}");
        assert_eq!(
            invoke(instance, "__eq__", &[dict(&[(string("a"), int(1))])]),
            TRUE
        );
        assert_eq!(invoke(instance, "__eq__", &[dict(&[])]), FALSE);
        assert_eq!(invoke(instance, "__ne__", &[dict(&[])]), TRUE);
        let iterator = crate::iter::iter_new(instance);
        let mut item = NONE;
        assert_eq!(crate::iter::iter_next(iterator, &mut item), 1);
        assert_eq!(text(item), "a");
        assert!(!crate::exc::pending(), "{}", message());
        assert!(value::truthy(instance));
        assert!(!value::truthy(value::instance_new(derived)));
        crate::builtins::hash(instance);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "unhashable type: 'dict'");

        // `popitem` removes the last inserted entry and returns it.
        crate::exc::clear();
        let popped = invoke(instance, "popitem", &[]);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(rendered_list(popped), "('a', 1)");
        assert!(!value::truthy(instance));

        // Plain instance attributes keep working and stay out of the mapping
        // (and the reserved storage stays out of `__dict__`).
        value::instance_setattr(instance, "note".to_string(), int(7));
        assert_eq!(getattr(instance, b"note".as_ptr(), 4), int(7));
        assert_eq!(crate::builtins::len(instance), int(0));
        let namespace = value::instance_dict(instance).expect("instance dict");
        assert_eq!(value::as_dict(namespace).map(|pairs| pairs.len()), Some(1));
        assert!(!crate::exc::pending(), "{}", message());
    }

    #[test]
    fn dict_subclass_super_reaches_native_mapping_slots() {
        reset();
        // `class D(dict): def __setitem__(self, k, v): super().__setitem__(k, v)`
        // The lowered `super()` is the proxy the runtime builds for the
        // method, so driving the proxy exercises exactly that path.
        let base = value::dict_class();
        let derived = value::class_new_full("D".to_string(), base, Vec::new(), Vec::new());
        let instance = value::instance_new(derived);
        let proxy = value::super_new(derived, instance);
        assert_eq!(invoke(proxy, "__setitem__", &[string("a"), int(1)]), NONE);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(
            value::mapping_pairs(instance).map(|pairs| pairs.len()),
            Some(1)
        );
        assert_eq!(invoke(proxy, "__getitem__", &[string("a")]), int(1));
        assert_eq!(invoke(proxy, "__len__", &[]), int(1));
        assert_eq!(invoke(proxy, "__contains__", &[string("a")]), TRUE);

        // `super().__init__()` from a subclass initializer binds through the
        // keyword binder and never clears existing entries.
        assert_eq!(invoke(instance, "$super_init", &[]), NONE);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(crate::builtins::len(instance), int(1));

        // `class E(D)` resolves the same native slots past both classes.
        let child = value::class_new_full("E".to_string(), derived, Vec::new(), Vec::new());
        let nested = value::instance_new(child);
        let nested_proxy = value::super_new(child, nested);
        assert_eq!(
            invoke(nested_proxy, "__setitem__", &[string("e"), int(3)]),
            NONE
        );
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(container::subscript(nested, string("e")), int(3));
        assert_eq!(crate::builtins::len(nested), int(1));
        assert_eq!(invoke(nested_proxy, "__len__", &[]), int(1));

        // The class call path runs the native `__init__` with positional and
        // keyword sources, like `D({'x': 9})` and `D(x=9)`.
        let source = dict(&[(string("x"), int(9))]);
        let built = crate::builtins::call(derived, 1, [source].as_ptr());
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(container::subscript(built, string("x")), int(9));
        let key = string("y");
        let keyword_pairs = [key, int(8)];
        let built =
            crate::builtins::call_kw(derived, 0, std::ptr::null(), 1, keyword_pairs.as_ptr());
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(container::subscript(built, string("y")), int(8));
        // `d.update(**kwargs)` binds through the same signature.
        let extra = string("z");
        let extra_pairs = [extra, int(4)];
        crate::core::methods::call_kw(
            built,
            b"update".as_ptr(),
            6,
            0,
            std::ptr::null(),
            1,
            extra_pairs.as_ptr(),
        );
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(container::subscript(built, string("z")), int(4));
        assert_eq!(container::subscript(built, string("y")), int(8));

        // `D.fromkeys(...)` builds an instance of the subclass, while
        // `dict.fromkeys(...)` builds a plain dict.
        let fromkeys = invoke(
            derived,
            "fromkeys",
            &[list(&[string("a"), string("b")]), int(0)],
        );
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(value::type_class(fromkeys), derived);
        assert_eq!(container::subscript(fromkeys, string("a")), int(0));
        assert_eq!(container::subscript(fromkeys, string("b")), int(0));
        assert_eq!(crate::builtins::len(fromkeys), int(2));

        let plain = invoke(
            value::dict_class(),
            "fromkeys",
            &[list(&[string("a"), string("b")]), int(1)],
        );
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(container::subscript(plain, string("a")), int(1));
        assert_eq!(container::subscript(plain, string("b")), int(1));
    }

    #[test]
    fn unknown_methods_raise_attribute_error() {
        reset();
        invoke(string("x"), "nope", &[]);
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
        assert_eq!(message(), "'str' object has no attribute 'nope'");

        reset();
        invoke(int(1), "append", &[]);
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
        assert_eq!(message(), "'int' object has no attribute 'append'");
    }

    #[test]
    fn arity_errors_match_cpython_text() {
        reset();
        invoke(string("x"), "upper", &[int(1)]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "str.upper() takes no arguments (1 given)");

        reset();
        invoke(list(&[]), "append", &[]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "list.append() takes exactly one argument (0 given)"
        );

        reset();
        invoke(list(&[]), "pop", &[int(0), int(1)]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "pop() takes at most 1 argument (2 given)");

        reset();
        invoke(string("x"), "replace", &[string("a")]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "replace() takes at least 2 arguments (1 given)");

        reset();
        invoke(list(&[]), "insert", &[int(0)]);
        assert_eq!(
            message(),
            "list.insert() takes exactly 2 arguments (1 given)"
        );
    }

    #[test]
    fn set_methods_mutate_and_copy() {
        reset();
        let s = set(&[int(1), int(2)]);
        invoke(s, "add", &[int(2)]);
        invoke(s, "add", &[int(3)]);
        assert_eq!(value::as_set(s), Some(&[int(1), int(2), int(3)][..]));
        assert_eq!(error_tag(), -1);

        invoke(s, "remove", &[int(2)]);
        assert_eq!(value::as_set(s), Some(&[int(1), int(3)][..]));
        invoke(s, "discard", &[int(9)]);
        invoke(s, "discard", &[int(3)]);
        assert_eq!(value::as_set(s), Some(&[int(1)][..]));
        assert!(!crate::exc::pending());

        // Missing remove raises KeyError with the element's repr.
        invoke(s, "remove", &[int(9)]);
        assert_eq!(error_tag(), crate::exc::KEY_ERROR as i64);
        assert_eq!(message(), "9");
        crate::exc::clear();

        invoke(s, "remove", &[list(&[int(1)])]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "cannot use 'list' as a set element (unhashable type: 'list')"
        );
        crate::exc::clear();

        // copy() is independent.
        let copy = invoke(s, "copy", &[]);
        assert_ne!(copy, s);
        invoke(copy, "add", &[int(5)]);
        assert_eq!(value::as_set(copy).map(|items| items.len()), Some(2));
        assert_eq!(value::as_set(s).map(|items| items.len()), Some(1));

        invoke(copy, "clear", &[]);
        assert!(value::as_set(copy).map(|items| items.is_empty()) == Some(true));
        assert_eq!(value::as_set(s).map(|items| items.len()), Some(1));
        assert!(!crate::exc::pending());
    }

    #[test]
    fn set_union_accepts_set_list_and_tuple() {
        reset();
        let base = set(&[int(1), int(2)]);
        let union = invoke(base, "union", &[set(&[int(2), int(3)])]);
        assert_eq!(value::as_set(union), Some(&[int(1), int(2), int(3)][..]));

        let from_list = invoke(base, "union", &[list(&[int(3), int(4), int(3)])]);
        assert_eq!(
            value::as_set(from_list),
            Some(&[int(1), int(2), int(3), int(4)][..])
        );
        // The receiver is unchanged and the result is a fresh set.
        assert_eq!(value::as_set(base), Some(&[int(1), int(2)][..]));
        assert_ne!(union, base);

        let from_tuple = invoke(base, "union", &[tuple(&[int(5)])]);
        assert!(container::set_contains(
            value::as_set(from_tuple).unwrap_or(&[]),
            int(5)
        ));

        crate::exc::clear();
        invoke(base, "union", &[list(&[list(&[int(1)])])]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "cannot use 'list' as a set element (unhashable type: 'list')"
        );

        crate::exc::clear();
        invoke(base, "union", &[int(1)]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "'int' object is not iterable");

        crate::exc::clear();
        invoke(base, "bogus", &[]);
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
        assert_eq!(message(), "'set' object has no attribute 'bogus'");
    }

    #[test]
    fn set_union_is_variadic_and_accepts_any_iterable() {
        reset();
        let base = set(&[int(1), int(2)]);
        let empty = invoke(base, "union", &[]);
        assert_eq!(value::as_set(empty), Some(&[int(1), int(2)][..]));
        assert_ne!(empty, base);

        let union = invoke(
            base,
            "union",
            &[
                list(&[int(2), int(3)]),
                tuple(&[int(4)]),
                dict(&[(int(9), int(0))]),
                string("ab"),
            ],
        );
        assert!(container::set_like_equal(
            value::as_set(union).unwrap_or(&[]),
            &[
                int(1),
                int(2),
                int(3),
                int(4),
                int(9),
                string("a"),
                string("b")
            ],
        ));
        assert_eq!(value::as_set(base), Some(&[int(1), int(2)][..]));
        assert!(!crate::exc::pending());
    }

    #[test]
    fn set_update_mutates_in_place_variadically() {
        reset();
        let s = set(&[int(1)]);
        assert_eq!(
            invoke(
                s,
                "update",
                &[
                    list(&[int(2), int(1)]),
                    tuple(&[int(3)]),
                    dict(&[(int(4), int(0))]),
                    string("x"),
                ],
            ),
            NONE
        );
        assert!(container::set_like_equal(
            value::as_set(s).unwrap_or(&[]),
            &[int(1), int(2), int(3), int(4), string("x")],
        ));
        // No operands is a no-op.
        invoke(s, "update", &[]);
        assert_eq!(value::as_set(s).map(|items| items.len()), Some(5));
        assert!(!crate::exc::pending());

        // Elements are inserted before the unhashable one is reported.
        let partial = set(&[]);
        crate::exc::clear();
        invoke(partial, "update", &[list(&[int(7), list(&[])])]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "cannot use 'list' as a set element (unhashable type: 'list')"
        );
        assert_eq!(value::as_set(partial), Some(&[int(7)][..]));

        crate::exc::clear();
        invoke(s, "update", &[int(1)]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "'int' object is not iterable");
    }

    #[test]
    fn set_intersection_and_difference_are_variadic() {
        reset();
        let base = set(&[int(1), int(2), int(3), int(4)]);
        let intersection = invoke(
            base,
            "intersection",
            &[
                list(&[int(3), int(2), int(9)]),
                tuple(&[int(2), int(3), int(5)]),
            ],
        );
        assert_eq!(value::as_set(intersection), Some(&[int(2), int(3)][..]));
        // No operands returns a copy of the receiver.
        let copied = invoke(base, "intersection", &[]);
        assert_eq!(
            value::as_set(copied),
            Some(&[int(1), int(2), int(3), int(4)][..])
        );
        assert_ne!(copied, base);

        let difference = invoke(
            base,
            "difference",
            &[list(&[int(1)]), tuple(&[int(3)]), string("")],
        );
        assert_eq!(value::as_set(difference), Some(&[int(2), int(4)][..]));
        let difference_copy = invoke(base, "difference", &[]);
        assert_eq!(
            value::as_set(difference_copy).map(|items| items.len()),
            Some(4)
        );
        assert_eq!(
            value::as_set(base),
            Some(&[int(1), int(2), int(3), int(4)][..])
        );
        assert!(!crate::exc::pending());

        // In-place variants mutate the receiver and return None.
        let target = set(&[int(1), int(2), int(3)]);
        assert_eq!(
            invoke(
                target,
                "intersection_update",
                &[list(&[int(2), int(3), int(4)])],
            ),
            NONE
        );
        assert_eq!(value::as_set(target), Some(&[int(2), int(3)][..]));
        invoke(target, "difference_update", &[set(&[int(3)])]);
        assert_eq!(value::as_set(target), Some(&[int(2)][..]));
        // No operands leaves the receiver untouched.
        invoke(target, "intersection_update", &[]);
        invoke(target, "difference_update", &[]);
        assert_eq!(value::as_set(target), Some(&[int(2)][..]));

        // Operand elements must be hashable.
        crate::exc::clear();
        invoke(base, "intersection", &[list(&[list(&[])])]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "cannot use 'list' as a set element (unhashable type: 'list')"
        );
    }

    #[test]
    fn set_symmetric_difference_creates_and_updates() {
        reset();
        let base = set(&[int(1), int(2)]);
        let result = invoke(base, "symmetric_difference", &[list(&[int(2), int(3)])]);
        assert_eq!(value::as_set(result), Some(&[int(1), int(3)][..]));
        assert_eq!(value::as_set(base), Some(&[int(1), int(2)][..]));

        let target = set(&[int(1), int(2)]);
        assert_eq!(
            invoke(
                target,
                "symmetric_difference_update",
                &[set(&[int(2), int(3)])],
            ),
            NONE
        );
        assert_eq!(value::as_set(target), Some(&[int(1), int(3)][..]));
        assert!(!crate::exc::pending());

        crate::exc::clear();
        invoke(base, "symmetric_difference", &[]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "set.symmetric_difference() takes exactly one argument (0 given)"
        );

        crate::exc::clear();
        invoke(base, "symmetric_difference_update", &[set(&[]), set(&[])]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "set.symmetric_difference_update() takes exactly one argument (2 given)"
        );
    }

    #[test]
    fn set_pop_removes_one_element_and_empty_raises() {
        reset();
        let s = set(&[int(1), int(2)]);
        assert_eq!(invoke(s, "pop", &[]), int(2));
        assert_eq!(value::as_set(s), Some(&[int(1)][..]));
        assert_eq!(invoke(s, "pop", &[]), int(1));
        assert_eq!(value::as_set(s).map(|items| items.is_empty()), Some(true));
        assert!(!crate::exc::pending());

        invoke(s, "pop", &[]);
        assert_eq!(error_tag(), crate::exc::KEY_ERROR as i64);
        assert_eq!(message(), "pop from an empty set");
    }

    #[test]
    fn set_methods_are_available_as_bound_values() {
        reset();
        let s = set(&[int(1)]);
        let update = getattr(s, b"update".as_ptr(), 6);
        assert!(!crate::exc::pending());
        let args = [list(&[int(2)])];
        assert_eq!(crate::builtins::call(update, 1, args.as_ptr()), NONE);
        assert_eq!(value::as_set(s), Some(&[int(1), int(2)][..]));

        let isdisjoint = getattr(s, b"isdisjoint".as_ptr(), 10);
        let other = [set(&[int(9)])];
        assert_eq!(crate::builtins::call(isdisjoint, 1, other.as_ptr()), TRUE);
        assert!(!crate::exc::pending());
    }

    #[test]
    fn frozenset_instances_use_the_native_set_surface() {
        reset();
        let fs = value::frozenset_new(vec![int(1), int(2), int(3)]);
        assert_eq!(invoke(fs, "issuperset", &[set(&[int(1), int(2)])]), TRUE);
        assert_eq!(
            invoke(fs, "issubset", &[set(&[int(1), int(2), int(3), int(4)])]),
            TRUE
        );
        assert_eq!(invoke(fs, "__contains__", &[int(2)]), TRUE);
        assert_eq!(invoke(fs, "__len__", &[]), int(3));
        let union = invoke(fs, "union", &[set(&[int(4)])]);
        assert_eq!(value::as_set(union).map(|items| items.len()), Some(4));
        assert!(!crate::exc::pending(), "{}", message());

        // The bound-method read resolves to the same native dispatch.
        let bound = getattr(fs, b"isdisjoint".as_ptr(), 10);
        assert!(!crate::exc::pending(), "{}", message());
        let other = [set(&[int(9)])];
        assert_eq!(crate::builtins::call(bound, 1, other.as_ptr()), TRUE);
        assert!(!crate::exc::pending(), "{}", message());

        // A `frozenset` subclass instance inherits the same surface, and the
        // native `copy` container slot does not recurse back into itself.
        let subclass = value::class_new("Frozen".to_string(), value::frozenset_class(), Vec::new());
        let instance = value::instance_new(subclass);
        value::instance_set_container_payload(instance, set(&[int(5)]));
        assert_eq!(invoke(instance, "issuperset", &[set(&[int(5)])]), TRUE);
        let copy = invoke(instance, "copy", &[]);
        assert_eq!(value::as_set(copy).map(|items| items.len()), Some(1));
        assert!(!crate::exc::pending(), "{}", message());
    }

    #[test]
    fn set_relations_accept_any_iterable() {
        reset();
        let base = set(&[int(1), int(2)]);
        assert_eq!(
            invoke(base, "issubset", &[list(&[int(1), int(2), int(3)])]),
            TRUE
        );
        assert_eq!(invoke(base, "issubset", &[tuple(&[int(1)])]), FALSE);
        assert_eq!(invoke(base, "issuperset", &[set(&[int(1)])]), TRUE);
        assert_eq!(
            invoke(base, "issuperset", &[list(&[int(1), int(3)])]),
            FALSE
        );
        assert_eq!(
            invoke(set(&[string("a")]), "issubset", &[string("ab")]),
            TRUE
        );
        assert_eq!(invoke(base, "isdisjoint", &[list(&[int(3), int(4)])]), TRUE);
        assert_eq!(invoke(base, "isdisjoint", &[set(&[int(3), int(2)])]), FALSE);
        // A shared element stops the scan before later unhashable ones.
        assert_eq!(
            invoke(base, "isdisjoint", &[list(&[int(2), list(&[])])]),
            FALSE
        );
        assert!(!crate::exc::pending());

        crate::exc::clear();
        invoke(base, "issubset", &[list(&[list(&[])])]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "cannot use 'list' as a set element (unhashable type: 'list')"
        );

        crate::exc::clear();
        invoke(base, "isdisjoint", &[int(1)]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "'int' object is not iterable");
    }

    #[test]
    fn malformed_names_and_buffers_do_not_panic() {
        reset();
        let obj = string("x");
        // Empty name.
        invoke(obj, "", &[]);
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
        assert_eq!(message(), "'str' object has no attribute ''");

        // Invalid UTF-8 name.
        crate::exc::clear();
        let bytes = [0xffu8, 0xfe];
        call(obj, bytes.as_ptr(), bytes.len(), 0, std::ptr::null());
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);

        // argc > 0 with a NULL argument buffer is a TypeError, not a crash.
        crate::exc::clear();
        call(obj, b"upper".as_ptr(), "upper".len(), 1, std::ptr::null());
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert!(message().contains("argument buffer"));

        // NULL name pointer.
        crate::exc::clear();
        call(obj, std::ptr::null(), 3, 0, std::ptr::null());
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
    }

    /// Test getter/caller: returns its first (and only) argument, which lets a
    /// test observe exactly which receiver a method bound.
    extern "C" fn first_argument(args: *const i64) -> i64 {
        // SAFETY: wrappers created with arity 1 are called with one argument.
        unsafe { *args }
    }

    /// Returns `(slot0, slot1)`: a signature-declared trampoline probe.
    extern "C" fn keyword_pair(args: *const i64) -> i64 {
        // SAFETY: signature-declared trampolines receive one slot per parameter.
        let (left, right) = unsafe { (*args, *args.add(1)) };
        value::tuple_new(vec![left, right])
    }

    /// Returns all four slots of a four-parameter trampoline probe.
    extern "C" fn keyword_quad(args: *const i64) -> i64 {
        // SAFETY: signature-declared trampolines receive one slot per parameter.
        let (first, second, third, fourth) =
            unsafe { (*args, *args.add(1), *args.add(2), *args.add(3)) };
        value::tuple_new(vec![first, second, third, fourth])
    }

    /// Returns all six slots of a six-parameter trampoline probe.
    extern "C" fn keyword_six(args: *const i64) -> i64 {
        // SAFETY: signature-declared trampolines receive one slot per parameter.
        let slots: Vec<i64> = (0..6).map(|index| unsafe { *args.add(index) }).collect();
        value::tuple_new(slots)
    }

    /// Returns `(slot0, slot1, slot2)`: a three-parameter trampoline probe.
    extern "C" fn keyword_triple(args: *const i64) -> i64 {
        // SAFETY: signature-declared trampolines receive one slot per parameter.
        let (first, second, third) = unsafe { (*args, *args.add(1), *args.add(2)) };
        value::tuple_new(vec![first, second, third])
    }

    /// Returns all four slots of a metaclass `__call__` probe.
    extern "C" fn metaclass_call_slots(args: *const i64) -> i64 {
        // SAFETY: signature-declared trampolines receive one slot per parameter.
        let (first, second) = unsafe { (*args, *args.add(1)) };
        let (third, fourth) = unsafe { (*args.add(2), *args.add(3)) };
        value::tuple_new(vec![first, second, third, fourth])
    }

    #[test]
    fn metaclass_call_intercepts_class_construction() {
        reset();
        // `enum.EnumType.__call__`'s shape: the class itself is `cls`, the
        // first argument names the new class, and the remaining arguments bind
        // from the call site (positionally or by name).
        let call_fn = value::function_new(
            metaclass_call_slots as *const () as usize,
            4,
            "Meta.__call__".to_string(),
        );
        value::function_set_signature(
            call_fn,
            vec![
                value::ParamMeta {
                    name: "cls".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
                value::ParamMeta {
                    name: "value".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
                value::ParamMeta {
                    name: "names".to_string(),
                    kind: ParamKind::Positional,
                    default: Some(NONE),
                },
                value::ParamMeta {
                    name: "module".to_string(),
                    kind: ParamKind::KwOnly,
                    default: Some(NONE),
                },
            ],
        );
        value::function_set_full_entry(call_fn, metaclass_call_slots as *const () as usize);
        let metaclass = value::class_new(
            "Meta".to_string(),
            value::native_type_class(),
            vec![("__call__".to_string(), call_fn)],
        );
        let class = value::class_new_multi(
            "E".to_string(),
            Vec::new(),
            metaclass,
            Vec::new(),
            Vec::new(),
        );
        assert!(!crate::exc::pending(), "{}", message());

        // `E('Name')`: construction dispatches through the metaclass
        // `__call__` with the class bound as `cls`, instead of running the
        // class's own `__new__`/`__init__` directly.
        let result = crate::builtins::call(class, 1, [string("Name")].as_ptr());
        let slots = value::as_tuple(result).expect("metaclass __call__ result");
        assert_eq!(slots.len(), 4);
        assert_eq!(slots[0], class);
        assert_eq!(text(slots[1]), "Name");
        assert_eq!(slots[2], NONE);
        assert_eq!(slots[3], NONE);
        assert!(!crate::exc::pending(), "{}", message());

        // `E('Name', names='A B', module='m')`: the call-site keywords reach
        // the metaclass method, which is how the functional Enum API binds
        // `names`/`module`/`qualname`/`type`/`start`/`boundary`.
        let keywords = [
            string("names"),
            string("A B"),
            string("module"),
            string("m"),
        ];
        let result =
            crate::builtins::call_kw(class, 1, [string("Name")].as_ptr(), 2, keywords.as_ptr());
        let slots = value::as_tuple(result).expect("metaclass __call__ result");
        assert_eq!(slots[0], class);
        assert_eq!(text(slots[1]), "Name");
        assert_eq!(text(slots[2]), "A B");
        assert_eq!(text(slots[3]), "m");
        assert!(!crate::exc::pending(), "{}", message());

        // `type.__call__(E)` is `type_call`: it constructs `E` directly and
        // must not re-enter the override, or a metaclass that calls
        // `type.__call__` from its own `__call__` (dateutil's factories,
        // `super().__call__()`) would recurse forever.
        let type_builtin = value::builtin_function_new(hydro_ir::Builtin::Type);
        let result = invoke(type_builtin, "__call__", &[class]);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(value::instance_class_value(result), Some(class));
    }

    fn method(name: &str, arity: usize, kind: MethodKind) -> (String, i64, MethodKind) {
        (
            name.to_string(),
            value::function_new(
                first_argument as *const () as usize,
                arity,
                name.to_string(),
            ),
            kind,
        )
    }

    #[test]
    fn class_methods_bind_their_receiver_by_kind() {
        reset();
        let class = value::class_new_full(
            "C".to_string(),
            NONE,
            vec![
                method("get", 1, MethodKind::Normal),
                method("make", 1, MethodKind::Classmethod),
                method("helper", 1, MethodKind::Staticmethod),
            ],
            vec![("limit".to_string(), int(5))],
        );
        let instance = value::instance_new(class);

        // Calling through an instance binds `self`, the class or nothing.
        assert_eq!(invoke(instance, "get", &[]), instance);
        assert_eq!(invoke(instance, "make", &[]), class);
        assert_eq!(invoke(instance, "helper", &[int(9)]), int(9));
        assert!(!crate::exc::pending());

        // Calling through the class leaves ordinary methods unbound, binds the
        // class for classmethods and nothing for staticmethods.
        assert_eq!(invoke(class, "make", &[]), class);
        assert_eq!(invoke(class, "helper", &[int(3)]), int(3));
        assert_eq!(invoke(class, "get", &[instance]), instance);
        assert!(!crate::exc::pending());

        crate::exc::clear();
        invoke(instance, "missing", &[]);
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
    }

    #[test]
    fn type_class_methods_delegate_to_class_operations() {
        reset();
        let base = value::class_new("Base".to_string(), NONE, Vec::new());
        let derived = value::class_new_full("Derived".to_string(), base, Vec::new(), Vec::new());
        let type_builtin = value::builtin_function_new(hydro_ir::Builtin::Type);

        assert_eq!(
            invoke(type_builtin, "__subclasscheck__", &[base, derived]),
            TRUE
        );
        assert_eq!(
            invoke(type_builtin, "__subclasscheck__", &[derived, base]),
            FALSE
        );
        let instance = value::instance_new(derived);
        assert_eq!(
            invoke(type_builtin, "__instancecheck__", &[derived, instance]),
            TRUE
        );
        assert_eq!(
            invoke(type_builtin, "__instancecheck__", &[derived, base]),
            FALSE
        );
        assert_eq!(
            invoke(type_builtin, "__hash__", &[derived]),
            crate::builtins::hash(derived)
        );
        assert_eq!(
            items(invoke(type_builtin, "mro", &[derived])),
            vec![derived, base]
        );
        assert_eq!(
            text(invoke(type_builtin, "__repr__", &[derived])),
            "<class 'Derived'>"
        );
        assert!(value::as_dict(invoke(
            type_builtin,
            "__prepare__",
            &[string("C"), tuple(&[])]
        ))
        .is_some_and(<[(i64, i64)]>::is_empty));

        // `type.__new__` allocates directly instead of re-entering the
        // metaclass `__new__` that called it.
        let arguments = [type_builtin, string("Made"), tuple(&[base]), dict(&[])];
        let created = invoke(type_builtin, "__new__", &arguments);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(value::class_display_name(created), Some("Made"));
        assert_eq!(value::class_mro(created), vec![created, base]);

        // A builtin type function in the bases tuple denotes its native class
        // (`type.__new__(type, 'D', (dict,), {})`).
        let dict_builtin = value::builtin_function_new(hydro_ir::Builtin::Dict);
        let builtin_base = [
            type_builtin,
            string("DictBase"),
            tuple(&[dict_builtin]),
            dict(&[]),
        ];
        let created = invoke(type_builtin, "__new__", &builtin_base);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(value::class_display_name(created), Some("DictBase"));

        // `type.__hash__` read as an attribute is the same bound method.
        let bound = getattr(type_builtin, b"__hash__".as_ptr(), 8);
        assert_eq!(
            crate::builtins::call(bound, 1, [derived].as_ptr()),
            crate::builtins::hash(derived)
        );
        assert!(!crate::exc::pending());

        // `type.__hash__` is `object.__hash__`: any operand hashes by
        // identity, including an unhashable list and a value whose type
        // overrides `__hash__`.
        let unhashable = list(&[]);
        assert_eq!(
            invoke(type_builtin, "__hash__", &[unhashable]),
            crate::ops::int_result((container::identity_hash(unhashable) >> 4) as i64)
        );
        assert!(!crate::exc::pending(), "{}", message());

        // `type.__new__` is a static method with exactly three class
        // arguments after the metatype.
        invoke(
            type_builtin,
            "__new__",
            &[type_builtin, string("Extra"), tuple(&[]), dict(&[]), int(1)],
        );
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "type.__new__() takes exactly 3 arguments (4 given)"
        );
        crate::exc::clear();

        // The metatype must itself derive from `type`; `str` is a type, but
        // not a metaclass.
        let str_builtin = value::builtin_function_new(hydro_ir::Builtin::Str);
        invoke(
            type_builtin,
            "__new__",
            &[str_builtin, string("Bad"), tuple(&[]), dict(&[])],
        );
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "type.__new__(str): str is not a subtype of type");
        crate::exc::clear();

        invoke(
            type_builtin,
            "__new__",
            &[string("NotAType"), string("Bad"), tuple(&[]), dict(&[])],
        );
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "type.__new__(X): X is not a type object (str)");
        crate::exc::clear();

        // The `__call__` slot wrapper requires a type receiver and forwards
        // the remaining arguments to it.
        invoke(type_builtin, "__call__", &[string("nope")]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "descriptor '__call__' requires a 'type' object but received a 'str'"
        );
        crate::exc::clear();
        let int_builtin = value::builtin_function_new(hydro_ir::Builtin::Int);
        assert_eq!(
            invoke(type_builtin, "__call__", &[int_builtin, int(7)]),
            int(7)
        );
        assert!(!crate::exc::pending());

        // Slot wrappers report a missing type receiver with their own
        // wording.
        invoke(type_builtin, "__repr__", &[int(1)]);
        assert_eq!(
            message(),
            "descriptor '__repr__' requires a 'type' object but received a 'int'"
        );
        crate::exc::clear();
        invoke(
            type_builtin,
            "__getattribute__",
            &[int(1), string("__name__")],
        );
        assert_eq!(
            message(),
            "descriptor '__getattribute__' requires a 'type' object but received a 'int'"
        );
        crate::exc::clear();

        // Operations that declare no keywords reject them (the slot wrappers
        // name the wrapper); `__prepare__` accepts and ignores any header.
        let keyword_pairs = [string("unexpected"), int(1)];
        assert_eq!(
            call_kw(
                type_builtin,
                b"mro".as_ptr(),
                3,
                1,
                [derived].as_ptr(),
                1,
                keyword_pairs.as_ptr(),
            ),
            NONE
        );
        assert_eq!(message(), "type.mro() takes no keyword arguments");
        crate::exc::clear();
        assert_eq!(
            call_kw(
                type_builtin,
                b"__hash__".as_ptr(),
                8,
                1,
                [derived].as_ptr(),
                1,
                keyword_pairs.as_ptr(),
            ),
            NONE
        );
        assert_eq!(message(), "wrapper __hash__() takes no keyword arguments");
        crate::exc::clear();
        assert!(value::as_dict(call_kw(
            type_builtin,
            b"__prepare__".as_ptr(),
            11,
            0,
            std::ptr::null(),
            1,
            keyword_pairs.as_ptr(),
        ))
        .is_some_and(<[(i64, i64)]>::is_empty));
        assert!(!crate::exc::pending(), "{}", message());
    }

    #[test]
    fn type_class_methods_bind_through_classes_and_super() {
        reset();
        let base = value::class_new("Base".to_string(), NONE, Vec::new());
        let derived = value::class_new_full("Derived".to_string(), base, Vec::new(), Vec::new());

        // A class without an explicit metaclass is an instance of the native
        // `type` class, so its operations bind the class itself: no explicit
        // `cls` argument.
        assert_eq!(items(invoke(derived, "mro", &[])), vec![derived, base]);
        assert_eq!(invoke(derived, "__subclasscheck__", &[derived]), TRUE);
        assert_eq!(invoke(derived, "__subclasscheck__", &[base]), FALSE);
        let instance = value::instance_new(derived);
        assert_eq!(invoke(derived, "__instancecheck__", &[instance]), TRUE);
        assert_eq!(invoke(derived, "__instancecheck__", &[base]), FALSE);
        let constructed = invoke(derived, "__call__", &[]);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(value::type_class(constructed), derived);
        assert!(
            value::as_dict(invoke(derived, "__prepare__", &[string("C")]))
                .is_some_and(<[(i64, i64)]>::is_empty)
        );

        // `class Meta(type)` inherits the native entries: in the metaclass
        // namespace they are unbound, so the metatype is passed explicitly.
        let metaclass = value::class_new_full(
            "Meta".to_string(),
            value::native_type_class(),
            Vec::new(),
            Vec::new(),
        );
        let created = invoke(
            metaclass,
            "__new__",
            &[metaclass, string("FromMeta"), tuple(&[]), dict(&[])],
        );
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(value::class_display_name(created), Some("FromMeta"));
        assert_eq!(value::class_metaclass(created), metaclass);

        // The type slot wrappers are inherited too: unbound in the metaclass
        // namespace, and bound to the class by `super()`.
        assert_eq!(
            text(invoke(metaclass, "__repr__", &[metaclass])),
            "<class 'Meta'>"
        );
        assert_eq!(
            text(invoke(
                metaclass,
                "__getattribute__",
                &[metaclass, string("__name__")]
            )),
            "Meta"
        );
        let slot_proxy = value::super_new(metaclass, metaclass);
        assert_eq!(text(invoke(slot_proxy, "__repr__", &[])), "<class 'Meta'>");

        // Class-header keywords reach `type.__new__` through `super()` and
        // are forwarded to the new class's `__init_subclass__`. With no base
        // supplying a hook, the inherited `object` hook rejects them, exactly
        // like CPython.
        let keyword_pairs = [string("extra"), int(1)];
        let created = call_kw(
            slot_proxy,
            b"__new__".as_ptr(),
            7,
            4,
            [metaclass, string("Keywords"), tuple(&[]), dict(&[])].as_ptr(),
            1,
            keyword_pairs.as_ptr(),
        );
        assert_eq!(created, NONE);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "Keywords.__init_subclass__() takes no keyword arguments"
        );
        crate::exc::clear();

        // `super().__new__` inside a metaclass resolves past the metaclass to
        // the same default allocator.
        let proxy = value::super_new(metaclass, metaclass);
        let created = invoke(
            proxy,
            "__new__",
            &[metaclass, string("ViaSuper"), tuple(&[]), dict(&[])],
        );
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(value::class_display_name(created), Some("ViaSuper"));

        // Reading `super().__new__` keeps the resolved static method instead
        // of re-resolving the name on the receiver's class, which would find
        // the override the `super()` call runs past.
        let override_new = value::native_function_new("hydro_test", "type_new_override", 4);
        let overriding = value::class_new_full(
            "Overriding".to_string(),
            value::native_type_class(),
            vec![("__new__".to_string(), override_new, MethodKind::Normal)],
            Vec::new(),
        );
        let proxy = value::super_new(overriding, overriding);
        let read = getattr(proxy, b"__new__".as_ptr(), 7);
        let created = crate::builtins::call(
            read,
            4,
            [overriding, string("Read"), tuple(&[]), dict(&[])].as_ptr(),
        );
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(value::class_display_name(created), Some("Read"));
    }

    #[test]
    fn properties_and_class_attributes_resolve_through_getattr() {
        reset();
        let class = value::class_new_full(
            "C".to_string(),
            NONE,
            vec![method("value", 1, MethodKind::Property)],
            vec![
                ("limit".to_string(), int(5)),
                ("__slots__".to_string(), list(&[])),
            ],
        );
        let instance = value::instance_new(class);

        // A property getter receives the instance.
        assert_eq!(getattr(instance, b"value".as_ptr(), 5), instance);
        // Class attributes are visible on instances as a fallback.
        assert_eq!(getattr(instance, b"limit".as_ptr(), 5), int(5));
        assert_eq!(getattr(instance, b"__class__".as_ptr(), 9), class);
        assert_eq!(getattr(class, b"limit".as_ptr(), 5), int(5));
        assert_eq!(text(getattr(class, b"__name__".as_ptr(), 8)), "C");
        assert!(!crate::exc::pending());

        // Runtime class assignment writes the overlay and is visible to
        // existing instances.
        crate::exc::clear();
        assert_eq!(super::setattr(class, b"limit".as_ptr(), 5, int(6)), NONE);
        assert!(!crate::exc::pending());
        assert_eq!(getattr(class, b"limit".as_ptr(), 5), int(6));
        assert_eq!(getattr(instance, b"limit".as_ptr(), 5), int(6));
    }

    #[test]
    fn object_attribute_slots_run_the_default_protocol() {
        reset();
        let object = value::object_class();
        let class = value::class_new("C".to_string(), NONE, Vec::new());
        let instance = value::instance_new(class);

        // `object.__setattr__` stores through the default assignment.
        assert_eq!(
            invoke(object, "__setattr__", &[instance, string("slot"), int(7)]),
            NONE
        );
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(
            invoke(object, "__getattribute__", &[instance, string("slot")]),
            int(7)
        );
        assert!(!crate::exc::pending(), "{}", message());
        // `object.__delattr__` removes it; the missing attribute then reports
        // the default `AttributeError`.
        assert_eq!(
            invoke(object, "__delattr__", &[instance, string("slot")]),
            NONE
        );
        assert!(!crate::exc::pending(), "{}", message());
        invoke(object, "__getattribute__", &[instance, string("slot")]);
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
        crate::exc::clear();

        // The slots only accept class instances, with CPython's errors.
        invoke(object, "__setattr__", &[int(1), string("x"), int(2)]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "descriptor '__setattr__' requires a 'object' object but received a 'int'"
        );
        crate::exc::clear();
        invoke(object, "__setattr__", &[class, string("x"), int(2)]);
        assert_eq!(message(), "can't apply this __setattr__ to type object");
        crate::exc::clear();
        invoke(object, "__delattr__", &[class, string("x")]);
        assert_eq!(message(), "can't apply this __delattr__ to type object");
        crate::exc::clear();
        invoke(object, "__getattribute__", &[int(1), string("x")]);
        assert_eq!(
            message(),
            "descriptor '__getattribute__' for 'object' objects doesn't apply to a 'int' object"
        );
        crate::exc::clear();
        invoke(object, "__setattr__", &[instance, int(3), int(2)]);
        assert_eq!(message(), "attribute name must be string, not 'int'");
        crate::exc::clear();
    }

    #[test]
    fn class_attribute_hooks_override_the_default_protocol() {
        reset();
        let object = value::object_class();
        // Every hook returns its receiver, which proves it ran and lets the
        // test compare the result against the instance.
        let hook = |name: &str, arity: usize| {
            (
                name.to_string(),
                value::function_new(
                    first_argument as *const () as usize,
                    arity,
                    name.to_string(),
                ),
                MethodKind::Normal,
            )
        };
        let class = value::class_new_full(
            "Hook".to_string(),
            NONE,
            vec![
                hook("__setattr__", 3),
                hook("__getattribute__", 2),
                hook("__delattr__", 2),
            ],
            Vec::new(),
        );
        let instance = value::instance_new(class);

        // Assignment runs `__setattr__` (nothing is stored).
        assert_eq!(setattr(instance, b"x".as_ptr(), 1, int(7)), instance);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(value::instance_attr(instance, "x"), None);
        // `object.__setattr__` bypasses it and stores.
        assert_eq!(
            invoke(object, "__setattr__", &[instance, string("x"), int(7)]),
            NONE
        );
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(value::instance_attr(instance, "x"), Some(int(7)));

        // Reading runs `__getattribute__`; the slot still reads the value.
        assert_eq!(getattr(instance, b"x".as_ptr(), 1), instance);
        assert_eq!(
            invoke(object, "__getattribute__", &[instance, string("x")]),
            int(7)
        );
        assert!(!crate::exc::pending(), "{}", message());
        // Reading a missing name runs the hook too, so no AttributeError is
        // raised while it is installed.
        assert_eq!(getattr(instance, b"missing".as_ptr(), 7), instance);
        assert!(!crate::exc::pending(), "{}", message());

        // Deletion runs `__delattr__`; the slot bypasses and removes.
        assert_eq!(delete_attr(instance, b"x".as_ptr(), 1), instance);
        assert_eq!(value::instance_attr(instance, "x"), Some(int(7)));
        assert_eq!(
            invoke(object, "__delattr__", &[instance, string("x")]),
            NONE
        );
        assert_eq!(value::instance_attr(instance, "x"), None);
    }

    #[test]
    fn super_of_a_metaclass_method_delegates_through_the_metatype() {
        reset();
        // `class Meta(type)` and `class A(metaclass=Meta)`: inside a method on
        // `Meta`, zero-argument `super()` is `super(Meta, A)` where the
        // receiver is an *instance* of the start class, so CPython searches
        // the metatype's linearization (`Meta`, `type`, `object`).
        let type_class = value::native_type_class();
        let meta = value::class_new_multi(
            "Meta".to_string(),
            vec![type_class],
            NONE,
            Vec::new(),
            Vec::new(),
        );
        let created =
            value::class_new_multi("A".to_string(), Vec::new(), meta, Vec::new(), Vec::new());
        let roots = crate::heap::root_values(&[meta, created]);
        let proxy = value::super_new(meta, created);
        let proxy_roots = crate::heap::root_values(&[proxy]);

        assert_eq!(getattr(proxy, b"__thisclass__".as_ptr(), 13), meta);
        assert_eq!(getattr(proxy, b"__self_class__".as_ptr(), 14), meta);
        assert!(!crate::exc::pending(), "{}", message());

        // `super().mro()` reaches `type.mro`, not `A`'s own (bases-only) MRO.
        let mro = invoke(proxy, "mro", &[]);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(items(mro), value::class_mro(created));

        // A class that *is* a subclass of the start class keeps itself as the
        // receiver class (`classmethod` bodies): `super(B, D).__self_class__`
        // is `D`.
        let derived = value::class_new("D".to_string(), meta, Vec::new());
        let derived_roots = crate::heap::root_values(&[derived]);
        let class_mode = value::super_new(meta, derived);
        assert_eq!(getattr(class_mode, b"__self_class__".as_ptr(), 14), derived);
        assert!(!crate::exc::pending(), "{}", message());
        crate::heap::release_roots(derived_roots);

        crate::heap::release_roots(proxy_roots);
        crate::heap::release_roots(roots);
    }

    #[test]
    fn super_reaches_the_object_protocol_slots() {
        reset();
        // `typing_extensions.sentinel` declares no base, so its linearization
        // never reaches the cached `object` class; `super().__setattr__(...)`
        // inside such a class must still resolve the native slot.
        let class = value::class_new_full(
            "Sentinel".to_string(),
            NONE,
            vec![(
                "__setattr__".to_string(),
                value::function_new(
                    first_argument as *const () as usize,
                    3,
                    "__setattr__".to_string(),
                ),
                MethodKind::Normal,
            )],
            Vec::new(),
        );
        let instance = value::instance_new(class);
        // The class-level read resolves the inherited slot instead of
        // reporting AttributeError.
        let inherited = getattr(class, b"__setattr__".as_ptr(), 11);
        assert!(value::as_function(inherited).is_some(), "{}", message());
        assert!(!crate::exc::pending(), "{}", message());

        let proxy = value::super_new(class, instance);
        assert_eq!(
            invoke(proxy, "__setattr__", &[string("_name"), string("x")]),
            NONE
        );
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(
            value::instance_attr(instance, "_name").map(text),
            Some("x".to_string())
        );
        assert_eq!(
            text(invoke(proxy, "__getattribute__", &[string("_name")])),
            "x"
        );
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(invoke(proxy, "__delattr__", &[string("_name")]), NONE);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(value::instance_attr(instance, "_name"), None);

        // A declared subclass chain resolves the same slots: `super(Base,
        // self)` skips `Base` and reaches `object`.
        let derived = value::class_new_full("Derived".to_string(), class, Vec::new(), Vec::new());
        let derived_instance = value::instance_new(derived);
        let chained = value::super_new(class, derived_instance);
        assert_eq!(invoke(chained, "__setattr__", &[string("y"), int(1)]), NONE);
        assert_eq!(value::instance_attr(derived_instance, "y"), Some(int(1)));
        // `Plain.__setattr__(obj, ...)` is the unbound native slot too.
        let plain = value::class_new("Plain".to_string(), NONE, Vec::new());
        let plain_instance = value::instance_new(plain);
        assert_eq!(
            invoke(plain, "__setattr__", &[plain_instance, string("z"), int(2)]),
            NONE
        );
        assert_eq!(value::instance_attr(plain_instance, "z"), Some(int(2)));
        assert_eq!(
            invoke(plain, "__getattribute__", &[plain_instance, string("z")]),
            int(2)
        );
        assert_eq!(
            invoke(plain, "__delattr__", &[plain_instance, string("z")]),
            NONE
        );
        assert_eq!(value::instance_attr(plain_instance, "z"), None);
        assert!(!crate::exc::pending(), "{}", message());
    }

    #[test]
    fn builtin_type_spellings_expose_unbound_methods() {
        reset();
        let str_builtin = value::builtin_function_new(hydro_ir::Builtin::Str);
        let islower = getattr(str_builtin, b"islower".as_ptr(), 7);
        assert!(value::as_function(islower).is_some(), "{}", message());
        // The callable is stable across reads, like a method descriptor.
        assert_eq!(getattr(str_builtin, b"islower".as_ptr(), 7), islower);
        // Calling it applies the method to the receiver argument:
        // `Predicate(str.islower)("ABC")` in annotated_types.
        assert_eq!(
            crate::builtins::call(islower, 1, [string("ABC")].as_ptr()),
            FALSE
        );
        assert_eq!(
            crate::builtins::call(islower, 1, [string("abc")].as_ptr()),
            TRUE
        );
        assert_eq!(text(getattr(islower, b"__name__".as_ptr(), 8)), "islower");
        assert!(!crate::exc::pending(), "{}", message());

        // Container methods: `list.append(items, value)` is the unbound form.
        let list_builtin = value::builtin_function_new(hydro_ir::Builtin::List);
        let items = list(&[]);
        let append = getattr(list_builtin, b"append".as_ptr(), 6);
        let args = [items, int(3)];
        assert_eq!(crate::builtins::call(append, 2, args.as_ptr()), NONE);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(value::as_list(items), Some(&[int(3)][..]));
        let copies = crate::builtins::call(
            getattr(list_builtin, b"copy".as_ptr(), 4),
            1,
            [items].as_ptr(),
        );
        assert_eq!(value::as_list(copies), Some(&[int(3)][..]));
        assert_ne!(copies, items);
        assert!(!crate::exc::pending(), "{}", message());

        // `int.bit_length` keeps its existing unbound form.
        let int_builtin = value::builtin_function_new(hydro_ir::Builtin::Int);
        let bit_length = getattr(int_builtin, b"bit_length".as_ptr(), 10);
        assert_eq!(
            crate::builtins::call(bit_length, 1, [int(5)].as_ptr()),
            int(3)
        );
        assert!(!crate::exc::pending(), "{}", message());

        // The `builtins.str` module spelling routes to the same methods.
        let native_str = value::native_function_new("builtins", "str", 1);
        let native_islower = getattr(native_str, b"islower".as_ptr(), 7);
        assert_eq!(
            crate::builtins::call(native_islower, 1, [string("abc")].as_ptr()),
            TRUE
        );
        assert!(!crate::exc::pending(), "{}", message());

        // A missing receiver reports the descriptor error; unknown names keep
        // reporting `AttributeError`.
        crate::exc::clear();
        crate::builtins::call(islower, 0, std::ptr::null());
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "unbound method str.islower() needs an argument");
        crate::exc::clear();
        getattr(str_builtin, b"nonsense".as_ptr(), 8);
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
        crate::exc::clear();
    }

    #[test]
    fn maketrans_tables() {
        reset();
        let str_builtin = value::builtin_function_new(hydro_ir::Builtin::Str);
        // One dict argument: one-character string keys become ordinals, values
        // are copied unchanged, and a later integer key wins.
        let table = invoke(
            str_builtin,
            "maketrans",
            &[dict(&[(string("a"), string("xy")), (int(97), string("z"))])],
        );
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(text(invoke(string("ab"), "translate", &[table])), "zb");

        // Two arguments map character by character.
        let table = invoke(str_builtin, "maketrans", &[string("ab"), string("cd")]);
        assert_eq!(text(invoke(string("abc"), "translate", &[table])), "cdc");

        // A third argument lists characters that `translate` deletes.
        let table = invoke(
            str_builtin,
            "maketrans",
            &[string("ab"), string("cd"), string("ef")],
        );
        assert_eq!(
            text(invoke(string("abcdef"), "translate", &[table])),
            "cdcd"
        );

        // The static method is reachable through instances and through the
        // stable `str.maketrans` attribute, as in CPython.
        let table = invoke(
            string("ignored"),
            "maketrans",
            &[string("ab"), string("cd")],
        );
        assert_eq!(text(invoke(string("ab"), "translate", &[table])), "cd");
        let maketrans = getattr(str_builtin, b"maketrans".as_ptr(), 9);
        assert_eq!(getattr(str_builtin, b"maketrans".as_ptr(), 9), maketrans);
        let table = crate::builtins::call(maketrans, 2, [string("ab"), string("cd")].as_ptr());
        assert_eq!(text(invoke(string("ab"), "translate", &[table])), "cd");
        assert!(!crate::exc::pending(), "{}", message());

        crate::exc::clear();
        invoke(str_builtin, "maketrans", &[string("abc")]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "if you give only one argument to maketrans it must be a dict"
        );

        crate::exc::clear();
        invoke(str_builtin, "maketrans", &[dict(&[(string("ab"), int(1))])]);
        assert_eq!(error_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(
            message(),
            "string keys in translatetable must be of length 1"
        );

        crate::exc::clear();
        invoke(
            str_builtin,
            "maketrans",
            &[dict(&[(tuple(&[int(1)]), int(1))])],
        );
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "keys in translate table mustbe strings or integers"
        );

        crate::exc::clear();
        invoke(str_builtin, "maketrans", &[string("a"), int(2)]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "maketrans() argument 2 must be str, not int");

        crate::exc::clear();
        invoke(str_builtin, "maketrans", &[string("a"), string("bc")]);
        assert_eq!(error_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(
            message(),
            "the first two maketrans arguments must have equal length"
        );

        crate::exc::clear();
        invoke(str_builtin, "maketrans", &[int(2), string("b")]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "first maketrans argument must be a string if there is a second argument"
        );
    }

    #[test]
    fn bytes_maketrans_tables() {
        reset();
        let bytes_builtin = value::builtin_function_new(hydro_ir::Builtin::Bytes);
        let from = value::bytes_new(b"ab".to_vec());
        let to = value::bytes_new(b"cd".to_vec());
        let table = invoke(bytes_builtin, "maketrans", &[from, to]);
        assert!(!crate::exc::pending(), "{}", message());
        let table_bytes = value::as_bytes(table).expect("bytes table");
        assert_eq!(table_bytes.len(), 256);
        assert_eq!(
            (
                table_bytes[b'a' as usize],
                table_bytes[b'b' as usize],
                table_bytes[0]
            ),
            (b'c', b'd', 0)
        );

        // `bytearray.maketrans` and the instance spellings return bytes.
        let bytearray_builtin = value::builtin_function_new(hydro_ir::Builtin::ByteArray);
        assert_eq!(
            value::as_bytes(invoke(bytearray_builtin, "maketrans", &[from, to]))
                .and_then(|table| table.get(b'a' as usize).copied()),
            Some(b'c')
        );
        let bytearray = value::bytearray_new(b"x".to_vec());
        assert_eq!(
            value::as_bytes(invoke(bytearray, "maketrans", &[from, to]))
                .and_then(|table| table.get(b'b' as usize).copied()),
            Some(b'd')
        );

        crate::exc::clear();
        invoke(bytes_builtin, "maketrans", &[from]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "bytes.maketrans() takes exactly 2 arguments (1 given)"
        );

        crate::exc::clear();
        invoke(
            bytes_builtin,
            "maketrans",
            &[from, value::bytes_new(b"cde".to_vec())],
        );
        assert_eq!(error_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(message(), "maketrans arguments must have same length");

        crate::exc::clear();
        invoke(bytes_builtin, "maketrans", &[string("a"), to]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "a bytes-like object is required, not 'str'");
    }

    #[test]
    fn class_attribute_calls_unwrap_static_and_classmethods() {
        reset();
        // `pydantic._internal._model_construction` builds its metaclass
        // dynamically, so `staticmethod(...)`/`classmethod(...)` land in the
        // class namespace as descriptor objects (not MethodKind entries).
        let collect = value::function_new(
            first_argument as *const () as usize,
            1,
            "_collect_bases_data".to_string(),
        );
        let make = value::function_new(first_argument as *const () as usize, 1, "make".to_string());
        let namespace = dict(&[
            (
                string("_collect_bases_data"),
                value::staticmethod_new(collect),
            ),
            (string("make"), value::classmethod_new(make)),
        ]);
        let arguments = [string("Meta"), tuple(&[]), NONE, namespace];
        let class = crate::builtins::call_builtin(
            hydro_ir::Builtin::ClassFromNamespace,
            4,
            arguments.as_ptr(),
        );
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(value::class_display_name(class), Some("Meta"));

        // `mcs._collect_bases_data(bases)`: a direct class-attribute call runs
        // the wrapped function with exactly the call arguments, no receiver.
        let bases = tuple(&[int(1)]);
        assert_eq!(invoke(class, "_collect_bases_data", &[bases]), bases);
        assert!(!crate::exc::pending(), "{}", message());
        // The read path returns the same unwrapped function, so passing it as
        // a function parameter keeps working.
        let read = getattr(class, b"_collect_bases_data".as_ptr(), 19);
        assert_eq!(read, collect);
        assert_eq!(crate::builtins::call(read, 1, [bases].as_ptr()), bases);
        assert!(!crate::exc::pending(), "{}", message());

        // A classmethod descriptor binds the class for a direct call.
        assert_eq!(invoke(class, "make", &[]), class);
        assert_eq!(
            crate::builtins::call(getattr(class, b"make".as_ptr(), 4), 0, std::ptr::null()),
            class
        );
        assert!(!crate::exc::pending(), "{}", message());

        // A plain attribute value that is not a descriptor keeps its old
        // behaviour: an ordinary function is called with the supplied args.
        let plain =
            value::function_new(first_argument as *const () as usize, 1, "plain".to_string());
        let class = value::class_new_full(
            "Plain".to_string(),
            NONE,
            Vec::new(),
            vec![("plain".to_string(), plain)],
        );
        assert_eq!(invoke(class, "plain", &[int(9)]), int(9));
        assert!(!crate::exc::pending(), "{}", message());
    }

    #[test]
    fn class_descriptor_calls_bind_keyword_arguments() {
        reset();
        // Generated-function metadata: `from_annotation(x, source)` and
        // `make(cls, x)`; both trampolines return their two slots.
        let static_target = value::function_new(
            keyword_pair as *const () as usize,
            2,
            "from_annotation".to_string(),
        );
        value::function_set_signature(
            static_target,
            vec![
                value::ParamMeta {
                    name: "x".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
                value::ParamMeta {
                    name: "source".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
            ],
        );
        value::function_set_full_entry(static_target, keyword_pair as *const () as usize);
        let method_target =
            value::function_new(keyword_pair as *const () as usize, 2, "make".to_string());
        value::function_set_signature(
            method_target,
            vec![
                value::ParamMeta {
                    name: "cls".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
                value::ParamMeta {
                    name: "x".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
            ],
        );
        value::function_set_full_entry(method_target, keyword_pair as *const () as usize);

        let namespace = dict(&[
            (
                string("from_annotation"),
                value::staticmethod_new(static_target),
            ),
            (string("make"), value::classmethod_new(method_target)),
        ]);
        let arguments = [string("Meta"), tuple(&[]), NONE, namespace];
        let class = crate::builtins::call_builtin(
            hydro_ir::Builtin::ClassFromNamespace,
            4,
            arguments.as_ptr(),
        );
        assert!(!crate::exc::pending(), "{}", message());

        // `Meta.from_annotation(x=1, source='s')`: the staticmethod target is
        // called with the keywords bound to its parameters, no receiver.
        let pairs = [string("x"), int(1), string("source"), string("s")];
        let result = call_kw(
            class,
            b"from_annotation".as_ptr(),
            15,
            0,
            std::ptr::null(),
            2,
            pairs.as_ptr(),
        );
        assert!(!crate::exc::pending(), "{}", message());
        let slots = value::as_tuple(result).expect("tuple result");
        assert_eq!(slots[0], int(1));
        assert_eq!(text(slots[1]), "s");

        // `Meta.make(x=5)`: the classmethod target binds the class first and
        // receives the keyword in the second slot.
        let pairs = [string("x"), int(5)];
        let result = call_kw(
            class,
            b"make".as_ptr(),
            4,
            0,
            std::ptr::null(),
            1,
            pairs.as_ptr(),
        );
        assert!(!crate::exc::pending(), "{}", message());
        let slots = value::as_tuple(result).expect("tuple result");
        assert_eq!(slots[0], class);
        assert_eq!(slots[1], int(5));

        // An unknown keyword is still reported rather than dropped.
        let pairs = [string("nope"), int(1)];
        call_kw(
            class,
            b"from_annotation".as_ptr(),
            15,
            0,
            std::ptr::null(),
            1,
            pairs.as_ptr(),
        );
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        crate::exc::clear();
    }

    #[test]
    fn wrapper_methods_forward_keywords_with_the_receiver() {
        reset();
        // `@contextmanager` stores a partial binding the decorated callable as
        // the class-body value (no Hydro signature), so instance keyword calls
        // must prepend the receiver and forward the names to the wrapper.
        let inner = value::function_new(
            keyword_triple as *const () as usize,
            3,
            "_contextmanager_call".to_string(),
        );
        value::function_set_signature(
            inner,
            vec![
                value::ParamMeta {
                    name: "func".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
                value::ParamMeta {
                    name: "self".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
                value::ParamMeta {
                    name: "ref".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
            ],
        );
        value::function_set_full_entry(inner, keyword_triple as *const () as usize);
        let decorated = int(0); // stands in for the decorated generator
        let wrapper = value::partial_new(inner, vec![decorated]);

        let class = value::class_new_full(
            "_Definitions".to_string(),
            NONE,
            vec![(
                "get_definition_ref_schema".to_string(),
                wrapper,
                MethodKind::Normal,
            )],
            Vec::new(),
        );
        let instance = value::instance_new(class);

        // `self.get_definition_ref_schema(ref=...)`: the receiver is prepended
        // and the keyword is forwarded through the partial to the inner
        // keyword binder.
        let pairs = [string("ref"), int(7)];
        let result = call_kw(
            instance,
            b"get_definition_ref_schema".as_ptr(),
            25,
            0,
            std::ptr::null(),
            1,
            pairs.as_ptr(),
        );
        assert!(!crate::exc::pending(), "{}", message());
        let slots = value::as_tuple(result).expect("tuple result");
        assert_eq!(slots[0], decorated);
        assert_eq!(slots[1], instance);
        assert_eq!(slots[2], int(7));
    }

    #[test]
    fn contextmanager_method_accepts_keywords() {
        reset();
        // The decorated generator: a generated-style function whose parameters
        // are `(self, ref)`; its trampoline exposes the bound slots.
        let generator_fn = value::function_new(
            keyword_pair as *const () as usize,
            2,
            "get_definition_ref_schema".to_string(),
        );
        value::function_set_signature(
            generator_fn,
            vec![
                value::ParamMeta {
                    name: "self".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
                value::ParamMeta {
                    name: "ref".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
            ],
        );
        value::function_set_full_entry(generator_fn, keyword_pair as *const () as usize);

        // Exactly what `contextlib.contextmanager` builds: a partial binding
        // `_contextmanager_call` to the decorated function.
        let wrapper = value::partial_new(
            value::native_function_new("contextlib", "_contextmanager_call", usize::MAX),
            vec![generator_fn],
        );
        // The entry may still carry signature metadata; the wrapper must be
        // forwarded before the generated binder (which would reject `ref`).
        value::function_set_signature(
            wrapper,
            vec![value::ParamMeta {
                name: "ref".to_string(),
                kind: ParamKind::Positional,
                default: None,
            }],
        );
        value::function_set_full_entry(wrapper, keyword_pair as *const () as usize);

        let class = value::class_new_full(
            "_Definitions".to_string(),
            NONE,
            vec![(
                "get_definition_ref_schema".to_string(),
                wrapper,
                MethodKind::Normal,
            )],
            Vec::new(),
        );
        let instance = value::instance_new(class);
        let pairs = [string("ref"), int(7)];
        let manager = call_kw(
            instance,
            b"get_definition_ref_schema".as_ptr(),
            25,
            0,
            std::ptr::null(),
            1,
            pairs.as_ptr(),
        );
        assert!(!crate::exc::pending(), "{}", message());
        // `contextmanager_wrap` stored the decorated call's result: the
        // receiver and the `ref` keyword reached the generator binder.
        let gen = value::instance_attr(manager, "gen").expect("manager stores the call result");
        let slots = value::as_tuple(gen).expect("generator call result");
        assert_eq!(slots[0], instance);
        assert_eq!(slots[1], int(7));
    }

    #[test]
    fn contextmanager_attribute_method_accepts_keywords() {
        reset();
        // Exact repro shape: a decorated method stored as a plain class
        // *attribute* (`ClassEntry::Attr`), `def f(self, *, ref)`.
        let generator_fn =
            value::function_new(keyword_pair as *const () as usize, 2, "f".to_string());
        value::function_set_signature(
            generator_fn,
            vec![
                value::ParamMeta {
                    name: "self".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
                value::ParamMeta {
                    name: "ref".to_string(),
                    kind: ParamKind::KwOnly,
                    default: None,
                },
            ],
        );
        value::function_set_full_entry(generator_fn, keyword_pair as *const () as usize);
        let wrapper = value::partial_new(
            value::native_function_new("contextlib", "_contextmanager_call", usize::MAX),
            vec![generator_fn],
        );
        let class = value::class_new_full(
            "D".to_string(),
            NONE,
            Vec::new(),
            vec![("f".to_string(), wrapper)],
        );
        assert!(matches!(
            value::class_lookup(class, "f"),
            Some(value::ClassEntry::Attr(_))
        ));
        let instance = value::instance_new(class);

        let pairs = [string("ref"), int(1)];
        let manager = call_kw(
            instance,
            b"f".as_ptr(),
            1,
            0,
            std::ptr::null(),
            1,
            pairs.as_ptr(),
        );
        assert!(!crate::exc::pending(), "{}", message());
        let gen = value::instance_attr(manager, "gen").expect("manager stores the call result");
        let slots = value::as_tuple(gen).expect("generator call result");
        assert_eq!(slots[0], instance);
        assert_eq!(slots[1], int(1));
    }

    #[test]
    fn generator_keyword_binding_creates_a_fiber() {
        reset();
        // A generator with a keyword-capable signature: the runtime binder
        // fills the slots, and the call must create the suspended fiber
        // through the full-entry trampoline instead of reporting
        // "does not accept keyword arguments".
        let generator_fn = value::function_new_with_flags(
            keyword_pair as *const () as usize,
            2,
            "f".to_string(),
            value::FUNCTION_FLAG_GENERATOR,
        );
        value::function_set_signature(
            generator_fn,
            vec![
                value::ParamMeta {
                    name: "self".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
                value::ParamMeta {
                    name: "ref".to_string(),
                    kind: ParamKind::KwOnly,
                    default: None,
                },
            ],
        );
        value::function_set_full_entry(generator_fn, keyword_pair as *const () as usize);
        let pairs = [string("ref"), int(1)];
        let created =
            crate::builtins::call_kw(generator_fn, 1, [int(0)].as_ptr(), 1, pairs.as_ptr());
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(value::type_name(created), "generator");
    }

    #[test]
    fn bound_methods_expose_func_and_self() {
        reset();
        let (_, make, _) = method("make", 1, MethodKind::Classmethod);
        let (_, value_fn, _) = method("value", 1, MethodKind::Normal);
        let class = value::class_new_full(
            "BaseModel_".to_string(),
            NONE,
            vec![
                ("make".to_string(), make, MethodKind::Classmethod),
                ("value".to_string(), value_fn, MethodKind::Normal),
            ],
            Vec::new(),
        );
        let instance = value::instance_new(class);

        // Classmethod read: `BaseModel_.make.__func__` is the function and
        // `.__self__` the class (pydantic compares the function by identity).
        let bound = getattr(class, b"make".as_ptr(), 4);
        assert_eq!(getattr(bound, b"__func__".as_ptr(), 8), make);
        assert_eq!(getattr(bound, b"__self__".as_ptr(), 8), class);
        assert_eq!(text(getattr(bound, b"__name__".as_ptr(), 8)), "make");
        assert_eq!(text(getattr(bound, b"__qualname__".as_ptr(), 12)), "make");
        assert!(!crate::exc::pending(), "{}", message());

        // Instance method read binds the instance.
        let bound = getattr(instance, b"value".as_ptr(), 5);
        assert_eq!(getattr(bound, b"__func__".as_ptr(), 8), value_fn);
        assert_eq!(getattr(bound, b"__self__".as_ptr(), 8), instance);
        assert!(!crate::exc::pending(), "{}", message());

        // A dynamically stored `classmethod(...)` descriptor reports the same
        // metadata through its class-bound partial.
        let namespace = dict(&[(string("make"), value::classmethod_new(make))]);
        let arguments = [string("Dynamic"), tuple(&[]), NONE, namespace];
        let dynamic = crate::builtins::call_builtin(
            hydro_ir::Builtin::ClassFromNamespace,
            4,
            arguments.as_ptr(),
        );
        let bound = getattr(dynamic, b"make".as_ptr(), 4);
        assert_eq!(getattr(bound, b"__func__".as_ptr(), 8), make);
        assert_eq!(getattr(bound, b"__self__".as_ptr(), 8), dynamic);
        assert!(!crate::exc::pending(), "{}", message());

        // A staticmethod read exposes the wrapped function identity through
        // `__func__` as well (the runtime keeps a bound value for it).
        let helper = value::function_new(
            first_argument as *const () as usize,
            1,
            "helper".to_string(),
        );
        let with_static = value::class_new_full(
            "S".to_string(),
            NONE,
            vec![("helper".to_string(), helper, MethodKind::Staticmethod)],
            Vec::new(),
        );
        let bound = getattr(with_static, b"helper".as_ptr(), 6);
        assert_eq!(getattr(bound, b"__func__".as_ptr(), 8), helper);
        assert!(!crate::exc::pending(), "{}", message());
    }

    #[test]
    fn function_values_expose_a_callable_dunder_call() {
        reset();
        let (_, function, _) = method("identity", 1, MethodKind::Normal);
        let call = getattr(function, b"__call__".as_ptr(), 8);
        assert_eq!(call, function);
        assert!(!crate::exc::pending(), "{}", message());
        let argument = [int(7)];
        assert_eq!(
            crate::builtins::call(call, 1, argument.as_ptr()),
            int(7),
            "`f.__call__(x)` invokes `f(x)`"
        );
        assert!(!crate::exc::pending(), "{}", message());
    }

    #[test]
    fn builtin_types_expose_builtin_metadata() {
        reset();
        // Class view (`value.__class__`): `__module__` is `builtins` for the
        // cached type classes and the names/mro/doc stay available.
        for (probe, name) in [
            (string("x"), "str"),
            (int(1), "int"),
            (list(&[]), "list"),
            (dict(&[]), "dict"),
        ] {
            let class = value::type_class(probe);
            assert_eq!(
                text(getattr(class, b"__module__".as_ptr(), 10)),
                "builtins",
                "{name}"
            );
            assert_eq!(text(getattr(class, b"__name__".as_ptr(), 8)), name);
            assert_eq!(text(getattr(class, b"__qualname__".as_ptr(), 12)), name);
            assert!(value::as_str(getattr(class, b"__doc__".as_ptr(), 7)).is_some());
            assert!(value::as_tuple(getattr(class, b"__mro__".as_ptr(), 7)).is_some());
            assert!(!crate::exc::pending(), "{name}: {}", message());
        }
        // Spelling view: `str.__module__`, `int.__module__`, `list.__module__`.
        for builtin in [
            hydro_ir::Builtin::Str,
            hydro_ir::Builtin::Int,
            hydro_ir::Builtin::List,
        ] {
            let spelling = value::builtin_function_new(builtin);
            assert_eq!(
                text(getattr(spelling, b"__module__".as_ptr(), 10)),
                "builtins"
            );
            assert_eq!(
                text(getattr(spelling, b"__name__".as_ptr(), 8)),
                builtin.name()
            );
            assert_eq!(
                text(getattr(spelling, b"__qualname__".as_ptr(), 12)),
                builtin.name()
            );
            assert!(value::as_str(getattr(spelling, b"__doc__".as_ptr(), 7)).is_some());
            assert!(!crate::exc::pending(), "{}", message());
        }
        // A user class with no docstring reports None, not AttributeError.
        let plain = value::class_new("Plain".to_string(), NONE, Vec::new());
        assert_eq!(getattr(plain, b"__doc__".as_ptr(), 7), NONE);
        assert!(!crate::exc::pending());
    }

    #[test]
    fn builtin_instances_inherit_type_doc() {
        reset();
        // CPython resolves `instance.__doc__` through the type. Builtin
        // scalars have no instance dictionary, so the lookup must fall back
        // to the cached type's doc instead of raising `AttributeError`.
        for probe in [string("x"), int(1), TRUE, NONE, list(&[]), dict(&[])] {
            let doc = getattr(probe, b"__doc__".as_ptr(), 7);
            assert!(
                value::as_str(doc).is_some_and(|text| !text.is_empty()),
                "__doc__ missing for {}",
                value::type_name(probe)
            );
            assert!(!crate::exc::pending());
        }
        // Arbitrary missing attributes still raise.
        let missing = getattr(string("x"), b"nope".as_ptr(), 4);
        assert_eq!(missing, NONE);
        assert_eq!(
            crate::exc::pending_tag(),
            i64::from(crate::exc::ATTRIBUTE_ERROR)
        );
        let _ = crate::exc::clear();
    }

    #[test]
    fn user_function_and_method_docstrings_are_metadata() {
        reset();
        // Plain function: the docstring slot is `None` until codegen attaches
        // the definition's leading string statement.
        let plain =
            value::function_new(first_argument as *const () as usize, 1, "plain".to_string());
        assert_eq!(getattr(plain, b"__doc__".as_ptr(), 7), NONE);
        value::function_set_doc(plain, "plain doc");
        assert_eq!(text(getattr(plain, b"__doc__".as_ptr(), 7)), "plain doc");

        // Nested function: same function-value surface, independent slot.
        let nested = value::function_new(
            first_argument as *const () as usize,
            1,
            "outer.inner".to_string(),
        );
        value::function_set_doc(nested, "nested doc");
        assert_eq!(text(getattr(nested, b"__doc__".as_ptr(), 7)), "nested doc");

        // Class method: `C.method.__doc__` and the bound method's
        // `C().method.__doc__` both report the underlying function slot.
        let method = value::function_new(
            first_argument as *const () as usize,
            2,
            "C.method".to_string(),
        );
        value::function_set_doc(method, "method doc");
        // Root the values that cross class creation: they live on the Rust
        // stack, which the collector does not scan.
        let class_doc = string("class doc");
        let class_values = crate::heap::root_values(&[method, class_doc]);
        let class = value::class_new_full(
            "C".to_string(),
            value::object_class(),
            vec![("method".to_string(), method, MethodKind::Normal)],
            vec![("__doc__".to_string(), class_doc)],
        );
        crate::heap::release_roots(class_values);
        let class_root = crate::heap::root_values(&[class]);
        assert_eq!(text(getattr(class, b"__doc__".as_ptr(), 7)), "class doc");
        let unbound = getattr(class, b"method".as_ptr(), 6);
        assert_eq!(text(getattr(unbound, b"__doc__".as_ptr(), 7)), "method doc");
        let instance = value::instance_new(class);
        let bound = getattr(instance, b"method".as_ptr(), 6);
        assert_eq!(text(getattr(bound, b"__doc__".as_ptr(), 7)), "method doc");
        crate::heap::release_roots(class_root);

        // A function with no leading string statement keeps `None`, and a
        // class without a docstring reports `None` too.
        let undocumented = value::function_new(
            first_argument as *const () as usize,
            1,
            "undocumented".to_string(),
        );
        assert_eq!(getattr(undocumented, b"__doc__".as_ptr(), 7), NONE);
        let plain_class = value::class_new("Plain".to_string(), NONE, Vec::new());
        assert_eq!(getattr(plain_class, b"__doc__".as_ptr(), 7), NONE);
        assert!(!crate::exc::pending(), "{}", message());
    }

    #[test]
    fn getattr_falls_back_to_class_getattr() {
        reset();
        // `__getattr__` receives the missing attribute name.
        let fallback = value::function_new(
            second_argument as *const () as usize,
            2,
            "__getattr__".to_string(),
        );
        let class = value::class_new_full(
            "Fallback".to_string(),
            NONE,
            vec![("__getattr__".to_string(), fallback, MethodKind::Normal)],
            Vec::new(),
        );
        let instance = value::instance_new(class);
        assert_eq!(text(getattr(instance, b"missing".as_ptr(), 7)), "missing");
        assert!(!crate::exc::pending(), "{}", message());

        // The default slot does not consult `__getattr__`.
        let object = value::object_class();
        crate::exc::clear();
        invoke(object, "__getattribute__", &[instance, string("missing")]);
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
        crate::exc::clear();
    }

    /// Returns its second argument: a stand-in for `__getattr__(self, name)`.
    extern "C" fn second_argument(args: *const i64) -> i64 {
        // SAFETY: wrappers created with arity 2 are called with two arguments.
        unsafe { *args.add(1) }
    }

    #[test]
    fn classmethod_and_staticmethod_proxy_the_wrapped_function() {
        reset();
        let func = value::function_new(first_argument as *const () as usize, 1, "func".to_string());
        // Give the function concrete provenance; the proxies must report this
        // very object, not a second string with the same contents.
        let root = crate::heap::root_values(&[func]);
        let module = value::str_alloc("hydro_test".to_string());
        crate::heap::push_scoped_root(module);
        value::function_set_module(func, module);
        let class_method = value::classmethod_new(func);
        let static_method = value::staticmethod_new(func);
        let wrappers = crate::heap::root_values(&[class_method, static_method]);

        for wrapper in [class_method, static_method] {
            // CPython's descriptor exposes the wrapped callable directly.
            assert_eq!(getattr(wrapper, b"__func__".as_ptr(), 8), func);
            assert_eq!(getattr(wrapper, b"__wrapped__".as_ptr(), 11), func);
            // `__module__`/`__qualname__`/`__name__`/`__doc__` and
            // `__annotations__` are proxied, so the wrapper and the function
            // report the very same objects.
            for attr in [
                "__module__",
                "__qualname__",
                "__name__",
                "__doc__",
                "__annotations__",
            ] {
                assert_eq!(
                    getattr(wrapper, attr.as_ptr(), attr.len()),
                    getattr(func, attr.as_ptr(), attr.len()),
                    "descriptor must proxy {attr}"
                );
                assert!(!crate::exc::pending(), "{}", message());
            }
        }
        // `repr` renders the wrapped callable's own repr.
        assert_eq!(
            value::repr(class_method),
            format!("<classmethod({})>", value::repr(func))
        );
        assert_eq!(
            value::repr(static_method),
            format!("<staticmethod({})>", value::repr(func))
        );
        crate::heap::release_roots(wrappers);
        crate::heap::release_roots(root);
    }

    #[test]
    fn compiled_method_calls_fall_back_to_class_getattr() {
        reset();
        /// Returns 42 whatever it receives: the callable `__getattr__` hands
        /// back for a missing name.
        extern "C" fn answer(_args: *const i64) -> i64 {
            value::encode_int(42).expect("representable")
        }
        // `__getattr__` returns its receiver; the receiver's `__call__` then
        // answers 42, proving the compiled method call resolved through the
        // hook and called its result.
        let fallback = value::function_new(
            first_argument as *const () as usize,
            2,
            "__getattr__".to_string(),
        );
        let call_hook =
            value::function_new(answer as *const () as usize, 1, "__call__".to_string());
        let real =
            value::function_new(second_argument as *const () as usize, 2, "real".to_string());
        let roots = crate::heap::root_values(&[fallback, call_hook, real]);
        let class = value::class_new_full(
            "CompiledFallback".to_string(),
            NONE,
            vec![
                ("__getattr__".to_string(), fallback, MethodKind::Normal),
                ("__call__".to_string(), call_hook, MethodKind::Normal),
                ("real".to_string(), real, MethodKind::Normal),
            ],
            Vec::new(),
        );
        let class_root = crate::heap::root_values(&[class]);
        let instance = value::instance_new(class);

        // A missing name reaches `__getattr__`, whose result is called.
        assert_eq!(invoke(instance, "missing", &[]), int(42));
        assert!(!crate::exc::pending(), "{}", message());
        // A name the class really defines never runs the hook.
        assert_eq!(invoke(instance, "real", &[int(9)]), int(9));
        assert!(!crate::exc::pending(), "{}", message());

        crate::heap::release_roots(class_root);
        crate::heap::release_roots(roots);
    }

    #[test]
    fn type_new_forwards_class_header_keywords_to_init_subclass() {
        reset();
        // `type.__new__(mcls, name, bases, ns, extra=1)` forwards `extra` to
        // the nearest `__init_subclass__`; the inherited `object` hook rejects
        // it with CPython's message instead of silently dropping the keyword.
        let namespace = value::dict_new(Vec::new());
        let bases = value::tuple_new(vec![value::object_class()]);
        let name = string("Derived");
        let roots = crate::heap::root_values(&[namespace, bases, name]);
        let created = value::type_new_with_keywords(
            NONE,
            name,
            bases,
            namespace,
            &[("extra".to_string(), int(1))],
        );
        assert_eq!(created, NONE);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "Derived.__init_subclass__() takes no keyword arguments"
        );
        // The caller's namespace is copied, never mutated by the channel.
        assert!(value::as_dict(namespace).is_some_and(<[(i64, i64)]>::is_empty));
        crate::exc::clear();

        // The reserved `typing` keyword is accepted, and the hidden channel
        // entry never becomes a class attribute of that name.
        let namespace = value::dict_new(vec![(string("x"), int(5))]);
        let bases = value::tuple_new(vec![value::object_class()]);
        let name = string("Rooted");
        crate::heap::release_roots(roots);
        let roots = crate::heap::root_values(&[namespace, bases, name]);
        let created = value::type_new_with_keywords(
            NONE,
            name,
            bases,
            namespace,
            &[("_root".to_string(), TRUE)],
        );
        assert!(value::as_class(created).is_some());
        let created_root = crate::heap::root_values(&[created]);
        assert!(!crate::exc::pending(), "{}", message());
        assert!(value::class_own_lookup(created, "\0class_kw:_root").is_none());
        assert!(matches!(
            value::class_own_lookup(created, "x"),
            Some(value::ClassEntry::Attr(five)) if five == int(5)
        ));
        crate::heap::release_roots(created_root);
        crate::heap::release_roots(roots);
    }

    #[test]
    fn class_repr_uses_the_class_module_and_qualname() {
        reset();
        let module = string("pkg.mod");
        let qualname = string("Outer.Inner");
        let roots = crate::heap::root_values(&[module, qualname]);
        let class = value::class_new_full(
            "Inner".to_string(),
            NONE,
            Vec::new(),
            vec![
                ("__module__".to_string(), module),
                ("__qualname__".to_string(), qualname),
            ],
        );
        crate::heap::release_roots(roots);
        let class_roots = crate::heap::root_values(&[class]);
        assert_eq!(value::repr(class), "<class 'pkg.mod.Outer.Inner'>");
        assert_eq!(value::to_string(class), "<class 'pkg.mod.Outer.Inner'>");

        // A `builtins` module is suppressed, exactly like `type_repr`.
        let module = string("builtins");
        let roots = crate::heap::root_values(&[module]);
        let builtin = value::class_new_full(
            "Thing".to_string(),
            NONE,
            Vec::new(),
            vec![("__module__".to_string(), module)],
        );
        crate::heap::release_roots(roots);
        let builtin_roots = crate::heap::root_values(&[builtin]);
        assert_eq!(value::repr(builtin), "<class 'Thing'>");
        crate::heap::release_roots(builtin_roots);
        crate::heap::release_roots(class_roots);
    }

    #[test]
    fn class_name_assignment_renames_the_class() {
        reset();
        // `_TypedDictMeta` allocates under the placeholder name and renames
        // the result immediately, so the writable slot must win over the
        // frozen definition name.
        let base = value::class_new("TypedDict".to_string(), NONE, Vec::new());
        let class = value::class_new("Protocol".to_string(), base, Vec::new());
        assert_eq!(value::class_display_name(class), Some("Protocol"));
        assert_eq!(value::repr(class), "<class 'Protocol'>");

        assert_eq!(
            super::setattr(class, b"__name__".as_ptr(), 8, string("ConfigDict")),
            NONE
        );
        assert!(!crate::exc::pending());
        assert_eq!(value::class_display_name(class), Some("ConfigDict"));
        assert_eq!(text(getattr(class, b"__name__".as_ptr(), 8)), "ConfigDict");
        // An unassigned `__qualname__` follows the renamed class.
        assert_eq!(
            text(getattr(class, b"__qualname__".as_ptr(), 12)),
            "ConfigDict"
        );
        assert_eq!(value::repr(class), "<class 'ConfigDict'>");
        assert_eq!(value::to_string(class), "<class 'ConfigDict'>");

        assert_eq!(
            super::setattr(
                class,
                b"__qualname__".as_ptr(),
                12,
                string("Outer.ConfigDict")
            ),
            NONE
        );
        assert_eq!(
            text(getattr(class, b"__qualname__".as_ptr(), 12)),
            "Outer.ConfigDict"
        );
        assert_eq!(
            value::class_display_name(class),
            Some("ConfigDict"),
            "`__name__` is independent of `__qualname__`"
        );

        // Non-string names are rejected like `type.__name__`'s setter.
        super::setattr(class, b"__name__".as_ptr(), 8, int(1));
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "__name__ must be set to a string object");
        crate::exc::clear();
        assert_eq!(value::class_display_name(class), Some("ConfigDict"));
    }

    extern "C" fn annotated_value(_args: *const i64) -> i64 {
        dict(&[(string("x"), int(1))])
    }

    #[test]
    fn class_annotations_are_evaluated_from_annotate() {
        reset();
        let annotate = value::function_new_with_flags(
            annotated_value as *const () as usize,
            1,
            "annotate".to_string(),
            0,
        );
        let roots = crate::heap::root_values(&[annotate]);
        let class = value::class_new("Protocol".to_string(), NONE, Vec::new());
        let class_roots = crate::heap::root_values(&[class]);
        value::class_set_attr(class, "__annotate__".to_string(), annotate);

        // `Cls.__annotations__` evaluates the PEP 649 callable and caches the
        // mapping on the class; the class's own `__annotate__` slot reports
        // the callable, while a class without one reports `None`.
        let annotations = getattr(class, b"__annotations__".as_ptr(), 15);
        assert!(!crate::exc::pending());
        assert_eq!(value::repr(annotations), "{'x': 1}");
        assert!(matches!(
            value::class_own_lookup(class, "__annotations__"),
            Some(value::ClassEntry::Attr(cached)) if cached == annotations
        ));
        assert_eq!(getattr(class, b"__annotations__".as_ptr(), 15), annotations);
        assert_eq!(getattr(class, b"__annotate__".as_ptr(), 12), annotate);

        let plain = value::class_new("Plain".to_string(), NONE, Vec::new());
        assert_eq!(
            getattr(plain, b"__annotate__".as_ptr(), 12),
            NONE,
            "a class without annotations reports `__annotate__ = None`"
        );
        // Annotations are per-class; a subclass never sees its base's mapping.
        let child = value::class_new("Child".to_string(), class, Vec::new());
        let child_roots = crate::heap::root_values(&[child]);
        let child_annotations = getattr(child, b"__annotations__".as_ptr(), 15);
        assert!(value::as_dict(child_annotations).is_some_and(<[(i64, i64)]>::is_empty));
        assert!(!crate::exc::pending());

        crate::heap::release_roots(child_roots);
        crate::heap::release_roots(class_roots);
        crate::heap::release_roots(roots);
    }

    #[test]
    fn exception_attributes_resolve_through_getattr_and_hasattr() {
        reset();
        let raised =
            crate::exc::exception_value(crate::exc::VALUE_ERROR, "boom", vec!["boom".to_string()]);

        let args = getattr(raised, b"args".as_ptr(), 4);
        assert_eq!(value::to_string(args), "('boom',)");
        // Unset `__cause__`/`__context__` are `None`; there is no traceback
        // object, so `__traceback__` is `None` too.
        assert_eq!(getattr(raised, b"__cause__".as_ptr(), 9), NONE);
        assert_eq!(getattr(raised, b"__context__".as_ptr(), 11), NONE);
        assert_eq!(getattr(raised, b"__traceback__".as_ptr(), 13), NONE);
        assert_eq!(getattr(raised, b"__suppress_context__".as_ptr(), 20), FALSE);
        assert_eq!(
            getattr(raised, b"__class__".as_ptr(), 9),
            crate::exc::exception_class(crate::exc::VALUE_ERROR)
        );
        assert!(!crate::exc::pending());

        // `hasattr` reports the surface without leaking an AttributeError.
        assert_eq!(super::hasattr(raised, b"args".as_ptr(), 4), TRUE);
        assert_eq!(super::hasattr(raised, b"__cause__".as_ptr(), 9), TRUE);
        assert_eq!(super::hasattr(raised, b"missing".as_ptr(), 7), FALSE);
        assert!(!crate::exc::pending());

        // Reading an unknown name still raises AttributeError.
        assert_eq!(getattr(raised, b"missing".as_ptr(), 7), NONE);
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
        crate::exc::init();
    }

    #[test]
    fn std_stream_methods_write_flush_and_report_a_tty() {
        reset();
        let stdout = value::std_stream_new(1);
        assert_eq!(invoke(stdout, "write", &[string("")]), int(0));
        assert_eq!(invoke(stdout, "flush", &[]), NONE);
        let tty = invoke(stdout, "isatty", &[]);
        assert!(tty == TRUE || tty == FALSE);
        assert!(!crate::exc::pending());

        // The stderr stream shares the same method surface.
        let stderr = value::std_stream_new(2);
        assert_eq!(invoke(stderr, "write", &[string("")]), int(0));
        assert_eq!(invoke(stderr, "flush", &[]), NONE);

        // Non-string writes and closed-stream operations are rejected.
        reset();
        let stdout = value::std_stream_new(1);
        assert_eq!(invoke(stdout, "write", &[int(1)]), NONE);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "write() argument must be str, not int");

        reset();
        let stdout = value::std_stream_new(1);
        assert_eq!(invoke(stdout, "close", &[]), NONE);
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
    }

    #[test]
    fn std_stream_reconfigure_and_attribute_surface() {
        reset();
        let stdout = value::std_stream_new(1);
        // `hasattr(sys.stdout, "reconfigure")` decides preflight's
        // compatibility branch, so the attribute must resolve as a method.
        assert_eq!(super::hasattr(stdout, b"reconfigure".as_ptr(), 11), TRUE);
        assert_eq!(
            value::as_str(getattr(stdout, b"encoding".as_ptr(), 8)),
            Some("utf-8")
        );
        assert_eq!(
            value::as_str(getattr(stdout, b"errors".as_ptr(), 6)),
            Some("strict")
        );
        assert!(!crate::exc::pending());

        // `sys.stdout.buffer` is the binary view over the same descriptor;
        // repeated reads return the same cached object and it is writable.
        let buffer = getattr(stdout, b"buffer".as_ptr(), 6);
        assert!(!crate::exc::pending());
        let buffer_file = value::as_file(buffer).expect("binary buffer");
        assert!(buffer_file.binary());
        assert_eq!(buffer_file.mode(), 'w');
        assert_eq!(buffer_file.path(), "<stdout>");
        assert_eq!(getattr(stdout, b"buffer".as_ptr(), 6), buffer);
        let stdin_buffer = getattr(value::std_stream_new(0), b"buffer".as_ptr(), 6);
        let stdin_file = value::as_file(stdin_buffer).expect("binary stdin buffer");
        assert!(stdin_file.binary());
        assert_eq!(stdin_file.mode(), 'r');
        assert_eq!(stdin_file.path(), "<stdin>");

        // The keyword binder pads omitted slots with `NONE`; `errors` is
        // recorded and observable through the attribute.
        assert_eq!(
            invoke(stdout, "reconfigure", &[NONE, string("replace")]),
            NONE
        );
        assert!(!crate::exc::pending());
        assert_eq!(
            value::as_str(getattr(stdout, b"errors".as_ptr(), 6)),
            Some("replace")
        );

        // A non-UTF-8 codec is reported instead of silently ignored.
        assert_eq!(invoke(stdout, "reconfigure", &[string("latin-1")]), NONE);
        assert_eq!(error_tag(), crate::exc::NOT_IMPLEMENTED_ERROR as i64);
        assert_eq!(
            message(),
            "TextIOWrapper.reconfigure: only UTF-8 is supported"
        );

        // `\r\n` is the only non-empty multi-character newline CPython takes.
        reset();
        let stdout = value::std_stream_new(1);
        assert_eq!(
            invoke(stdout, "reconfigure", &[NONE, NONE, string("\r\n")]),
            NONE
        );
        assert!(!crate::exc::pending());
        assert_eq!(
            invoke(stdout, "reconfigure", &[NONE, NONE, string("x")]),
            NONE
        );
        assert_eq!(error_tag(), crate::exc::VALUE_ERROR as i64);
    }

    #[test]
    fn std_stream_fileno_and_read_surface() {
        // `fileno` reports the standard descriptor; stdin flushes as a no-op
        // and reports a (possibly false) tty without consuming input.
        reset();
        let stdin = value::std_stream_new(0);
        assert_eq!(invoke(stdin, "fileno", &[]), int(0));
        assert_eq!(invoke(stdin, "flush", &[]), NONE);
        let tty = invoke(stdin, "isatty", &[]);
        assert!(tty == TRUE || tty == FALSE);
        assert!(!crate::exc::pending());

        // Each error case starts from a fresh heap so the stream handle stays
        // valid.
        reset();
        assert_eq!(invoke(value::std_stream_new(1), "fileno", &[]), int(1));
        reset();
        assert_eq!(invoke(value::std_stream_new(2), "fileno", &[]), int(2));

        // Writing to stdin is rejected like CPython's `UnsupportedOperation`.
        reset();
        let stdin = value::std_stream_new(0);
        assert_eq!(invoke(stdin, "write", &[string("")]), NONE);
        assert_eq!(error_tag(), crate::exc::OS_ERROR as i64);
        assert_eq!(message(), "write: stream is not writable");

        // Reading is not attempted against the interactive stdin; the output
        // streams reject it with `OSError` like `io.UnsupportedOperation`.
        reset();
        let stdout = value::std_stream_new(1);
        assert_eq!(invoke(stdout, "readline", &[]), NONE);
        assert_eq!(error_tag(), crate::exc::OS_ERROR as i64);
        assert_eq!(message(), "readline: stream is not readable");

        reset();
        let stdout = value::std_stream_new(2);
        assert_eq!(invoke(stdout, "read", &[]), NONE);
        assert_eq!(error_tag(), crate::exc::OS_ERROR as i64);
        assert_eq!(message(), "read: stream is not readable");

        reset();
        let stdout = value::std_stream_new(1);
        assert_eq!(invoke(stdout, "read", &[int(-1)]), NONE);
        assert_eq!(error_tag(), crate::exc::OS_ERROR as i64);

        // A non-integer size is a `TypeError`, checked before readability.
        reset();
        let stdout = value::std_stream_new(1);
        assert_eq!(invoke(stdout, "read", &[string("x")]), NONE);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "read() argument must be an integer, not str");

        // Arity is enforced per method.
        reset();
        let stdin = value::std_stream_new(0);
        assert_eq!(invoke(stdin, "fileno", &[int(1)]), NONE);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        reset();
        let stdin = value::std_stream_new(0);
        assert_eq!(invoke(stdin, "readline", &[int(1)]), NONE);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        reset();
        let stdin = value::std_stream_new(0);
        assert_eq!(invoke(stdin, "read", &[int(1), int(2)]), NONE);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
    }

    #[test]
    fn delete_attr_removes_instance_and_class_attributes() {
        reset();
        let class = value::class_new("Thing".to_string(), NONE, Vec::new());
        let instance = value::instance_new(class);
        value::instance_setattr(instance, "value".to_string(), int(7));
        assert_eq!(getattr(instance, "value".as_ptr(), 5), int(7));
        assert!(!crate::exc::pending());

        assert_eq!(delete_attr(instance, "value".as_ptr(), 5), NONE);
        assert!(!crate::exc::pending());
        assert_eq!(getattr(instance, "value".as_ptr(), 5), NONE);
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
        assert_eq!(message(), "'Thing' object has no attribute 'value'");
        crate::exc::clear();

        // Deleting the same attribute twice reports the missing name.
        assert_eq!(delete_attr(instance, "value".as_ptr(), 5), NONE);
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
        crate::exc::clear();

        // Class namespaces accept runtime assignment, visible to instances.
        assert_eq!(super::setattr(class, "value".as_ptr(), 5, int(9)), NONE);
        assert!(!crate::exc::pending());
        assert_eq!(getattr(class, "value".as_ptr(), 5), int(9));
        assert_eq!(getattr(instance, "value".as_ptr(), 5), int(9));
        assert_eq!(delete_attr(class, "value".as_ptr(), 5), NONE);
        assert!(!crate::exc::pending());
        assert_eq!(getattr(instance, "value".as_ptr(), 5), NONE);
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
        crate::exc::clear();

        // Deleting a name that the class never had reports CPython's
        // type-object AttributeError.
        assert_eq!(delete_attr(class, "value".as_ptr(), 5), NONE);
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
        assert_eq!(message(), "type object 'Thing' has no attribute 'value'");
        crate::exc::clear();

        // Non-instance receivers report AttributeError.
        assert_eq!(delete_attr(int(1), "value".as_ptr(), 5), NONE);
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
    }

    #[test]
    fn builtin_descriptor_values_bind_like_python() {
        reset();
        let entry = |name: &str, arity: usize| {
            value::function_new(
                first_argument as *const () as usize,
                arity,
                name.to_string(),
            )
        };
        let wrapped_class = value::class_new("Alias".to_string(), NONE, Vec::new());
        let cm_target = entry("cm", 1);
        let sm_target = entry("sm", 1);
        let pr_get = entry("pr", 1);
        let prw_get = entry("prw", 1);
        let prw_set = entry("prw_set", 2);
        assert_eq!(
            value::type_name(value::classmethod_new(sm_target)),
            "classmethod"
        );
        assert_eq!(
            value::type_name(value::staticmethod_new(sm_target)),
            "staticmethod"
        );
        assert_eq!(
            value::to_string(value::property_new(pr_get, NONE, NONE)),
            "<property object>"
        );
        let class = value::class_new_full(
            "Descriptors".to_string(),
            NONE,
            Vec::new(),
            vec![
                ("cm".to_string(), value::classmethod_new(cm_target)),
                ("sm".to_string(), value::staticmethod_new(sm_target)),
                ("pr".to_string(), value::property_new(pr_get, NONE, NONE)),
                (
                    "prw".to_string(),
                    value::property_new(prw_get, prw_set, NONE),
                ),
                (
                    "__class_getitem__".to_string(),
                    value::classmethod_new(wrapped_class),
                ),
            ],
        );
        let instance = value::instance_new(class);

        // classmethod binds the owner class, through the instance and the class.
        let bound = getattr(instance, b"cm".as_ptr(), 2);
        assert_eq!(crate::builtins::call(bound, 0, std::ptr::null()), class);
        let class_bound = getattr(class, b"cm".as_ptr(), 2);
        assert_eq!(
            crate::builtins::call(class_bound, 0, std::ptr::null()),
            class
        );

        // staticmethod returns its target unchanged on both accesses.
        assert_eq!(getattr(instance, b"sm".as_ptr(), 2), sm_target);
        assert_eq!(getattr(class, b"sm".as_ptr(), 2), sm_target);

        // property getter receives the instance; class access exposes the
        // property object itself.
        assert_eq!(getattr(instance, b"pr".as_ptr(), 2), instance);
        assert_eq!(
            value::to_string(getattr(class, b"pr".as_ptr(), 2)),
            "<property object>"
        );
        super::setattr(instance, b"pr".as_ptr(), 2, int(1));
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
        crate::exc::clear();

        // A property with a setter forwards the assigned value.
        assert_eq!(
            super::setattr(instance, b"prw".as_ptr(), 3, int(7)),
            instance
        );
        assert!(!crate::exc::pending());
        assert_eq!(getattr(instance, b"prw".as_ptr(), 3), instance);

        // `.getter/.setter/.deleter` derive new property objects.
        let pr_object = getattr(class, b"pr".as_ptr(), 2);
        let getter_arg = [pr_get];
        let derived_getter = call(pr_object, b"getter".as_ptr(), 6, 1, getter_arg.as_ptr());
        assert_eq!(value::type_name(derived_getter), "property");
        let setter_arg = [prw_set];
        let derived_setter = call(pr_object, b"setter".as_ptr(), 6, 1, setter_arg.as_ptr());
        assert_eq!(value::type_name(derived_setter), "property");
        assert!(value::class_set_attr(
            class,
            "derived".to_string(),
            derived_setter
        ));
        assert_eq!(
            super::setattr(instance, b"derived".as_ptr(), 7, int(3)),
            instance
        );
        assert!(!crate::exc::pending());

        // `classmethod(SomeClass)` (the `__class_getitem__ = classmethod(...)`
        // shape) binds the owner class as the first forwarded argument.
        let alias = getattr(
            instance,
            b"__class_getitem__".as_ptr(),
            b"__class_getitem__".len(),
        );
        match value::as_function(alias).map(|function| &function.body) {
            Some(value::FunctionBody::Partial { function, args, .. }) => {
                assert_eq!(*function, wrapped_class);
                assert_eq!(args.as_slice(), &[class]);
            }
            _ => panic!("classmethod(class) must produce a class-bound partial"),
        }
        // The binding helper relies on `partial_new` accepting a class target:
        // assert that invariant directly so a future special case cannot route
        // class targets away from the partial representation.
        let direct = value::partial_new(wrapped_class, vec![class]);
        match value::as_function(direct).map(|function| &function.body) {
            Some(value::FunctionBody::Partial { function, args, .. }) => {
                assert_eq!(*function, wrapped_class);
                assert_eq!(args.as_slice(), &[class]);
            }
            _ => panic!("partial_new must keep a class target as a partial"),
        }
        assert!(!crate::exc::pending());
    }

    #[test]
    fn type_dict_exposes_class_namespace_and_annotations() {
        reset();
        let type_builtin = value::builtin_function_new(hydro_ir::Builtin::Type);
        let read = |obj: i64, name: &str| getattr(obj, name.as_ptr(), name.len());

        let namespace = read(type_builtin, "__dict__");
        let entries = value::as_dict(namespace)
            .expect("type.__dict__ must be a real mapping")
            .to_vec();
        let entry = |name: &str| {
            entries
                .iter()
                .find(|(key, _)| value::as_str(*key) == Some(name))
                .map(|(_, value)| *value)
                .unwrap_or_else(|| panic!("type.__dict__ is missing {name}"))
        };

        // Every metaclass operation the `type` attribute surface exposes is a
        // callable entry in the namespace.
        for name in [
            "__new__",
            "__call__",
            "__subclasscheck__",
            "__instancecheck__",
            "__hash__",
            "__repr__",
            "__prepare__",
            "__getattribute__",
            "mro",
        ] {
            assert!(
                value::as_function(entry(name)).is_some(),
                "type.__dict__[{name}] must be callable"
            );
        }
        assert_eq!(text(entry("__name__")), "type");
        let mro = value::as_tuple(entry("__mro__")).expect("__mro__ must be a tuple");
        assert!(mro.iter().any(|&class| value::is_type_class(class)));

        // `__annotations__` is a getset descriptor, not the annotations dict.
        let descriptor = entry("__annotations__");
        assert_eq!(
            value::as_descriptor(descriptor).map(|state| state.kind),
            Some(value::DescriptorKind::TypeAnnotations)
        );
        assert_eq!(
            value::to_string(descriptor),
            "<attribute '__annotations__' of 'type' objects>"
        );

        // The namespace is stable across reads, like CPython's mappingproxy.
        assert_eq!(read(type_builtin, "__dict__"), namespace);
        assert!(!crate::exc::pending());
    }

    #[test]
    fn type_annotations_descriptor_gets_and_sets_class_annotations() {
        reset();
        let type_builtin = value::builtin_function_new(hydro_ir::Builtin::Type);
        let read = |obj: i64, name: &str| getattr(obj, name.as_ptr(), name.len());

        let namespace = read(type_builtin, "__dict__");
        let descriptor = value::as_dict(namespace)
            .expect("type.__dict__")
            .iter()
            .find(|(key, _)| value::as_str(*key) == Some("__annotations__"))
            .map(|(_, value)| *value)
            .expect("type.__dict__['__annotations__']");
        let getter = read(descriptor, "__get__");
        let setter = read(descriptor, "__set__");
        let get = |owner: i64| crate::builtins::call(getter, 1, [owner].as_ptr());

        // A class without annotations reports an empty dict that is created
        // once and reused, like CPython 3.10+.
        let bare = value::class_new("Bare".to_string(), NONE, Vec::new());
        let empty = get(bare);
        assert!(value::as_dict(empty).is_some_and(<[(i64, i64)]>::is_empty));
        assert_eq!(get(bare), empty, "the empty mapping must be stable");
        assert_eq!(read(bare, "__annotations__"), empty);

        // Annotations declared in the class body are returned unchanged.
        let declared = dict(&[(string("x"), int(1))]);
        let annotated = value::class_new_full(
            "Annotated".to_string(),
            NONE,
            Vec::new(),
            vec![("__annotations__".to_string(), declared)],
        );
        assert_eq!(get(annotated), declared);
        // The two-argument form `__get__(instance, owner)` uses the owner.
        assert_eq!(
            crate::builtins::call(getter, 2, [bare, annotated].as_ptr()),
            declared
        );

        // A non-class owner reports AttributeError instead of a fake mapping.
        crate::builtins::call(getter, 1, [int(1)].as_ptr());
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
        crate::exc::clear();

        // `__set__` replaces the class's mapping.
        let replacement = dict(&[(string("y"), int(2))]);
        assert_eq!(
            crate::builtins::call(setter, 2, [annotated, replacement].as_ptr()),
            NONE
        );
        assert_eq!(get(annotated), replacement);
        assert_eq!(read(annotated, "__annotations__"), replacement);
        assert!(!crate::exc::pending());

        // A non-dict value is rejected, like CPython's setter.
        crate::builtins::call(setter, 2, [annotated, int(1)].as_ptr());
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert!(message().contains("__annotations__ must be set to a dictionary"));
        crate::exc::clear();

        // `type.__annotations__` reads and writes the builtin's own mapping.
        let own = read(type_builtin, "__annotations__");
        assert!(value::as_dict(own).is_some_and(<[(i64, i64)]>::is_empty));
        assert_eq!(read(type_builtin, "__annotations__"), own);
        assert_eq!(
            super::setattr(type_builtin, b"__annotations__".as_ptr(), 15, replacement),
            NONE
        );
        assert_eq!(read(type_builtin, "__annotations__"), replacement);
        assert!(!crate::exc::pending());
    }

    #[test]
    fn range_index_is_a_one_argument_membership_search() {
        reset();
        let r = value::range_new(0, 10, 1);
        assert_eq!(invoke(r, "index", &[int(3)]), int(3));
        // A non-integer searches the sequence; equality decides membership
        // and the result is the member's position, never the comparison bool.
        assert_eq!(
            invoke(r, "index", &[value::float_new(3.0)]),
            int(3),
            "the float fallback must return the position"
        );
        invoke(r, "index", &[value::float_new(3.5)]);
        assert_eq!(error_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(message(), "sequence.index(x): x not in sequence");
        crate::exc::clear();
        invoke(r, "index", &[string("3")]);
        assert_eq!(message(), "sequence.index(x): x not in sequence");
        crate::exc::clear();

        // CPython's `range.index` takes exactly one argument (`METH_O`).
        invoke(r, "index", &[]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "range.index() takes exactly one argument (0 given)"
        );
        crate::exc::clear();
        invoke(r, "index", &[int(1), int(2)]);
        assert_eq!(
            message(),
            "range.index() takes exactly one argument (2 given)"
        );
        crate::exc::clear();

        // A big integer outside the tagged width can never be a member.
        let huge =
            value::bigint_new(num_bigint::BigInt::from(i64::MAX) + num_bigint::BigInt::from(1));
        invoke(r, "index", &[huge]);
        assert_eq!(error_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(message(), "range.index(x): x not in range");
        crate::exc::clear();

        // The attribute is a bound method and can be read and called.
        let bound = getattr(r, b"index".as_ptr(), 5);
        assert_eq!(crate::builtins::call(bound, 1, [int(7)].as_ptr()), int(7));
        assert!(!crate::exc::pending());
    }

    #[test]
    fn range_index_follows_membership_arithmetic() {
        reset();
        let ascending = value::range_new(0, 5, 1);
        assert_eq!(invoke(ascending, "index", &[int(0)]), int(0));
        assert_eq!(invoke(ascending, "index", &[int(4)]), int(4));
        invoke(ascending, "index", &[int(5)]);
        assert_eq!(error_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(message(), "range.index(x): x not in range");

        crate::exc::clear();
        let stepped = value::range_new(1, 10, 3);
        assert_eq!(invoke(stepped, "index", &[int(4)]), int(1));
        // Inside the bounds but off the progression: absent.
        invoke(stepped, "index", &[int(5)]);
        assert_eq!(error_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(message(), "range.index(x): x not in range");

        crate::exc::clear();
        let descending = value::range_new(1, -10, -3);
        assert_eq!(invoke(descending, "index", &[int(-5)]), int(2));
        invoke(descending, "index", &[int(-4)]);
        assert_eq!(message(), "range.index(x): x not in range");
        crate::exc::clear();
        assert!(!crate::exc::pending());
    }

    #[test]
    fn bytes_fromhex_decodes_ascii_hex_pairs() {
        reset();
        let bytes_type = value::builtin_function_new(hydro_ir::Builtin::Bytes);
        let decoded = invoke(bytes_type, "fromhex", &[string("00 0a 0B")]);
        assert_eq!(
            value::as_bytes(decoded).map(|bytes| bytes.to_vec()),
            Some(vec![0x00, 0x0a, 0x0b])
        );
        // Whitespace anywhere between pairs is ignored; the empty input and a
        // whitespace-only input decode to empty bytes.
        for source in [" 00\t0A\nff ", "000aff", "00  0a\nff"] {
            assert_eq!(
                value::as_bytes(invoke(bytes_type, "fromhex", &[string(source)]))
                    .map(|bytes| bytes.to_vec()),
                Some(vec![0x00, 0x0a, 0xff]),
                "source {source:?}"
            );
        }
        assert_eq!(
            value::as_bytes(invoke(bytes_type, "fromhex", &[string("  ")]))
                .map(|bytes| bytes.to_vec()),
            Some(Vec::new())
        );
        // Bytes-like input is decoded from its raw payload.
        let raw = value::bytes_new(b"000a".to_vec());
        assert_eq!(
            value::as_bytes(invoke(bytes_type, "fromhex", &[raw])).map(|bytes| bytes.to_vec()),
            Some(vec![0x00, 0x0a])
        );
        assert!(!crate::exc::pending());

        // A space inside a digit pair is an invalid character at its offset.
        invoke(bytes_type, "fromhex", &[string("0 0")]);
        assert_eq!(error_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(
            message(),
            "non-hexadecimal number found in fromhex() arg at position 1"
        );
        crate::exc::clear();
        invoke(bytes_type, "fromhex", &[string("0g")]);
        assert_eq!(
            message(),
            "non-hexadecimal number found in fromhex() arg at position 1"
        );
        crate::exc::clear();
        invoke(bytes_type, "fromhex", &[string("000")]);
        assert_eq!(
            message(),
            "fromhex() arg must contain an even number of hexadecimal digits"
        );
        crate::exc::clear();
        invoke(bytes_type, "fromhex", &[int(5)]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "fromhex() argument must be str or bytes-like, not int"
        );
        crate::exc::clear();
        invoke(bytes_type, "fromhex", &[string("00"), string("00")]);
        assert_eq!(
            message(),
            "bytes.fromhex() takes exactly one argument (2 given)"
        );
        crate::exc::clear();

        // The classmethod is an attribute of the builtin type value.
        let bound = getattr(bytes_type, b"fromhex".as_ptr(), 7);
        assert_eq!(
            value::as_bytes(crate::builtins::call(bound, 1, [string("ff")].as_ptr()))
                .map(|bytes| bytes.to_vec()),
            Some(vec![0xff])
        );
        assert!(!crate::exc::pending());
    }

    #[test]
    fn path_open_accepts_buffering_and_all_io_slots() {
        reset();
        // A missing file reaches `io.open`, proving the keyword was bound to
        // the `buffering` slot instead of being rejected.
        let path = value::path_new(format!("/hydro-path-open-probe-{}", std::process::id()));
        let mut args = Vec::new();
        let keywords = super::KeywordArgs {
            items: vec![("buffering".to_string(), int(-1))],
        };
        let _ = super::path_method_kw(path, "open", &mut args, &keywords);
        assert_eq!(error_tag(), crate::exc::FILE_NOT_FOUND_ERROR as i64);
        crate::exc::clear();

        // Five positional slots map onto mode, buffering, encoding, errors
        // and newline, matching `io.open`'s signature.
        invoke(path, "open", &[string("r"), int(-1), NONE, NONE, NONE]);
        assert_eq!(error_tag(), crate::exc::FILE_NOT_FOUND_ERROR as i64);
        crate::exc::clear();
        invoke(
            path,
            "open",
            &[string("r"), int(-1), NONE, NONE, NONE, NONE],
        );
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "open() takes at most 5 arguments (6 given)");
        crate::exc::clear();
        assert!(!crate::exc::pending());
    }

    #[test]
    fn int_from_bytes_accepts_integer_iterables() {
        reset();
        let int_type = value::builtin_function_new(hydro_ir::Builtin::Int);
        let big = string("big");
        let little = string("little");

        // list/tuple/range/set/mapping keys are all byte sources.
        let list_data = list(&[int(1), int(2), int(3)]);
        assert_eq!(
            invoke(int_type, "from_bytes", &[list_data, big]),
            int(0x01_02_03)
        );
        assert_eq!(
            invoke(int_type, "from_bytes", &[list_data, little]),
            int(0x03_02_01)
        );
        let tuple_data = tuple(&[int(1), int(2), int(3)]);
        assert_eq!(
            invoke(int_type, "from_bytes", &[tuple_data, big]),
            int(0x01_02_03)
        );
        let range_data = value::range_new(1, 4, 1);
        assert_eq!(
            invoke(int_type, "from_bytes", &[range_data, big]),
            int(0x01_02_03)
        );
        // Mapping iteration supplies keys, like CPython.
        let mapping = dict(&[(int(65), int(1))]);
        assert_eq!(invoke(int_type, "from_bytes", &[mapping, big]), int(65));

        // `map(lambda ...)` in pydantic materialises to a list here; the same
        // list also exercises the iterable conversion directly.
        let int_function = value::builtin_function_new(hydro_ir::Builtin::Int);
        let source = list(&[string("1"), string("2"), string("3")]);
        let mapped = crate::builtins::call_builtin(
            hydro_ir::Builtin::Map,
            2,
            [int_function, source].as_ptr(),
        );
        assert!(!crate::exc::pending());
        assert_eq!(
            invoke(int_type, "from_bytes", &[mapped, big]),
            int(0x01_02_03)
        );

        // Buffer operands keep working, and the empty iterable is zero.
        let raw = value::bytes_new(vec![1, 2, 3]);
        assert_eq!(invoke(int_type, "from_bytes", &[raw, big]), int(0x01_02_03));
        assert_eq!(invoke(int_type, "from_bytes", &[list(&[]), big]), int(0));
        // `signed=True` applies two's-complement sign extension.
        assert_eq!(
            super::int_from_bytes(&[list(&[int(0xff)]), big], &[("signed".to_string(), TRUE)],),
            int(-1)
        );
        assert!(!crate::exc::pending());

        // Element and operand diagnostics match CPython.
        invoke(int_type, "from_bytes", &[list(&[int(256)]), big]);
        assert_eq!(error_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(message(), "bytes must be in range(0, 256)");
        crate::exc::clear();
        invoke(int_type, "from_bytes", &[list(&[int(-1)]), big]);
        assert_eq!(message(), "bytes must be in range(0, 256)");
        crate::exc::clear();
        invoke(
            int_type,
            "from_bytes",
            &[list(&[value::float_new(1.0)]), big],
        );
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "'float' object cannot be interpreted as an integer"
        );
        crate::exc::clear();
        invoke(int_type, "from_bytes", &[value::float_new(1.0), big]);
        assert_eq!(message(), "cannot convert 'float' object to bytes");
        crate::exc::clear();
        invoke(int_type, "from_bytes", &[string("abc"), big]);
        assert_eq!(message(), "cannot convert 'str' object to bytes");
        crate::exc::clear();

        // `to_bytes` round-trips the same payload.
        assert_eq!(
            value::as_bytes(invoke(int(0x01_02_03), "to_bytes", &[int(3), big],))
                .map(|bytes| bytes.to_vec()),
            Some(vec![1, 2, 3])
        );
        assert!(!crate::exc::pending());
    }

    #[test]
    fn builtin_type_repr_is_stable_and_callable() {
        reset();
        let dict_builtin = value::builtin_function_new(hydro_ir::Builtin::Dict);
        let d = dict(&[(string("a"), int(1))]);
        let read = |obj: i64| getattr(obj, b"__repr__".as_ptr(), 8);
        let repr = read(dict_builtin);
        assert_eq!(read(dict_builtin), repr);
        // `pprint` dispatches on `type(object).__repr__` and compares it with
        // `is dict.__repr__`, so the class surface must return the same value.
        let dict_class = value::type_class(d);
        assert_eq!(read(dict_class), repr);
        assert_eq!(
            text(crate::builtins::call(repr, 1, [d].as_ptr())),
            "{'a': 1}",
            "the cached __repr__ callable must render the instance"
        );
        // The method-call lowering (`dict.__repr__(d)`) bypasses `getattr`
        // and dispatches the type-level slot directly.
        assert_eq!(
            text(invoke(dict_builtin, "__repr__", &[d])),
            "{'a': 1}",
            "dict.__repr__(d) must call the type-level repr slot"
        );
        assert_eq!(
            text(invoke(dict_class, "__repr__", &[d])),
            "{'a': 1}",
            "type(d).__repr__(d) must call the type-level repr slot"
        );
        // The wrapper is hashable, so it can key the dispatch table.
        let keyed = dict(&[(repr, int(7))]);
        assert_eq!(container::subscript(keyed, read(dict_builtin)), int(7));

        for (builtin, instance, rendered) in [
            (hydro_ir::Builtin::List, list(&[int(1), int(2)]), "[1, 2]"),
            (hydro_ir::Builtin::Str, string("a"), "'a'"),
            (hydro_ir::Builtin::Int, int(5), "5"),
        ] {
            let type_value = value::builtin_function_new(builtin);
            let method = read(type_value);
            assert_eq!(read(type_value), method);
            assert_eq!(read(value::type_class(instance)), method);
            assert_eq!(
                text(crate::builtins::call(method, 1, [instance].as_ptr())),
                rendered,
                "cached __repr__ for {builtin:?} must render {rendered}"
            );
        }

        // The function metadata surface is untouched.
        assert_eq!(text(getattr(dict_builtin, b"__name__".as_ptr(), 8)), "dict");
        assert_eq!(
            text(getattr(dict_builtin, b"__qualname__".as_ptr(), 12)),
            "dict"
        );
        assert!(!crate::exc::pending());

        // An unbound call without the instance reports the callable's arity
        // diagnostic.
        crate::builtins::call(repr, 0, std::ptr::null());
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "repr() takes exactly 1 argument(s) (0 given)");
        crate::exc::clear();
    }

    /// `function.__code__` reports CPython's argument-kind metadata, which
    /// `inspect.getargspec`/NumPy read while importing.
    #[test]
    fn function_code_reports_argument_kinds() {
        reset();
        let func =
            value::function_new(first_argument as *const () as usize, 2, "mixed".to_string());
        value::function_set_signature(
            func,
            vec![
                value::ParamMeta {
                    name: "only".to_string(),
                    kind: ParamKind::PosOnly,
                    default: None,
                },
                value::ParamMeta {
                    name: "plain".to_string(),
                    kind: ParamKind::Positional,
                    default: Some(NONE),
                },
                value::ParamMeta {
                    name: "rest".to_string(),
                    kind: ParamKind::VarArg,
                    default: None,
                },
                value::ParamMeta {
                    name: "flag".to_string(),
                    kind: ParamKind::KwOnly,
                    default: None,
                },
                value::ParamMeta {
                    name: "option".to_string(),
                    kind: ParamKind::KwOnly,
                    default: Some(NONE),
                },
                value::ParamMeta {
                    name: "extra".to_string(),
                    kind: ParamKind::KwArg,
                    default: None,
                },
            ],
        );
        let code = getattr(func, b"__code__".as_ptr(), 8);
        let read = |name: &[u8]| getattr(code, name.as_ptr(), name.len());
        assert_eq!(value::as_integer(read(b"co_argcount")), Some(2));
        assert_eq!(value::as_integer(read(b"co_posonlyargcount")), Some(1));
        assert_eq!(value::as_integer(read(b"co_kwonlyargcount")), Some(2));
        assert_eq!(value::as_integer(read(b"co_nlocals")), Some(6));
        // CO_OPTIMIZED | CO_NEWLOCALS | CO_VARARGS | CO_VARKEYWORDS.
        assert_eq!(value::as_integer(read(b"co_flags")), Some(0x0f));
        let names: Vec<&str> = value::as_tuple(read(b"co_varnames"))
            .expect("co_varnames is a tuple")
            .iter()
            .map(|name| value::as_str(*name).expect("varname is a string"))
            .collect();
        // CPython slot order: positionals, keyword-only, *args, **kwargs.
        assert_eq!(names, ["only", "plain", "flag", "option", "rest", "extra"]);
        assert!(!crate::exc::pending());

        // Generator functions carry CO_GENERATOR on top of the local flags.
        let generator = value::function_new_with_flags(
            first_argument as *const () as usize,
            0,
            "gen".to_string(),
            value::FUNCTION_FLAG_GENERATOR,
        );
        let gen_code = getattr(generator, b"__code__".as_ptr(), 8);
        assert_eq!(
            value::as_integer(getattr(gen_code, b"co_flags".as_ptr(), 8)),
            Some(0x23)
        );
        assert!(!crate::exc::pending());

        // A closure's leading capture slots are NUL-prefixed sentinels in the
        // attached signature; they are free variables, not arguments, so the
        // code object must not report them as parameters.
        let closure =
            value::function_new(first_argument as *const () as usize, 1, "closure".into());
        value::function_set_signature(
            closure,
            vec![
                value::ParamMeta {
                    name: "\u{0}capture0".to_string(),
                    kind: ParamKind::KwOnly,
                    default: Some(NONE),
                },
                value::ParamMeta {
                    name: "value".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
            ],
        );
        let closure_code = getattr(closure, b"__code__".as_ptr(), 8);
        let read = |name: &[u8]| getattr(closure_code, name.as_ptr(), name.len());
        assert_eq!(value::as_integer(read(b"co_argcount")), Some(1));
        assert_eq!(value::as_integer(read(b"co_kwonlyargcount")), Some(0));
        let closure_names: Vec<&str> = value::as_tuple(read(b"co_varnames"))
            .expect("co_varnames is a tuple")
            .iter()
            .map(|name| value::as_str(*name).expect("varname is a string"))
            .collect();
        assert_eq!(closure_names, ["value"]);
        assert!(!crate::exc::pending());
    }

    /// `function.__globals__` is the defining module's live namespace mapping,
    /// the value `doctest.DocTestFinder` compares against `module.__dict__`.
    #[test]
    fn function_globals_reports_module_namespace() {
        // The global store is process-wide: hold the runtime-state lock while
        // resetting it and asserting on this module's entries.
        let _heap_guard = crate::heap::heap_reset_test_guard();
        crate::core::globals::reset();
        crate::exc::init();
        let module = "methods_function_globals_probe";
        let func =
            value::function_new(first_argument as *const () as usize, 1, "probe".to_string());
        crate::heap::add_global_root(func);
        crate::core::globals::set(module, "marker", int(7));
        crate::core::globals::set(module, "probe", func);

        // The owner is recovered from the global store; the mapping is the
        // same live dict as `module.__dict__`, not a copy.
        let namespace = getattr(func, b"__globals__".as_ptr(), 11);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(namespace, crate::modules::module_dict(module));
        // dict surface: `get` for present and absent names, plus subscripting.
        assert_eq!(invoke(namespace, "get", &[string("probe")]), func);
        assert_eq!(invoke(namespace, "get", &[string("marker")]), int(7));
        assert_eq!(invoke(namespace, "get", &[string("absent")]), NONE);
        assert_eq!(
            invoke(namespace, "get", &[string("absent"), int(5)]),
            int(5)
        );
        // Writes through the mapping reach later module reads.
        container::dict_set(namespace, string("added"), int(9));
        assert_eq!(crate::core::globals::lookup(module, "added"), Some(int(9)));

        // An assigned `__module__` names the owner even when the value is not
        // bound in that module's namespace.
        let detached = value::function_new(
            first_argument as *const () as usize,
            1,
            "detached".to_string(),
        );
        crate::heap::add_global_root(detached);
        setattr(detached, b"__module__".as_ptr(), 10, string(module));
        assert_eq!(
            getattr(detached, b"__globals__".as_ptr(), 11),
            crate::modules::module_dict(module)
        );
        assert!(!crate::exc::pending(), "{}", message());

        // A local function with no reachable owner reports an empty namespace
        // rather than failing the whole introspection pass.
        let lone = value::function_new(first_argument as *const () as usize, 0, "lone".to_string());
        crate::heap::add_global_root(lone);
        let lone_globals = getattr(lone, b"__globals__".as_ptr(), 11);
        crate::heap::add_global_root(lone_globals);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(invoke(lone_globals, "get", &[string("marker")]), NONE);

        // Callables CPython never gives the slot keep raising AttributeError.
        let len = value::builtin_function_new(hydro_ir::Builtin::Len);
        let _ = getattr(len, b"__globals__".as_ptr(), 11);
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
        crate::exc::clear();
        let native = value::native_function_new("inspect", "cleandoc", 1);
        let _ = getattr(native, b"__globals__".as_ptr(), 11);
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
        crate::exc::clear();
    }

    #[test]
    fn str_casefold_matches_unicode_full_folding() {
        reset();
        let casefold = |s: &str| text(invoke(string(s), "casefold", &[]));
        assert_eq!(casefold("hello"), "hello");
        assert_eq!(casefold("hELlo"), "hello");
        // The German sharp s and the ligature expand to several characters.
        assert_eq!(casefold("ß"), "ss");
        assert_eq!(casefold("ﬁ"), "fi");
        // The final sigma and the micro sign drop distinctions `lower` keeps.
        assert_eq!(casefold("Σ"), "σ");
        assert_eq!(casefold("ς"), "σ");
        assert_eq!(casefold("µ"), "μ");
        // The Greek ypogegrammeni folds to a full iota.
        assert_eq!(casefold("A\u{345}\u{3a3}"), "a\u{3b9}\u{3c3}");
        // Cherokee folds to the uppercase syllabary, unlike `lower`.
        assert_eq!(casefold("\u{13a0}"), "\u{13a0}");
        assert_eq!(casefold("\u{ab70}"), "\u{13a0}");
        assert!(!crate::exc::pending());

        invoke(string("x"), "casefold", &[int(1)]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "str.casefold() takes no arguments (1 given)");
        crate::exc::clear();
    }

    #[test]
    fn int_index_returns_the_int_value() {
        reset();
        assert_eq!(invoke(int(5), "__index__", &[]), int(5));
        assert_eq!(invoke(int(-3), "__index__", &[]), int(-3));
        // `bool` is an `int` subclass, but `__index__` must answer the plain
        // int value, never the `True`/`False` singleton.
        assert_eq!(invoke(TRUE, "__index__", &[]), int(1));
        assert_eq!(invoke(FALSE, "__index__", &[]), int(0));
        assert_ne!(invoke(TRUE, "__index__", &[]), TRUE);
        // A heap BigInt is already an exact int, so it comes back unchanged.
        let huge =
            value::bigint_new(num_bigint::BigInt::from(i64::MAX) + num_bigint::BigInt::from(1));
        assert_eq!(invoke(huge, "__index__", &[]), huge);
        assert!(!crate::exc::pending());

        // `int.__index__` is the unbound descriptor on the type value.
        let int_type = value::builtin_function_new(hydro_ir::Builtin::Int);
        assert_eq!(invoke(int_type, "__index__", &[int(7)]), int(7));
        let bound = getattr(int_type, b"__index__".as_ptr(), 9);
        assert_eq!(crate::builtins::call(bound, 1, [int(9)].as_ptr()), int(9));
        assert!(!crate::exc::pending());

        // The instance attribute is a bound method too.
        let bound = getattr(int(4), b"__index__".as_ptr(), 9);
        assert_eq!(crate::builtins::call(bound, 0, std::ptr::null()), int(4));
    }

    #[test]
    fn list_index_accepts_start_and_stop() {
        reset();
        let xs = list(&[int(1), int(2), int(1), int(3), int(1)]);
        assert_eq!(invoke(xs, "index", &[int(1)]), int(0));
        assert_eq!(invoke(xs, "index", &[int(1), int(1)]), int(2));
        assert_eq!(invoke(xs, "index", &[int(1), int(1), int(3)]), int(2));
        assert_eq!(invoke(xs, "index", &[int(3), int(2), int(5)]), int(3));
        // Negative bounds count from the end, like a slice.
        assert_eq!(invoke(xs, "index", &[int(1), int(-2)]), int(4));
        assert_eq!(invoke(xs, "index", &[int(1), int(0), int(-2)]), int(0));
        assert!(!crate::exc::pending());

        // Out-of-range bounds are clipped, so the window can be empty.
        invoke(xs, "index", &[int(1), int(10)]);
        assert_eq!(error_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(message(), "1 is not in list");
        crate::exc::clear();
        invoke(xs, "index", &[int(1), int(0), int(0)]);
        assert_eq!(error_tag(), crate::exc::VALUE_ERROR as i64);
        crate::exc::clear();
        // A start past the stop selects nothing even when the value exists.
        invoke(xs, "index", &[int(1), int(4), int(2)]);
        assert_eq!(error_tag(), crate::exc::VALUE_ERROR as i64);
        crate::exc::clear();

        // A non-integer bound is the slice-index TypeError.
        invoke(xs, "index", &[int(1), string("0")]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "slice indices must be integers or None or have an __index__ method"
        );
        crate::exc::clear();

        // More than three arguments is CPython's arity message.
        invoke(xs, "index", &[int(1), int(0), int(1), int(2)]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "index() takes at most 3 arguments (4 given)");
        crate::exc::clear();
    }

    #[test]
    fn dict_popitem_removes_the_last_inserted_pair() {
        reset();
        let d = dict(&[(string("a"), int(1)), (string("b"), int(2))]);
        let popped = invoke(d, "popitem", &[]);
        assert!(!crate::exc::pending());
        assert_eq!(rendered_list(popped), "('b', 2)");
        assert_eq!(crate::builtins::len(d), int(1));

        // The attribute is a callable bound method.
        let bound = getattr(d, b"popitem".as_ptr(), 7);
        let rest = crate::builtins::call(bound, 0, std::ptr::null());
        assert_eq!(rendered_list(rest), "('a', 1)");
        assert_eq!(crate::builtins::len(d), int(0));

        invoke(d, "popitem", &[]);
        assert_eq!(error_tag(), crate::exc::KEY_ERROR as i64);
        assert_eq!(message(), "popitem(): dictionary is empty");
        crate::exc::clear();

        invoke(d, "popitem", &[int(1)]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "dict.popitem() takes no arguments (1 given)");
        crate::exc::clear();
    }

    #[test]
    fn class_attribute_reads_match_type_for_every_value_kind() {
        reset();

        // Plain user-class instance.
        let plain = value::class_new("Plain".to_string(), NONE, Vec::new());
        let instance = value::instance_new(plain);
        assert_eq!(getattr(instance, b"__class__".as_ptr(), 9), plain);
        assert_eq!(value::type_class(instance), plain);

        // Builtin-container subclass instances (`class T(tuple)`) keep the
        // class they were created with, not the wrapped container's class.
        let tuple_class =
            value::class_new("T".to_string(), value::native_class("tuple"), Vec::new());
        let tuple_instance = value::instance_new(tuple_class);
        value::instance_set_container_payload(tuple_instance, tuple(&[int(1), int(2)]));
        assert_eq!(
            getattr(tuple_instance, b"__class__".as_ptr(), 9),
            tuple_class
        );
        assert_eq!(value::type_class(tuple_instance), tuple_class);

        let list_class = value::class_new("L".to_string(), value::native_class("list"), Vec::new());
        let list_instance = value::instance_new(list_class);
        value::instance_set_container_payload(list_instance, list(&[int(3)]));
        assert_eq!(getattr(list_instance, b"__class__".as_ptr(), 9), list_class);
        assert_eq!(value::type_class(list_instance), list_class);

        // User exception instance.
        let error_class = value::class_new(
            "MyError".to_string(),
            crate::exc::exception_class(crate::exc::VALUE_ERROR),
            Vec::new(),
        );
        let raised =
            crate::exc::exception_value(crate::exc::VALUE_ERROR, "boom", vec!["boom".to_string()]);
        let data = value::exception_clone(raised).expect("exception payload");
        let error = value::exc_instance_new(error_class, data);
        assert_eq!(getattr(error, b"__class__".as_ptr(), 9), error_class);
        assert_eq!(value::type_class(error), error_class);

        // Native class value: `type` is the metaclass of every class.
        let native_int = value::native_class("int");
        assert_eq!(
            getattr(native_int, b"__class__".as_ptr(), 9),
            value::native_type_class()
        );
        assert_eq!(value::type_class(native_int), value::native_type_class());

        // A builtin type spelling (`int`) names that class, so it reports the
        // metaclass rather than `function`.
        let int_spelling = value::builtin_function_new(hydro_ir::Builtin::Int);
        assert_eq!(
            getattr(int_spelling, b"__class__".as_ptr(), 9),
            value::native_type_class()
        );
        assert!(!crate::exc::pending(), "{}", message());
    }

    #[test]
    fn class_attribute_assignment_rebinds_compatible_instances() {
        reset();

        // Two plain heap classes share the same layout, so the switch applies
        // to the live instance and `type()` follows.
        let base = value::class_new("Base".to_string(), NONE, Vec::new());
        let other = value::class_new("Other".to_string(), NONE, Vec::new());
        let instance = value::instance_new(base);
        assert_eq!(
            super::setattr(instance, b"__class__".as_ptr(), 9, other),
            NONE
        );
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(value::type_class(instance), other);
        assert_eq!(getattr(instance, b"__class__".as_ptr(), 9), other);

        // A non-class target.
        super::setattr(instance, b"__class__".as_ptr(), 9, int(1));
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "__class__ must be set to a class, not 'int' object"
        );
        crate::exc::clear();

        // A static native class cannot be an instance's class.
        super::setattr(
            instance,
            b"__class__".as_ptr(),
            9,
            value::native_class("int"),
        );
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "__class__ assignment only supported for mutable types or ModuleType subclasses"
        );
        crate::exc::clear();

        // A slots-only layout never matches a dict-carrying one.
        let slotted = value::class_new_full(
            "Slotted".to_string(),
            NONE,
            Vec::new(),
            vec![("__slots__".to_string(), list(&[string("x")]))],
        );
        super::setattr(instance, b"__class__".as_ptr(), 9, slotted);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "__class__ assignment: 'Slotted' object layout differs from 'Other'"
        );
        crate::exc::clear();

        // Matching slot layouts are compatible.
        let slotted_two = value::class_new_full(
            "SlottedTwo".to_string(),
            NONE,
            Vec::new(),
            vec![("__slots__".to_string(), list(&[string("x")]))],
        );
        let slotted_instance = value::instance_new(slotted);
        assert_eq!(
            super::setattr(slotted_instance, b"__class__".as_ptr(), 9, slotted_two),
            NONE
        );
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(value::type_class(slotted_instance), slotted_two);

        // A built-in exception instance keeps the static exception layout.
        let raised =
            crate::exc::exception_value(crate::exc::VALUE_ERROR, "boom", vec!["boom".to_string()]);
        let data = value::exception_clone(raised).expect("exception payload");
        let builtin_error =
            value::exc_instance_new(crate::exc::exception_class(crate::exc::VALUE_ERROR), data);
        super::setattr(builtin_error, b"__class__".as_ptr(), 9, other);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "__class__ assignment only supported for mutable types or ModuleType subclasses"
        );
        crate::exc::clear();

        // Deleting the data descriptor is rejected, not reported as a missing
        // attribute.
        assert_eq!(delete_attr(instance, b"__class__".as_ptr(), 9), NONE);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "can't delete __class__ attribute");
        crate::exc::clear();

        // A class object's metatype is fixed.
        super::setattr(base, b"__class__".as_ptr(), 9, other);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "__class__ assignment only supported for mutable types or ModuleType subclasses"
        );
        crate::exc::clear();
    }

    #[test]
    fn universal_object_slots_dispatch_for_builtin_receivers() {
        reset();
        // `[].__dir__()` is `object.__dir__`: it must return exactly what the
        // `dir()` builtin returns for the same receiver.
        let receiver = list(&[int(1)]);
        let via_method = invoke(receiver, "__dir__", &[]);
        assert!(!crate::exc::pending(), "{}", message());
        let via_builtin =
            crate::builtins::call_builtin(hydro_ir::Builtin::Dir, 1, [receiver].as_ptr());
        assert!(!crate::exc::pending(), "{}", message());
        let mut left: Vec<String> = items(via_method).iter().map(|name| text(*name)).collect();
        let mut right: Vec<String> = items(via_builtin).iter().map(|name| text(*name)).collect();
        left.sort();
        right.sort();
        assert_eq!(left, right);
        assert!(left.iter().any(|name| name == "append"));
        assert!(left.iter().any(|name| name == "__dir__"));

        // `object.__dir__(obj)` is the unbound slot wrapper stdlib code uses
        // (`enum.py`, `unittest.mock`); the operand is the receiver.
        let object_spelling = value::native_function_new("builtins", "object", 1);
        let unbound = invoke(object_spelling, "__dir__", &[receiver]);
        assert!(!crate::exc::pending(), "{}", message());
        let mut unbound_names: Vec<String> =
            items(unbound).iter().map(|name| text(*name)).collect();
        unbound_names.sort();
        assert_eq!(unbound_names, left);

        // Arity is enforced like CPython's slot wrapper.
        crate::exc::clear();
        invoke(receiver, "__dir__", &[int(1)]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "object.__dir__() takes no arguments (1 given)");
        crate::exc::clear();

        // NoneType's rich comparison slots compare only against `None` and
        // leave every other operand to the reflected operation.
        assert_eq!(invoke(NONE, "__eq__", &[NONE]), TRUE);
        assert_eq!(invoke(NONE, "__ne__", &[NONE]), FALSE);
        assert_eq!(invoke(NONE, "__eq__", &[int(0)]), value::NOT_IMPLEMENTED);
        assert_eq!(
            invoke(NONE, "__ne__", &[string("abc")]),
            value::NOT_IMPLEMENTED
        );
        assert!(!crate::exc::pending(), "{}", message());

        // A truly unhandled receiver still reports the attribute error.
        invoke(NONE, "__hash__", &[]);
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
        crate::exc::clear();
    }

    #[test]
    fn function_kwdefaults_slot_changes_call_binding() {
        reset();
        let function =
            value::function_new(keyword_quad as *const () as usize, 4, "foo".to_string());
        value::function_set_signature(
            function,
            vec![
                value::ParamMeta {
                    name: "p1".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
                value::ParamMeta {
                    name: "p2".to_string(),
                    kind: ParamKind::Positional,
                    default: Some(int(0)),
                },
                value::ParamMeta {
                    name: "k1".to_string(),
                    kind: ParamKind::KwOnly,
                    default: None,
                },
                value::ParamMeta {
                    name: "k2".to_string(),
                    kind: ParamKind::KwOnly,
                    default: Some(int(0)),
                },
            ],
        );
        value::function_set_full_entry(function, keyword_quad as *const () as usize);

        // The unassigned getter derives the literal keyword-only defaults.
        let derived = getattr(function, b"__kwdefaults__".as_ptr(), 14);
        let derived = value::as_dict(derived).expect("dict of kwdefaults");
        assert_eq!(derived.len(), 1);
        assert_eq!(value::as_str(derived[0].0), Some("k2"));
        assert!(!crate::exc::pending(), "{}", message());

        // Assignment replaces them and keeps the dictionary's identity.
        let assigned = dict(&[(string("k1"), int(0))]);
        assert_eq!(
            setattr(function, b"__kwdefaults__".as_ptr(), 14, assigned),
            NONE
        );
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(getattr(function, b"__kwdefaults__".as_ptr(), 14), assigned);

        // `foo(1, k1=10)` keeps `p2`'s literal default and now requires `k2`,
        // exactly like CPython after replacing the keyword-only defaults.
        let args = [int(1)];
        let pairs = [string("k1"), int(10)];
        crate::builtins::call_kw(function, 1, args.as_ptr(), 1, pairs.as_ptr());
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert!(message().contains("'k2'"), "{}", message());
        crate::exc::clear();

        // Both names supplied: the call uses the assigned values.
        let both = dict(&[(string("k1"), int(1)), (string("k2"), int(2))]);
        assert_eq!(
            setattr(function, b"__kwdefaults__".as_ptr(), 14, both),
            NONE
        );
        let expected_slots = [int(1), int(0), int(1), int(2)];
        let result = crate::builtins::call_kw(function, 1, args.as_ptr(), 0, std::ptr::null());
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(value::as_tuple(result), Some(&expected_slots[..]));

        // A plain positional call binds the assigned defaults too.
        let positional = crate::builtins::call(function, 1, args.as_ptr());
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(value::as_tuple(positional), Some(&expected_slots[..]));

        // `None` makes every keyword-only parameter required again.
        assert_eq!(
            setattr(function, b"__kwdefaults__".as_ptr(), 14, NONE),
            NONE
        );
        assert_eq!(getattr(function, b"__kwdefaults__".as_ptr(), 14), NONE);
        crate::builtins::call_kw(function, 1, args.as_ptr(), 0, std::ptr::null());
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert!(message().contains("'k1'"), "{}", message());
        crate::exc::clear();

        // Only a dict or `None` is accepted.
        setattr(function, b"__kwdefaults__".as_ptr(), 14, list(&[]));
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "__kwdefaults__ must be set to a dict object");
        crate::exc::clear();

        // Deletion clears the slot; subsequent calls require every
        // keyword-only parameter.
        assert_eq!(delete_attr(function, b"__kwdefaults__".as_ptr(), 14), NONE);
        assert_eq!(getattr(function, b"__kwdefaults__".as_ptr(), 14), NONE);
        crate::builtins::call_kw(function, 1, args.as_ptr(), 0, std::ptr::null());
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert!(message().contains("'k1'"), "{}", message());
    }

    #[test]
    fn lock_at_fork_reinit_method_resets_plain_and_reentrant_locks() {
        reset();
        for lock in [value::lock_new(), value::lock_new_reentrant()] {
            assert_eq!(invoke(lock, "acquire", &[]), TRUE);
            assert_eq!(invoke(lock, "locked", &[]), TRUE);
            assert_eq!(invoke(lock, "_at_fork_reinit", &[]), NONE);
            assert!(!crate::exc::pending(), "{}", message());
            assert_eq!(invoke(lock, "locked", &[]), FALSE);
            // A reset lock is usable again.
            assert_eq!(invoke(lock, "acquire", &[FALSE]), TRUE);
            assert_eq!(invoke(lock, "release", &[]), NONE);
            assert!(!crate::exc::pending(), "{}", message());
        }
        // The method takes no arguments.
        let lock = value::lock_new();
        invoke(lock, "_at_fork_reinit", &[int(1)]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        crate::exc::clear();
    }

    #[test]
    fn big_range_count_and_index_are_exact() {
        reset();
        let start = BigInt::from(1) << 100usize;
        let stop = &start + BigInt::from(10);
        let range = crate::builtins::range_new(
            value::bigint_new(start.clone()),
            value::bigint_new(stop),
            int(1),
        );
        let member = value::bigint_new(&start + BigInt::from(3));
        assert_eq!(invoke(range, "count", &[member]), int(1));
        assert_eq!(
            value::as_integer(invoke(range, "index", &[member])),
            Some(3)
        );
        // A value outside the progression is not a member.
        let outside = value::bigint_new(start + BigInt::from(100));
        assert_eq!(invoke(range, "count", &[outside]), int(0));
        invoke(range, "index", &[outside]);
        assert_eq!(error_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(message(), "range.index(x): x not in range");
        crate::exc::clear();
    }

    #[test]
    fn range_protocol_attributes_count_and_index() {
        reset();
        let range = value::range_new(-2, 3, 1);
        for (name, expected) in [("start", -2), ("stop", 3), ("step", 1)] {
            let attr = getattr(range, name.as_ptr(), name.len());
            assert_eq!(value::as_integer(attr), Some(expected), "{name}");
            assert!(!crate::exc::pending(), "{name}");
        }
        // `count`/`index` use the membership arithmetic for exact ints.
        assert_eq!(invoke(range, "count", &[int(0)]), int(1));
        assert_eq!(invoke(range, "index", &[int(0)]), int(2));
        assert_eq!(invoke(range, "count", &[int(-2)]), int(1));
        assert_eq!(invoke(range, "index", &[int(-2)]), int(0));
        assert_eq!(invoke(range, "count", &[int(3)]), int(0));
        assert!(!crate::exc::pending(), "{}", message());
        // A miss reports CPython's `range.index` wording.
        invoke(range, "index", &[int(3)]);
        assert_eq!(error_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(message(), "range.index(x): x not in range");
        crate::exc::clear();
        // `.start` is a read-only data attribute.
        super::setattr(range, b"start".as_ptr(), 5, int(0));
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
        crate::exc::clear();

        // `len(range(...))` converts to `Py_ssize_t` and overflows instead of
        // wrapping (2**64 - 2 members here).
        let huge = value::range_new(-i64::MAX, i64::MAX, 1);
        invoke(huge, "__len__", &[]);
        assert_eq!(error_tag(), crate::exc::OVERFLOW_ERROR as i64);
        assert_eq!(message(), "Python int too large to convert to C ssize_t");
        crate::exc::clear();
    }

    #[test]
    fn instance_truthiness_uses_bool_then_len() {
        reset();
        // A `__bool__` result decides directly; `__len__` is only consulted
        // when the class has no `__bool__`, exactly like CPython's slots.
        extern "C" fn false_slot(_args: *const i64) -> i64 {
            FALSE
        }
        extern "C" fn zero_slot(_args: *const i64) -> i64 {
            encode_int(0).expect("representable")
        }
        extern "C" fn two_slot(_args: *const i64) -> i64 {
            encode_int(2).expect("representable")
        }
        let bool_false =
            value::function_new(false_slot as *const () as usize, 1, "__bool__".into());
        let len_zero = value::function_new(zero_slot as *const () as usize, 1, "__len__".into());
        let len_two = value::function_new(two_slot as *const () as usize, 1, "__len__".into());

        let bool_class = value::class_new(
            "B".to_string(),
            NONE,
            vec![("__bool__".to_string(), bool_false)],
        );
        assert!(!value::truthy(value::instance_new(bool_class)));

        let both_class = value::class_new(
            "BL".to_string(),
            NONE,
            vec![
                ("__bool__".to_string(), bool_false),
                ("__len__".to_string(), len_zero),
            ],
        );
        assert!(!value::truthy(value::instance_new(both_class)));

        let empty_class = value::class_new(
            "L0".to_string(),
            NONE,
            vec![("__len__".to_string(), len_zero)],
        );
        assert!(!value::truthy(value::instance_new(empty_class)));

        let full_class = value::class_new(
            "L2".to_string(),
            NONE,
            vec![("__len__".to_string(), len_two)],
        );
        assert!(value::truthy(value::instance_new(full_class)));

        // A class with neither slot stays truthy.
        let plain = value::class_new("P".to_string(), NONE, Vec::new());
        assert!(value::truthy(value::instance_new(plain)));
    }

    #[test]
    fn object_getstate_reports_slots_including_inherited_and_mangled() {
        reset();
        let base = value::class_new_multi(
            "C".to_string(),
            Vec::new(),
            NONE,
            Vec::new(),
            vec![(
                "__slots__".to_string(),
                list(&[string("foo"), string("__private")]),
            )],
        );
        let subclass =
            value::class_new_multi("D".to_string(), vec![base], NONE, Vec::new(), Vec::new());
        let instance = value::instance_new(subclass);
        value::instance_setattr(instance, "foo".to_string(), int(7));
        // The compiler mangles `self.__private` to `_C__private`.
        value::instance_setattr(instance, "_C__private".to_string(), int(9));
        let arguments = [instance];
        let state = super::object_getstate_entry(arguments.as_ptr());
        assert!(!crate::exc::pending(), "{}", message());
        let items = value::as_tuple(state).expect("slots produce a (dict, slots) tuple");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0], NONE);
        let slots = value::as_dict(items[1]).expect("slot mapping");
        assert!(slots
            .iter()
            .any(|(key, value)| value::as_str(*key) == Some("foo") && *value == int(7)));
        assert!(slots
            .iter()
            .any(|(key, value)| value::as_str(*key) == Some("_C__private") && *value == int(9)));
        // A slots-only class has no instance dictionary at all: the state is
        // `(None, slots)` even for a set slot, so `_reconstruct` never tries
        // `y.__dict__`.
        let slots_only = value::instance_new(base);
        value::instance_setattr(slots_only, "foo".to_string(), int(5));
        let arguments = [slots_only];
        let items = value::as_tuple(super::object_getstate_entry(arguments.as_ptr()))
            .expect("slots-only state is a tuple");
        assert_eq!(items[0], NONE);
        let slots = value::as_dict(items[1]).expect("slot mapping");
        assert!(slots
            .iter()
            .any(|(key, value)| value::as_str(*key) == Some("foo") && *value == int(5)));
        // No slot was set: the state is just the (empty) instance dict.
        let empty = value::instance_new(subclass);
        let arguments = [empty];
        assert_eq!(
            super::object_getstate_entry(arguments.as_ptr()),
            NONE,
            "an empty state without set slots stays None"
        );
    }

    #[test]
    fn reduce_ex_honours_a_user_reduce_override() {
        reset();
        extern "C" fn marker(_argv: *const i64) -> i64 {
            encode_int(77).expect("representable")
        }
        let hook = value::function_new(marker as *const () as usize, 1, "__reduce__".to_string());
        let class = value::class_new_multi(
            "R".to_string(),
            Vec::new(),
            NONE,
            vec![("__reduce__".to_string(), hook, MethodKind::Normal)],
            Vec::new(),
        );
        let instance = value::instance_new(class);
        // `object.__reduce_ex__` is a varargs slot: tagged count first.
        let arguments = [int(2), instance, int(4)];
        assert_eq!(super::object_reduce_ex_entry(arguments.as_ptr()), int(77));
        assert!(!crate::exc::pending(), "{}", message());
    }

    #[test]
    fn code_replace_copies_unchanged_fields_and_co_lines_is_callable() {
        reset();
        let code = value::code_new(value::CodeState {
            name: "orig".to_string(),
            qualname: "orig".to_string(),
            filename: "<test>".to_string(),
            first_line: 3,
            argcount: 2,
            posonlyargcount: 1,
            kwonlyargcount: 0,
            flags: 0x0043,
            nlocals: 2,
            varnames: vec!["a".to_string(), "b".to_string()],
            source: None,
        });

        // `co_lines()` is a method returning an iterable of ranges (empty for
        // the runtime's instruction-free code objects), both through the
        // attribute read and through the direct method call.
        let bound = getattr(code, b"co_lines".as_ptr(), 8);
        assert!(!crate::exc::pending(), "{}", message());
        let lines = crate::builtins::call(bound, 0, std::ptr::null());
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(value::as_list(lines).map(|items| items.len()), Some(0));
        let direct = invoke(code, "co_lines", &[]);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(value::as_list(direct).map(|items| items.len()), Some(0));

        // `code.replace(co_name=..., co_linetable=...)` returns a new code
        // object with the changed fields and every other field copied.
        let name = string("renamed");
        let table = value::bytes_new(vec![0xf8]);
        let pairs = [string("co_name"), name, string("co_linetable"), table];
        let replaced = call_kw(
            code,
            b"replace".as_ptr(),
            7,
            0,
            std::ptr::null(),
            2,
            pairs.as_ptr(),
        );
        assert!(!crate::exc::pending(), "{}", message());
        let state = value::as_code(replaced).expect("new code object");
        assert_eq!(state.name, "renamed");
        assert_eq!(state.qualname, "orig");
        assert_eq!(state.filename, "<test>");
        assert_eq!(state.first_line, 3);
        assert_eq!(state.argcount, 2);
        assert_eq!(state.posonlyargcount, 1);
        assert_eq!(state.varnames, vec!["a".to_string(), "b".to_string()]);
        let original = value::as_code(code).expect("original code object");
        assert_eq!(original.name, "orig");

        // Unknown fields are rejected with CPython's message.
        let unknown = [string("co_bogus"), int(1)];
        let rejected = call_kw(
            code,
            b"replace".as_ptr(),
            7,
            0,
            std::ptr::null(),
            1,
            unknown.as_ptr(),
        );
        assert_eq!(rejected, NONE);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "code.replace() got an unexpected keyword argument 'co_bogus'"
        );
    }

    #[test]
    fn throw_arguments_are_validated_like_cpython() {
        reset();
        super::exception_from_throw(int(1), NONE, int(0));
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "throw() third argument must be a traceback object"
        );

        reset();
        let type_error = crate::exc::exception_class(crate::exc::TYPE_ERROR);
        let instance = crate::builtins::call(type_error, 0, std::ptr::null());
        assert!(!crate::exc::pending());
        assert!(value::exception_data(instance).unwrap().args.is_empty());
        super::exception_from_throw(instance, int(1), NONE);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "instance exception may not have a separate value"
        );

        reset();
        super::exception_from_throw(int(0), NONE, NONE);
        assert_eq!(
            message(),
            "exceptions must be classes or instances deriving from BaseException, not int"
        );

        reset();
        super::exception_from_throw(string("abc"), NONE, NONE);
        assert_eq!(
            message(),
            "exceptions must be classes or instances deriving from BaseException, not str"
        );

        reset();
        super::exception_from_throw(NONE, NONE, NONE);
        assert_eq!(
            message(),
            "exceptions must be classes or instances deriving from BaseException, not NoneType"
        );
    }

    #[test]
    fn throw_normalizes_classes_and_values() {
        reset();
        let value_error = crate::exc::exception_class(crate::exc::VALUE_ERROR);
        let type_error = crate::exc::exception_class(crate::exc::TYPE_ERROR);

        // A value that is not an instance of the target class is passed to the
        // constructor, so the target class wins.
        let mismatched = crate::builtins::call(type_error, 1, &int(1));
        assert!(!crate::exc::pending());
        let raised = super::exception_from_throw(value_error, mismatched, NONE);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(
            value::class_display_name(value::type_class(raised)),
            Some("ValueError")
        );
        assert_eq!(value::to_string(raised), "1");

        // A matching instance is reused unchanged.
        let matching = crate::builtins::call(value_error, 0, std::ptr::null());
        assert_eq!(
            super::exception_from_throw(value_error, matching, NONE),
            matching
        );

        // A tuple value is unpacked into the constructor.
        let raised = super::exception_from_throw(value_error, tuple(&[int(1), int(2)]), NONE);
        assert!(!crate::exc::pending(), "{}", message());
        let data = value::exception_data(raised).expect("exception instance");
        assert_eq!(data.args, vec!["1".to_string(), "2".to_string()]);
    }

    /// Async-generator body: yields one item, then returns.
    extern "C" fn async_generator_yields_once(_argv: *const i64) -> i64 {
        crate::fiber::yield_value(int(1));
        NONE
    }

    #[test]
    fn default_reduce_includes_container_subclass_contents() {
        reset();
        // A `dict` subclass keeps its mapping in the reserved native storage.
        let dict_subclass = value::class_new_multi(
            "DictSub".to_string(),
            vec![value::dict_class()],
            NONE,
            Vec::new(),
            Vec::new(),
        );
        let mapping = value::instance_new(dict_subclass);
        let storage = value::native_dict_data(mapping, true).expect("dict storage");
        container::dict_set(storage, string("k"), int(1));
        value::instance_setattr(mapping, "tag".to_string(), int(2));
        let reduced = super::default_reduce(mapping, 4);
        assert!(!crate::exc::pending(), "{}", message());
        let items = value::as_tuple(reduced).expect("protocol 2 reduce tuple");
        assert_eq!(items.len(), 5);
        let state = value::as_dict(items[2]).expect("instance state");
        assert!(state
            .iter()
            .any(|(key, value)| value::as_str(*key) == Some("tag") && *value == int(2)));
        assert_ne!(items[4], NONE, "dict subclass contributes a dictiter");
        let pair = crate::iter::next_value(items[4], NONE, true);
        let pair = value::as_tuple(pair).expect("dict iterator yields pairs");
        assert_eq!(value::as_str(pair[0]), Some("k"));
        assert_eq!(pair[1], int(1));

        // A `list` subclass keeps its elements in the reserved payload.
        let list_subclass = value::class_new(
            "ListSub".to_string(),
            value::native_class("list"),
            Vec::new(),
        );
        let sequence = value::instance_new(list_subclass);
        value::instance_set_container_payload(sequence, list(&[int(3)]));
        let reduced = super::default_reduce(sequence, 4);
        assert!(!crate::exc::pending(), "{}", message());
        let items = value::as_tuple(reduced).expect("protocol 2 reduce tuple");
        assert_ne!(items[3], NONE, "list subclass contributes a listiter");
        assert_eq!(
            crate::iter::next_value(items[3], NONE, true),
            int(3),
            "list iterator yields the payload element"
        );
    }

    thread_local! {
        /// Slots a native full-entry test function received.
        static RECORDED_SLOTS: std::cell::RefCell<Vec<i64>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    extern "C" fn record_two_slots(argv: *const i64) -> i64 {
        // SAFETY: the test binds a two-parameter signature, so the binder
        // passes exactly two slots.
        let slots = unsafe { std::slice::from_raw_parts(argv, 2) };
        RECORDED_SLOTS.with(|cell| *cell.borrow_mut() = slots.to_vec());
        NONE
    }

    #[test]
    fn athrow_and_aclose_on_exhausted_async_generator_complete_normally() {
        reset();
        let agen = value::fiber_async_generator_new(
            async_generator_yields_once as *const () as usize,
            "agen".to_string(),
            Vec::new(),
        )
        .expect("async generator");

        let first = crate::fiber::asend_value(agen, NONE);
        assert_eq!(crate::fiber::await_value(first), int(1));
        assert!(!crate::exc::pending());

        // Exhausting the generator through `asend()` still reports
        // `StopAsyncIteration`.
        let exhausted = crate::fiber::asend_value(agen, NONE);
        assert_eq!(crate::fiber::await_value(exhausted), NONE);
        assert_eq!(error_tag(), crate::exc::STOP_ASYNC_ITERATION as i64);
        let _ = crate::exc::clear();

        // `athrow()` on the exhausted generator completes normally.
        let value_error = crate::exc::exception_class(crate::exc::VALUE_ERROR);
        let instance = crate::builtins::call(value_error, 0, std::ptr::null());
        let athrow = crate::fiber::athrow_value(agen, instance);
        assert_eq!(crate::fiber::await_value(athrow), NONE);
        assert!(!crate::exc::pending(), "{}", message());

        // So does `aclose()`.
        let aclose = crate::fiber::aclose_value(agen);
        assert_eq!(crate::fiber::await_value(aclose), NONE);
        assert!(!crate::exc::pending(), "{}", message());

        // `asend()` keeps reporting `StopAsyncIteration`.
        let again = crate::fiber::asend_value(agen, NONE);
        assert_eq!(crate::fiber::await_value(again), NONE);
        assert_eq!(error_tag(), crate::exc::STOP_ASYNC_ITERATION as i64);
        let _ = crate::exc::clear();
    }

    #[test]
    fn compiled_function_references_share_attributes_across_allocations() {
        reset();
        // The bare allocator hands back a fresh object per call; codegen makes
        // repeated reads of one `def` resolve to a single value through the
        // process cache (`hydro_function_cache_get`/`_put`). Attribute storage
        // is shared by wrapper entry either way, so a write through one
        // reference stays visible through the next.
        let entry = first_argument as *const () as usize;
        let first = value::function_new_with_flags(entry, 1, "basic".to_string(), 0);
        let second = value::function_new_with_flags(entry, 1, "basic".to_string(), 0);
        assert_ne!(
            first, second,
            "each allocation creates a distinct function object"
        );

        let events = list(&[int(1)]);
        let roots = crate::heap::root_values(&[events]);
        assert_eq!(setattr(first, b"events".as_ptr(), 6, events), NONE);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(getattr(second, b"events".as_ptr(), 6), events);
        assert_eq!(
            getattr(second, b"__dict__".as_ptr(), 8),
            getattr(first, b"__dict__".as_ptr(), 8)
        );
        crate::heap::release_roots(roots);
    }

    #[test]
    fn builtin_type_dict_is_stable_and_lists_known_methods() {
        reset();
        let tuple_builtin = value::builtin_function_new(hydro_ir::Builtin::Tuple);
        let namespace = getattr(tuple_builtin, b"__dict__".as_ptr(), 8);
        assert_eq!(
            getattr(tuple_builtin, b"__dict__".as_ptr(), 8),
            namespace,
            "a type namespace must be identity stable"
        );
        let members = value::as_dict(namespace).expect("type __dict__ is a real dict");
        let names: Vec<&str> = members
            .iter()
            .filter_map(|(key, _)| value::as_str(*key))
            .collect();
        assert!(names.contains(&"__name__"));
        assert!(names.contains(&"__qualname__"));
        assert!(names.contains(&"count"));
        // The type namespace carries the slot wrappers the type answers,
        // including `__len__` like CPython's `tuple.__dict__`.
        assert!(names.contains(&"__len__"));
        let module = members
            .iter()
            .find(|entry| value::as_str(entry.0) == Some("__module__"))
            .map(|entry| value::as_str(entry.1));
        assert_eq!(module, Some(Some("builtins")));

        let dict_builtin = value::builtin_function_new(hydro_ir::Builtin::Dict);
        let dict_namespace = getattr(dict_builtin, b"__dict__".as_ptr(), 8);
        assert!(
            value::as_dict(dict_namespace)
                .expect("dict __dict__ is a real dict")
                .iter()
                .any(|(key, _)| value::as_str(*key) == Some("__len__")),
            "dict's method table must be part of its namespace"
        );
    }

    #[test]
    fn function_call_annotations_and_closure_slots() {
        reset();
        let function = value::function_new_with_flags(
            first_argument as *const () as usize,
            1,
            "f".to_string(),
            0,
        );
        let call = getattr(function, b"__call__".as_ptr(), 8);
        assert_eq!(
            crate::builtins::call(call, 1, [int(7)].as_ptr()),
            int(7),
            "f.__call__ must forward its arguments to f"
        );
        assert!(!crate::exc::pending(), "{}", message());

        let annotations = getattr(function, b"__annotations__".as_ptr(), 15);
        assert!(value::as_dict(annotations).is_some_and(<[(i64, i64)]>::is_empty));
        assert_eq!(
            getattr(function, b"__annotations__".as_ptr(), 15),
            annotations,
            "the empty annotation mapping must be created once"
        );
        assert_eq!(getattr(function, b"__closure__".as_ptr(), 11), NONE);

        let cell = value::cell_new(int(3));
        let roots = crate::heap::root_values(&[cell]);
        let closure = value::closure_new_with_flags(
            first_argument as *const () as usize,
            1,
            "c".to_string(),
            vec![cell],
            0,
        );
        let closure_root = crate::heap::root_values(&[closure]);
        let cells = value::as_tuple(getattr(closure, b"__closure__".as_ptr(), 11))
            .expect("a capturing function reports a tuple of cells");
        assert_eq!(cells, &[cell]);
        crate::heap::release_roots(closure_root);
        crate::heap::release_roots(roots);
    }

    #[test]
    fn bound_vararg_method_keeps_receiver_out_of_explicit_args() {
        reset();
        let class = value::class_new_full("Wrapper".to_string(), NONE, Vec::new(), Vec::new());
        let instance = value::instance_new(class);
        // A decorator wrapper stores its captured values in the hidden prefix
        // and collects every explicit argument in `*args`.
        let function = value::function_new_with_flags(0, 2, "wrapper".to_string(), 0);
        value::function_set_signature(
            function,
            vec![
                value::ParamMeta {
                    name: "\u{0}capture".to_string(),
                    kind: ParamKind::Positional,
                    default: Some(int(9)),
                },
                value::ParamMeta {
                    name: "args".to_string(),
                    kind: ParamKind::VarArg,
                    default: None,
                },
            ],
        );
        value::function_set_full_entry(function, record_two_slots as *const () as usize);
        let result = super::call_user_method(
            instance,
            class,
            MethodKind::Normal,
            function,
            "__getattr__",
            &[int(1), int(2)],
            &[],
        );
        assert_eq!(result, NONE);
        assert!(!crate::exc::pending(), "{}", message());
        RECORDED_SLOTS.with(|cell| {
            let slots = cell.borrow();
            assert_eq!(slots.len(), 2);
            assert_eq!(slots[0], int(9), "hidden capture keeps its default");
            assert_eq!(
                value::as_tuple(slots[1]).expect("varargs tuple"),
                [instance, int(1), int(2)].as_slice()
            );
        });
    }

    #[test]
    fn class_flags_derive_managed_dict_and_inline_values() {
        reset();
        let plain = value::class_new_full("Plain".to_string(), NONE, Vec::new(), Vec::new());
        let flags =
            value::as_integer(getattr(plain, b"__flags__".as_ptr(), 9)).expect("integer flags");
        assert_eq!(flags & (1 << 4), 1 << 4, "managed dictionary");
        assert_eq!(flags & (1 << 2), 1 << 2, "inline values");
        // The instance reports its class's layout.
        let instance = value::instance_new(plain);
        assert_eq!(
            value::as_integer(getattr(instance, b"__flags__".as_ptr(), 9)),
            Some(flags)
        );

        let slotted = value::class_new_full(
            "NoManagedDict".to_string(),
            NONE,
            Vec::new(),
            vec![("__slots__".to_string(), list(&[string("a"), string("b")]))],
        );
        let slotted_flags =
            value::as_integer(getattr(slotted, b"__flags__".as_ptr(), 9)).expect("integer flags");
        assert_eq!(slotted_flags & (1 << 4), 0);
        assert_eq!(slotted_flags & (1 << 2), 0);

        // A subclass of a variable-sized builtin manages a dictionary but
        // cannot store its values inline.
        let derived = value::class_new_full(
            "VarSizedSubclass".to_string(),
            value::native_class("tuple"),
            Vec::new(),
            Vec::new(),
        );
        let derived_flags =
            value::as_integer(getattr(derived, b"__flags__".as_ptr(), 9)).expect("integer flags");
        assert_eq!(derived_flags & (1 << 4), 1 << 4);
        assert_eq!(derived_flags & (1 << 2), 0);
    }

    #[test]
    fn deleting_instance_dict_detaches_and_rematerialises() {
        reset();
        let class = value::class_new_full("Foo".to_string(), NONE, Vec::new(), Vec::new());
        let instance = value::instance_new(class);
        setattr(instance, b"attr".as_ptr(), 4, int(1));
        let dictionary = getattr(instance, b"__dict__".as_ptr(), 8);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(value::as_dict(dictionary).expect("live dict").len(), 1);

        assert_eq!(delete_attr(instance, b"__dict__".as_ptr(), 8), NONE);
        assert!(!crate::exc::pending(), "{}", message());
        let fresh = getattr(instance, b"__dict__".as_ptr(), 8);
        assert!(
            value::as_dict(fresh)
                .expect("rematerialised dict")
                .is_empty(),
            "deleting __dict__ discards the visible attributes"
        );
        assert_eq!(getattr(instance, b"attr".as_ptr(), 4), NONE);
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
        crate::exc::clear();

        // Later assignments re-materialise storage on the fresh mapping.
        setattr(instance, b"attr".as_ptr(), 4, int(3));
        assert_eq!(getattr(instance, b"attr".as_ptr(), 4), int(3));
        assert!(!crate::exc::pending(), "{}", message());
    }

    #[test]
    fn class_and_slots_attribute_errors_match_cpython() {
        reset();
        let class = value::class_new_full("A".to_string(), NONE, Vec::new(), Vec::new());
        getattr(class, b"x".as_ptr(), 1);
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
        assert_eq!(message(), "type object 'A' has no attribute 'x'");
        crate::exc::clear();
        delete_attr(class, b"x".as_ptr(), 1);
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
        assert_eq!(message(), "type object 'A' has no attribute 'x'");
        crate::exc::clear();

        let slotted = value::class_new_full(
            "B".to_string(),
            NONE,
            Vec::new(),
            vec![
                ("y".to_string(), int(0)),
                ("__slots__".to_string(), list(&[string("z")])),
            ],
        );
        let instance = value::instance_new(slotted);
        getattr(instance, b"x".as_ptr(), 1);
        assert_eq!(message(), "'B' object has no attribute 'x'");
        crate::exc::clear();
        setattr(instance, b"x".as_ptr(), 1, int(0));
        assert_eq!(
            message(),
            "'B' object has no attribute 'x' and no __dict__ for setting new attributes"
        );
        crate::exc::clear();
        setattr(instance, b"y".as_ptr(), 1, int(0));
        assert_eq!(message(), "'B' object attribute 'y' is read-only");
        crate::exc::clear();
        delete_attr(instance, b"y".as_ptr(), 1);
        assert_eq!(message(), "'B' object attribute 'y' is read-only");
        crate::exc::clear();
        // A declared slot still accepts a value.
        setattr(instance, b"z".as_ptr(), 1, int(5));
        assert_eq!(getattr(instance, b"z".as_ptr(), 1), int(5));
        assert!(!crate::exc::pending(), "{}", message());
    }

    #[test]
    fn class_body_class_attribute_overrides_instance_class_lookup() {
        reset();
        let class = value::class_new_full(
            "X".to_string(),
            NONE,
            Vec::new(),
            vec![("__class__".to_string(), int(413))],
        );
        let instance = value::instance_new(class);
        assert_eq!(getattr(instance, b"__class__".as_ptr(), 9), int(413));
        assert_eq!(value::type_class(instance), class);
        assert!(!crate::exc::pending(), "{}", message());
    }

    #[test]
    fn type_setattr_and_delattr_operate_on_class_namespaces() {
        reset();
        let type_builtin = value::builtin_function_new(hydro_ir::Builtin::Type);
        assert!(
            value::as_function(getattr(type_builtin, b"__setattr__".as_ptr(), 11)).is_some(),
            "type.__setattr__ is a bound callable"
        );
        let class = value::class_new_full("A".to_string(), NONE, Vec::new(), Vec::new());
        let target = value::function_new(0, 1, "add".to_string());
        invoke(
            type_builtin,
            "__setattr__",
            &[class, string("__add__"), target],
        );
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(getattr(class, b"__add__".as_ptr(), 7), target);

        invoke(type_builtin, "__delattr__", &[class, string("__add__")]);
        assert!(!crate::exc::pending(), "{}", message());
        getattr(class, b"__add__".as_ptr(), 7);
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
        assert_eq!(message(), "type object 'A' has no attribute '__add__'");
        crate::exc::clear();

        // A non-string name is rejected before any lookup.
        invoke(
            type_builtin,
            "__setattr__",
            &[class, value::bytes_new(b"x".to_vec()), NONE],
        );
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "attribute name must be string, not 'bytes'");
        crate::exc::clear();
    }

    #[test]
    fn assigning_a_code_object_of_another_kind_still_installs_it() {
        reset();
        let plain = value::function_new(0, 0, "plain".to_string());
        let generator = value::function_new_with_flags(
            0,
            0,
            "generator".to_string(),
            value::FUNCTION_FLAG_GENERATOR,
        );
        let code = getattr(generator, b"__code__".as_ptr(), 8);
        assert!(!crate::exc::pending(), "{}", message());
        setattr(plain, b"__code__".as_ptr(), 8, code);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(getattr(plain, b"__code__".as_ptr(), 8), code);
    }
    #[test]
    fn function_attributes_persist_across_function_ref_evaluations() {
        reset();
        // Every `FunctionRef` evaluation materialises a new FunctionObj, so
        // the attribute dictionary has to be keyed by the generated wrapper:
        // `mock.patch.object = ...` must be visible through the next
        // evaluation of `mock.patch`.
        let entry = 0x00d1_57ab_usize;
        let first = value::function_new(entry, 0, "probe".to_string());
        let second = value::function_new(entry, 0, "probe".to_string());
        assert_ne!(first, second);
        setattr(first, b"object".as_ptr(), 6, int(42));
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(getattr(second, b"object".as_ptr(), 6), int(42));

        // `__dict__` is the same dictionary for every reference.
        let left = value::function_dict(first).expect("first function dictionary");
        let right = value::function_dict(second).expect("second function dictionary");
        assert_eq!(left, right);
    }

    /// A native function installed as a class attribute binds its receiver
    /// only when its declared signature names one.
    ///
    /// The `unittest.TestCase` assertion helpers are attached this way: they
    /// are real methods in CPython, so `case.assertStartsWith(s, prefix)` must
    /// bind the case and `msg=` must bind by name. A plain C-level callable
    /// (`class C: f = os.unlink`) declares no receiver and stays unbound.
    #[test]
    fn native_class_attributes_bind_only_with_a_self_signature() {
        reset();
        let class = value::class_new("Case".to_string(), NONE, Vec::new());
        let method = value::native_function_new("unittest", "TestCase.assertStartsWith", 3);
        value::function_set_signature(
            method,
            vec![
                value::ParamMeta {
                    name: "self".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
                value::ParamMeta {
                    name: "value".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
            ],
        );
        value::function_set_full_entry(method, keyword_pair as *const () as usize);
        value::class_set_attr(class, "check".to_string(), method);
        let instance = value::instance_new(class);

        let positional = invoke(instance, "check", &[int(7)]);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(
            value::as_tuple(positional).map(|slots| slots.to_vec()),
            Some(vec![instance, int(7)]),
            "the class attribute binds the receiver before the argument"
        );

        let keyword_pairs = [string("value"), int(9)];
        let keyword = call_kw(
            instance,
            b"check".as_ptr(),
            5,
            0,
            std::ptr::null(),
            1,
            keyword_pairs.as_ptr(),
        );
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(
            value::as_tuple(keyword).map(|slots| slots.to_vec()),
            Some(vec![instance, int(9)]),
            "the receiver binds before a named argument"
        );

        // `class C: cwd = os.getcwd` keeps the C-level callable unbound: the
        // read returns the function itself and no receiver is prepended.
        let unbound = value::native_function_new("os", "getcwd", 0);
        value::class_set_attr(class, "cwd".to_string(), unbound);
        assert_eq!(getattr(instance, b"cwd".as_ptr(), 3), unbound);
        let path = invoke(instance, "cwd", &[]);
        assert!(!crate::exc::pending(), "{}", message());
        assert!(value::as_str(path).is_some_and(|path| !path.is_empty()));

        // `int.__str__` is a slot wrapper, not a plain built-in function.
        // `enum.py` copies it onto an `IntEnum` class, where CPython binds it
        // like any other method descriptor.
        let scalar_str = value::native_function_new("builtins", "__scalar_str__", usize::MAX);
        value::class_set_attr(class, "__str__".to_string(), scalar_str);
        let read = getattr(instance, b"__str__".as_ptr(), 7);
        assert!(matches!(
            value::as_function(read).map(|function| &function.body),
            Some(value::FunctionBody::BoundMethod { .. })
        ));
        assert!(!crate::exc::pending(), "{}", message());
    }

    /// A decorator wrapper stored as a class attribute has the decorated
    /// function in its hidden capture prefix and no dedicated slot for the
    /// receiver, so the receiver belongs in `*args`.
    ///
    /// The binder must seed the collected varargs with the receiver while
    /// still consuming the call's positional arguments and filling
    /// `**kwargs`; dropping the vararg slot from the positional scan rejected
    /// every such call as having too many positional arguments.
    #[test]
    fn decorated_wrapper_method_binds_receiver_into_varargs() {
        reset();
        let class = value::class_new("Wrapped".to_string(), NONE, Vec::new());
        let wrapper = value::closure_new_with_flags(
            keyword_triple as *const () as usize,
            usize::MAX,
            "wrapper".to_string(),
            vec![int(99)],
            0,
        );
        value::function_set_signature(
            wrapper,
            vec![
                value::ParamMeta {
                    name: "\u{0}capture0".to_string(),
                    kind: ParamKind::KwOnly,
                    default: Some(int(99)),
                },
                value::ParamMeta {
                    name: "args".to_string(),
                    kind: ParamKind::VarArg,
                    default: None,
                },
                value::ParamMeta {
                    name: "kwargs".to_string(),
                    kind: ParamKind::KwArg,
                    default: None,
                },
            ],
        );
        value::function_set_full_entry(wrapper, keyword_triple as *const () as usize);
        value::class_set_attr(class, "method".to_string(), wrapper);
        let instance = value::instance_new(class);

        let positional = invoke(instance, "method", &[int(1), int(2)]);
        assert!(!crate::exc::pending(), "{}", message());
        let slots = value::as_tuple(positional).expect("probe returns (capture, args, kwargs)");
        assert_eq!(slots[0], int(99), "the capture keeps its value");
        assert_eq!(
            value::as_tuple(slots[1]).map(|items| items.to_vec()),
            Some(vec![instance, int(1), int(2)]),
            "the receiver is the first collected vararg"
        );
        assert!(value::as_dict(slots[2]).is_some_and(<[(i64, i64)]>::is_empty));

        // The keyword path prepends the receiver the same way, so the wrapper
        // sees it in `*args` while named arguments reach `**kwargs`.
        let keyword_pairs = [string("msg"), int(5)];
        let keyword = call_kw(
            instance,
            b"method".as_ptr(),
            6,
            1,
            [int(3)].as_ptr(),
            1,
            keyword_pairs.as_ptr(),
        );
        assert!(!crate::exc::pending(), "{}", message());
        let slots = value::as_tuple(keyword).expect("probe returns (capture, args, kwargs)");
        assert_eq!(
            value::as_tuple(slots[1]).map(|items| items.to_vec()),
            Some(vec![instance, int(3)])
        );
        let kwargs = value::as_dict(slots[2]).expect("wrapper **kwargs");
        assert_eq!(kwargs.len(), 1);
        assert_eq!(kwargs[0].1, int(5));
    }

    /// A class attribute holding another class (a nested class) is returned
    /// unchanged by the attribute read, so a keyword call reaches the class
    /// constructor itself instead of being rejected as an unknown method.
    #[test]
    fn class_attribute_holding_a_nested_class_forwards_keywords() {
        reset();
        let init = value::function_new(
            keyword_pair as *const () as usize,
            2,
            "__init__".to_string(),
        );
        value::function_set_signature(
            init,
            vec![
                value::ParamMeta {
                    name: "self".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
                value::ParamMeta {
                    name: "kwargs".to_string(),
                    kind: ParamKind::KwArg,
                    default: Some(NONE),
                },
            ],
        );
        value::function_set_full_entry(init, keyword_pair as *const () as usize);
        let inner = value::class_new_full(
            "Inner".to_string(),
            NONE,
            vec![("__init__".to_string(), init, MethodKind::Normal)],
            Vec::new(),
        );
        let outer = value::class_new("Outer".to_string(), NONE, Vec::new());
        value::class_set_attr(outer, "Inner".to_string(), inner);
        let instance = value::instance_new(outer);

        let keyword_pairs = [string("value"), int(3)];
        let created = call_kw(
            instance,
            b"Inner".as_ptr(),
            5,
            0,
            std::ptr::null(),
            1,
            keyword_pairs.as_ptr(),
        );
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(value::instance_class_value(created), Some(inner));
    }

    /// `bytes` case mapping is ASCII-only, so bytes above `0x7f` pass through
    /// unchanged; `bytearray` shares the dispatch and returns a `bytearray`.
    #[test]
    fn bytes_case_mapping_is_ascii_only() {
        reset();
        let data = value::bytes_new(b"hELLO wORLD".to_vec());
        assert_eq!(
            value::as_bytes(invoke(data, "capitalize", &[])),
            Some(&b"Hello world"[..])
        );
        assert_eq!(
            value::as_bytes(invoke(data, "swapcase", &[])),
            Some(&b"Hello World"[..])
        );
        let plain = value::bytes_new(b"hello WORLD"[..].to_vec());
        assert_eq!(
            value::as_bytes(invoke(plain, "title", &[])),
            Some(&b"Hello World"[..])
        );
        // Digits separate words but are not letters themselves.
        let digits = value::bytes_new(b"123abc".to_vec());
        assert_eq!(
            value::as_bytes(invoke(digits, "title", &[])),
            Some(&b"123Abc"[..])
        );
        // Non-ASCII bytes are never case-mapped for `bytes`.
        let high = value::bytes_new(vec![0xe9, 0xff, 0x41, 0x62]);
        assert_eq!(
            value::as_bytes(invoke(high, "capitalize", &[])),
            Some(&[0xe9, 0xff, 0x61, 0x62][..])
        );
        assert_eq!(
            value::as_bytes(invoke(high, "swapcase", &[])),
            Some(&[0xe9, 0xff, 0x61, 0x42][..])
        );
        assert_eq!(
            value::as_bytes(invoke(high, "title", &[])),
            Some(&[0xe9, 0xff, 0x41, 0x62][..])
        );
        assert!(!crate::exc::pending());

        // `bytearray` exposes the same methods and wraps the result back.
        let mutable = value::bytearray_new(b"hELLO WORLD".to_vec());
        for (method, expected) in [
            ("capitalize", &b"Hello world"[..]),
            ("swapcase", &b"Hello world"[..]),
            ("title", &b"Hello World"[..]),
        ] {
            let result = invoke(mutable, method, &[]);
            assert!(!crate::exc::pending(), "{method}: {}", message());
            assert_eq!(
                value::as_bytearray(result).map(Vec::as_slice),
                Some(expected)
            );
        }
        // The zero-argument methods reject extra arguments.
        invoke(data, "title", &[int(1)]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "bytes.title() takes no arguments (1 given)");
    }

    /// `memoryview.cast` accepts CPython's native format characters (and the
    /// `@` prefix), keeps the exporter's byte window, and decodes `tolist`
    /// elements in the requested format.
    #[test]
    fn memoryview_cast_supports_native_formats() {
        reset();
        let buffer = value::bytes_new(b"1234".to_vec());
        let view = value::memoryview_abi(buffer);
        let cast = invoke(view, "cast", &[string("I")]);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(text(getattr(cast, b"format".as_ptr(), 6)), "I");
        assert_eq!(getattr(cast, b"itemsize".as_ptr(), 8), int(4));
        assert_eq!(getattr(cast, b"nbytes".as_ptr(), 6), int(4));
        assert_eq!(
            value::as_bytes(invoke(cast, "tobytes", &[])),
            Some(&b"1234"[..])
        );
        // The full byte window survives the cast, so buffer consumers see the
        // same bytes the exporter holds.
        let expected_element = u32::from_ne_bytes(*b"1234") as i64;
        assert_eq!(
            rendered_list(invoke(cast, "tolist", &[])),
            format!("[{expected_element}]")
        );

        // Casting back to any byte format is allowed; two multi-byte formats
        // are not.
        let again = invoke(cast, "cast", &[string("B")]);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(
            value::as_bytes(invoke(again, "tobytes", &[])),
            Some(&b"1234"[..])
        );
        invoke(cast, "cast", &[string("H")]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "memoryview: cannot cast between two non-byte formats"
        );
        crate::exc::clear();

        // A concrete shape is validated against the buffer size.
        let shaped = invoke(view, "cast", &[string("B"), tuple(&[int(2), int(2)])]);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(
            value::as_bytes(invoke(shaped, "tobytes", &[])),
            Some(&b"1234"[..])
        );

        // '?' elements decode as bools.
        let flags = invoke(view, "cast", &[string("?")]);
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(
            rendered_list(invoke(flags, "tolist", &[])),
            "[True, True, True, True]"
        );
        // `?` is not a byte format for the cast compatibility rule.
        invoke(flags, "cast", &[string("H")]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "memoryview: cannot cast between two non-byte formats"
        );
        crate::exc::clear();
        assert!(!crate::exc::pending());
    }

    /// `memoryview.cast` reports CPython's arity, format and shape errors.
    #[test]
    fn memoryview_cast_validates_arguments_and_formats() {
        reset();
        let buffer = value::bytes_new(b"12345".to_vec());
        let view = value::memoryview_abi(buffer);

        invoke(view, "cast", &[]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "cast() missing required argument 'format' (pos 1)"
        );
        crate::exc::clear();

        invoke(
            view,
            "cast",
            &[string("B"), tuple(&[int(1)]), string("extra")],
        );
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "cast() takes at most 2 arguments (3 given)");
        crate::exc::clear();

        invoke(view, "cast", &[int(1)]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "cast() argument 'format' must be str, not int");
        crate::exc::clear();

        for format in ["x", "2I"] {
            invoke(view, "cast", &[string(format)]);
            assert_eq!(error_tag(), crate::exc::VALUE_ERROR as i64);
            assert_eq!(
                message(),
                "memoryview: destination format must be a native single character format prefixed with an optional '@'"
            );
            crate::exc::clear();
        }

        // Five bytes cannot form whole 4-byte elements.
        invoke(view, "cast", &[string("I")]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "memoryview: length is not a multiple of itemsize"
        );
        crate::exc::clear();

        invoke(view, "cast", &[string("B"), int(2)]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(message(), "shape must be a list or a tuple");
        crate::exc::clear();

        invoke(view, "cast", &[string("B"), tuple(&[int(2), int(3)])]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "memoryview: product(shape) * itemsize != buffer size"
        );
        crate::exc::clear();

        invoke(view, "cast", &[string("B"), tuple(&[string("2")])]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "memoryview.cast(): elements of shape must be integers"
        );
        crate::exc::clear();

        invoke(view, "cast", &[string("B"), tuple(&[int(0)])]);
        assert_eq!(error_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(
            message(),
            "memoryview.cast(): elements of shape must be integers > 0"
        );
        crate::exc::clear();

        // A stepped slice is not C-contiguous, so it cannot be cast.
        let stepped = container::slice(view, NONE, NONE, int(2));
        invoke(stepped, "cast", &[string("B")]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "memoryview: casts are restricted to C-contiguous views"
        );
        crate::exc::clear();

        // An empty buffer with a zero dimension reports the shape/stride form.
        let empty = value::memoryview_abi(value::bytes_new(Vec::new()));
        invoke(empty, "cast", &[string("B"), tuple(&[int(0)])]);
        assert_eq!(error_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            message(),
            "memoryview: cannot cast view with zeros in shape or strides"
        );
        crate::exc::clear();
        assert!(!crate::exc::pending());
    }

    /// Function values answer `__module__`: assigned slots and native bodies
    /// win, builtins report `builtins`, and compiled functions fall back to
    /// their owning module or the entry unit.
    #[test]
    fn function_values_report_their_defining_module() {
        // The global store is process-wide: hold the runtime-state lock while
        // resetting it and asserting on this module's entries.
        let _heap_guard = crate::heap::heap_reset_test_guard();
        crate::core::globals::reset();
        crate::exc::init();
        let module = "methods_function_module_probe";
        let func =
            value::function_new(first_argument as *const () as usize, 1, "probe".to_string());
        crate::heap::add_global_root(func);
        assert_eq!(
            text(getattr(func, b"__module__".as_ptr(), 10)),
            "__main__",
            "an unreachable nested function belongs to the entry unit"
        );
        assert!(!crate::exc::pending(), "{}", message());
        assert_eq!(text(getattr(func, b"__name__".as_ptr(), 8)), "probe");
        assert_eq!(text(getattr(func, b"__qualname__".as_ptr(), 12)), "probe");

        // A module-level binding names the owning module.
        crate::core::globals::set(module, "probe", func);
        assert_eq!(text(getattr(func, b"__module__".as_ptr(), 10)), module);
        assert!(!crate::exc::pending(), "{}", message());

        // An assigned slot wins over the recovered owner.
        let detached = value::function_new(
            first_argument as *const () as usize,
            0,
            "detached".to_string(),
        );
        crate::heap::add_global_root(detached);
        setattr(detached, b"__module__".as_ptr(), 10, string("assigned"));
        assert_eq!(
            text(getattr(detached, b"__module__".as_ptr(), 10)),
            "assigned"
        );

        // Native functions carry their module; builtins report `builtins`.
        let native = value::native_function_new("mymodule", "helper", 1);
        assert_eq!(
            text(getattr(native, b"__module__".as_ptr(), 10)),
            "mymodule"
        );
        let builtin = value::builtin_function_new(hydro_ir::Builtin::Len);
        assert_eq!(
            text(getattr(builtin, b"__module__".as_ptr(), 10)),
            "builtins"
        );
        assert_eq!(text(getattr(builtin, b"__name__".as_ptr(), 8)), "len");
        assert!(!crate::exc::pending());
    }

    /// `inspect.signature` parses `__text_signature__` before the synthesized
    /// code object, so the `operator` factories and their getter objects must
    /// expose CPython's Argument Clinic strings.
    #[test]
    fn native_operator_callables_report_text_signatures() {
        reset();
        let signature = |callable: i64| {
            text(getattr(
                callable,
                b"__text_signature__".as_ptr(),
                "__text_signature__".len(),
            ))
        };
        assert_eq!(
            signature(value::native_function_new(
                "operator",
                "attrgetter",
                usize::MAX
            )),
            "(attr, /, *attrs)"
        );
        assert_eq!(
            signature(value::native_function_new(
                "operator",
                "itemgetter",
                usize::MAX
            )),
            "(item, /, *items)"
        );
        assert_eq!(
            signature(value::native_function_new("operator", "methodcaller", 1)),
            "(name, /, *args, **kwargs)"
        );
        // The callables the factories produce take only their receiver.
        assert_eq!(
            signature(value::attribute_getter_new(vec!["x".to_string()])),
            "(obj, /)"
        );
        assert_eq!(signature(value::item_getter_new(vec![int(0)])), "(obj, /)");
        assert_eq!(
            signature(value::method_caller_new("upper".to_string(), Vec::new())),
            "(obj, /)"
        );
        // A native function without a registered text signature keeps
        // raising `AttributeError`, like a builtin that has none.
        let sqrt = value::native_function_new("math", "sqrt", 1);
        assert_eq!(
            getattr(
                sqrt,
                b"__text_signature__".as_ptr(),
                "__text_signature__".len()
            ),
            NONE
        );
        assert_eq!(error_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
        crate::exc::clear();
    }
}
