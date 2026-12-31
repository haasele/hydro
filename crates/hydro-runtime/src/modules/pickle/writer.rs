//! Native CPython-compatible pickle writer (protocols 0 through 5).
//!
//! Emits the exact opcode stream produced by CPython 3.14's `_pickle` /
//! `pickle` writer, including protocol 4/5 framing, large-payload bypasses,
//! memoization, reduction hooks, `PickleBuffer`, and persistent ids.

use super::opcodes as op;
use super::*;

const FRAME_SIZE_TARGET: usize = 64 * 1024;
const FRAME_SIZE_MIN: usize = 4;
const FRAME_HEADER_SIZE: usize = 9;
const BATCHSIZE: usize = 1000;

/// Open-addressed map keyed by raw object identity for the pickler memo.
///
/// Memo keys are heap-pointer identities, so a compact linear-probing table
/// avoids the generic hashing overhead on every memoized string/container.
struct IdentityMap {
    slots: Vec<Option<(i64, i64)>>,
    len: usize,
}

impl IdentityMap {
    fn new() -> Self {
        IdentityMap {
            slots: vec![None; 16],
            len: 0,
        }
    }

    #[inline]
    fn hash(key: i64) -> usize {
        let mut x = key as u64;
        x ^= x >> 33;
        x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
        x ^= x >> 33;
        (x as usize) & (usize::MAX >> 1)
    }

    #[inline]
    fn get(&self, key: i64) -> Option<i64> {
        let mask = self.slots.len() - 1;
        let mut index = Self::hash(key) & mask;
        loop {
            match self.slots[index] {
                Some((stored, value)) if stored == key => return Some(value),
                Some(_) => index = (index + 1) & mask,
                None => return None,
            }
        }
    }

    fn insert(&mut self, key: i64, value: i64) {
        if (self.len + 1) * 2 > self.slots.len() {
            let new_len = self.slots.len() * 2;
            let mut grown = vec![None; new_len];
            let mask = new_len - 1;
            for (stored, stored_value) in self.slots.drain(..).flatten() {
                let mut index = Self::hash(stored) & mask;
                while grown[index].is_some() {
                    index = (index + 1) & mask;
                }
                grown[index] = Some((stored, stored_value));
            }
            self.slots = grown;
        }
        let mask = self.slots.len() - 1;
        let mut index = Self::hash(key) & mask;
        loop {
            match self.slots[index] {
                Some((stored, _)) if stored == key => {
                    self.slots[index] = Some((key, value));
                    return;
                }
                Some(_) => index = (index + 1) & mask,
                None => {
                    self.slots[index] = Some((key, value));
                    self.len += 1;
                    return;
                }
            }
        }
    }
}

fn pending() -> bool {
    crate::exc::pending()
}

fn raise_pickling(message: &str) -> i64 {
    pickle_pickling_error(message)
}

fn root(obj: i64) -> usize {
    crate::heap::root_values(&[obj])
}

fn root_pair(a: i64, b: i64) -> usize {
    crate::heap::root_values(&[a, b])
}

fn int_value(n: i64) -> i64 {
    value::encode_int(n).unwrap_or_else(|| value::bigint_new(BigInt::from(n)))
}

fn raw_identity(obj: i64) -> i64 {
    if value::is_heap(obj) {
        obj & !value::TAG_MASK
    } else {
        obj
    }
}

fn optional_attr(obj: i64, name: &str) -> Result<Option<i64>, ()> {
    let attribute = crate::core::methods::getattr(obj, name.as_ptr(), name.len());
    if pending() {
        if crate::exc::pending_tag() == crate::exc::ATTRIBUTE_ERROR as i64 {
            crate::exc::clear();
            Ok(None)
        } else {
            Err(())
        }
    } else {
        Ok(Some(attribute))
    }
}

fn is_type_value(v: i64) -> bool {
    value::as_class(v).is_some() || value::builtin_type_class(v).is_some()
}

fn type_display(v: i64) -> String {
    let class = value::type_class(v);
    if let Some(state) = value::as_class(class) {
        let module = value::class_own_lookup(class, "__module__")
            .and_then(|entry| match entry {
                value::ClassEntry::Attr(m) | value::ClassEntry::Method(_, m) => {
                    value::as_str(m).map(str::to_owned)
                }
            })
            .unwrap_or_else(|| "builtins".to_string());
        let qualname = value::class_display_name(class).unwrap_or(state.name.as_str());
        if module.is_empty() || module == "builtins" {
            return qualname.to_string();
        }
        return format!("{module}.{qualname}");
    }
    if let Some(name) = value::class_display_name(class) {
        return name.to_string();
    }
    value::type_name_of(v)
}

fn py_str_repr(text: &str) -> String {
    let value = value::str_alloc(text.to_string());
    let mark = root(value);
    let rendered = value::repr(value);
    crate::heap::release_roots(mark);
    rendered
}

fn validate_write_attr(file: i64) -> Result<(), ()> {
    let mark = root(file);
    let write = crate::core::methods::getattr(file, b"write".as_ptr(), 5);
    crate::heap::release_roots(mark);
    if pending() {
        if crate::exc::pending_tag() == crate::exc::ATTRIBUTE_ERROR as i64 {
            crate::exc::clear();
            raise_pickling("file must have a ' Kul 'write' attribute");
            return Err(());
        }
        return Err(());
    }
    let _ = write;
    Ok(())
}

fn call_one(function: i64, argument: i64) -> Result<i64, ()> {
    let mark = root_pair(function, argument);
    let result = crate::core::builtins::call(function, 1, &argument as *const i64);
    crate::heap::release_roots(mark);
    if pending() {
        Err(())
    } else {
        Ok(result)
    }
}

fn mapping_lookup(table: i64, key: i64) -> Result<Option<i64>, ()> {
    if table == NONE {
        return Ok(None);
    }
    let mark = root_pair(table, key);
    if let Some(data) = value::as_dict_data(table) {
        let found = data.find(key);
        if pending() {
            crate::heap::release_roots(mark);
            return Err(());
        }
        let result = found.map(|index| data.entries()[index].1);
        crate::heap::release_roots(mark);
        return Ok(result);
    }
    let result = crate::core::methods::call(
        table,
        b"get".as_ptr(),
        3,
        1,
        &key as *const i64,
    );
    crate::heap::release_roots(mark);
    if pending() {
        return Err(());
    }
    if result == NONE {
        Ok(None)
    } else {
        Ok(Some(result))
    }
}

fn copyreg_dispatch_table() -> Result<Option<i64>, ()> {
    let imported = if let Some(module) = crate::modules::registry_lookup("copyreg") {
        if module == NONE {
            return Ok(None);
        }
        module
    } else {
        let name = value::str_alloc("copyreg".to_string());
        let mark = root(name);
        let imported = crate::modules::builtins::import_from_core(std::slice::from_ref(&name));
        crate::heap::release_roots(mark);
        if pending() {
            crate::exc::clear();
            return Ok(None);
        }
        imported
    };
    let mark = root(imported);
    let table = optional_attr(imported, "dispatch_table");
    crate::heap::release_roots(mark);
    table
}

fn reverse_import_name(module: &str, name: &str) -> (String, String) {
    let special = match (module, name) {
        ("builtins", "range") => Some(("__builtin__", "xrange")),
        ("builtins", "chr") => Some(("__builtin__", "unichr")),
        ("builtins", "int") => Some(("__builtin__", "long")),
        ("builtins", "str") => Some(("__builtin__", "unicode")),
        ("builtins", "zip") => Some(("itertools", "izip")),
        ("builtins", "map") => Some(("itertools", "imap")),
        ("builtins", "filter") => Some(("itertools", "ifilter")),
        ("itertools", "filterfalse") => Some(("itertools", "ifilterfalse")),
        ("itertools", "zip_longest") => Some(("itertools", "izip_longest")),
        ("functools", "reduce") => Some(("__builtin__", "reduce")),
        ("sys", "intern") => Some(("__builtin__", "intern")),
        _ => None,
    };
    if let Some((m, n)) = special {
        return (m.to_string(), n.to_string());
    }
    if module == "builtins" {
        let exceptions = [
            "ArithmeticError", "AssertionError", "AttributeError", "BaseException",
            "BufferError", "BytesWarning", "DeprecationWarning", "EOFError",
            "EnvironmentError", "Exception", "FloatingPointError", "FutureWarning",
            "GeneratorExit", "IOError", "ImportError", "ImportWarning",
            "IndentationError", "IndexError", "KeyError", "KeyboardInterrupt",
            "LookupError", "MemoryError", "NameError", "NotImplementedError",
            "OSError", "OverflowError", "PendingDeprecationWarning", "ReferenceError",
            "RuntimeError", "RuntimeWarning", "StopIteration", "SyntaxError",
            "SyntaxWarning", "SystemError", "SystemExit", "TabError", "TypeError",
            "UnboundLocalError", "UnicodeDecodeError", "UnicodeEncodeError",
            "UnicodeError", "UnicodeTranslateError", "UnicodeWarning", "UserWarning",
            "ValueError", "Warning", "ZeroDivisionError", "BrokenPipeError",
            "ChildProcessError", "ConnectionAbortedError", "ConnectionError",
            "ConnectionRefusedError", "ConnectionResetError", "FileExistsError",
            "FileNotFoundError", "InterruptedError", "IsADirectoryError",
            "NotADirectoryError", "PermissionError", "ProcessLookupError",
            "TimeoutError",
        ];
        if exceptions.contains(&name) {
            return ("exceptions".to_string(), name.to_string());
        }
        return ("__builtin__".to_string(), name.to_string());
    }
    let import_reverse = match module {
        "copyreg" => Some("copy_reg"),
        "queue" => Some("Queue"),
        "socketserver" => Some("SocketServer"),
        "configparser" => Some("ConfigParser"),
        "reprlib" => Some("repr"),
        "thread" => Some("_thread"),
        "dummy_thread" => Some("_dummy_thread"),
        "dbm" => Some("dbm"),
        "dbm.bsd" => Some("dbhash"),
        "dbm.dumb" => Some("dumbdbm"),
        "dbm.gnu" => Some("gdbm"),
        "dbm.ndbm" => Some("dbm"),
        "xmlrpc.client" => Some("xmlrpclib"),
        "xmlrpc.server" => Some("SimpleXMLRPCServer"),
        "http.client" => Some("httplib"),
        "html.entities" => Some("htmlentitydefs"),
        "html.parser" => Some("HTMLParser"),
        "http.cookies" => Some("Cookie"),
        "http.cookiejar" => Some("cookielib"),
        "http.server" => Some("BaseHTTPServer"),
        "test.support" => Some("test.test_support"),
        "subprocess" => Some("commands"),
        "urllib.parse" => Some("urlparse"),
        "urllib.robotparser" => Some("robotparser"),
        "urllib.request" => Some("urllib2"),
        "collections.abc" => Some("_abcoll"),
        "tkinter" => Some("Tkinter"),
        "tkinter.filedialog" => Some("tkFileDialog"),
        "tkinter.simpledialog" => Some("tkSimpleDialog"),
        "tkinter.colorchooser" => Some("tkColorChooser"),
        "tkinter.commondialog" => Some("tkCommonDialog"),
        "tkinter.dialog" => Some("Dialog"),
        "tkinter.dnd" => Some("Tkdnd"),
        "tkinter.font" => Some("tkFont"),
        "tkinter.messagebox" => Some("tkMessageBox"),
        "tkinter.scrolledtext" => Some("ScrolledText"),
        "tkinter.constants" => Some("Tkconstants"),
        "tkinter.ttk" => Some("ttk"),
        "winreg" => Some("_winreg"),
        _ => None,
    };
    if let Some(old) = import_reverse {
        return (old.to_string(), name.to_string());
    }
    (module.to_string(), name.to_string())
}

fn fix_imports_reverse(module: &str, name: &str) -> (String, String) {
    reverse_import_name(module, name)
}

enum Sink {
    Memory(Vec<u8>),
    File(i64),
}

impl Sink {
    fn write(&mut self, bytes: &[u8]) -> Result<(), ()> {
        if bytes.is_empty() {
            return Ok(());
        }
        match self {
            Sink::Memory(out) => {
                out.extend_from_slice(bytes);
                Ok(())
            }
            Sink::File(file) => {
                let data = value::bytes_new(bytes.to_vec());
                let mark = root_pair(*file, data);
                let result = crate::core::methods::call(
                    *file,
                    b"write".as_ptr(),
                    5,
                    1,
                    &data as *const i64,
                );
                crate::heap::release_roots(mark);
                if pending() {
                    Err(())
                } else {
                    let _ = result;
                    Ok(())
                }
            }
        }
    }
}

struct Writer {
    sink: Sink,
    proto: i64,
    bin: bool,
    framing: bool,
    frame: Vec<u8>,
    frame_active: bool,
    fix_imports: bool,
    buffer_callback: i64,
    instance: Option<i64>,
    persistent_hook: Option<i64>,
    reducer_hook: Option<i64>,
    dispatch_table: Option<i64>,
    copyreg_checked: bool,
    copyreg_table: Option<i64>,
    memo_dict: Option<i64>,
    memo_entries: IdentityMap,
    /// List of the memoized objects when there is no `memo_dict`. The memo is
    /// keyed by address, so a reduce value or a state dictionary that is
    /// collected during the dump would hand its slot to the next object there.
    memo_keep: i64,
    memo_next: i64,
    latin1_name: Option<i64>,
    codecs_encode: Option<i64>,
    scratch: Vec<Vec<i64>>,
}

impl Writer {
    fn new(
        sink: Sink,
        proto: i64,
        fix_imports: bool,
        buffer_callback: i64,
        instance: Option<i64>,
        memo_dict: Option<i64>,
    ) -> Result<Self, ()> {
        let memo_keep = if memo_dict.is_none() {
            value::list_new(Vec::new())
        } else {
            NONE
        };
        // Every caller releases its own marker after the dump.
        crate::heap::push_scoped_root(memo_keep);
        let mut writer = Writer {
            sink,
            proto,
            bin: proto > 0,
            framing: false,
            frame: if proto >= 4 {
                Vec::with_capacity(FRAME_SIZE_TARGET + FRAME_HEADER_SIZE)
            } else {
                Vec::new()
            },
            frame_active: false,
            fix_imports,
            buffer_callback,
            instance,
            persistent_hook: None,
            reducer_hook: None,
            dispatch_table: None,
            copyreg_checked: false,
            copyreg_table: None,
            memo_dict,
            memo_entries: IdentityMap::new(),
            memo_keep,
            memo_next: 0,
            latin1_name: None,
            codecs_encode: None,
            scratch: Vec::new(),
        };
        if let Some(instance) = instance {
            writer.configure_instance(instance)?;
        }
        if let Some(memo) = memo_dict {
            if let Some(entries) = value::as_dict(memo) {
                let mut max_slot: i64 = -1;
                for &(_, item) in entries {
                    if let Some(tuple) = value::as_tuple(item) {
                        if tuple.len() >= 2 {
                            let slot = value::as_integer(tuple[0])
                                .or_else(|| value::as_bigint(tuple[0]).and_then(|n| n.to_i64()))
                                .unwrap_or(0);
                            let obj = tuple[1];
                            writer.memo_entries.insert(raw_identity(obj), slot);
                            if slot > max_slot {
                                max_slot = slot;
                            }
                        }
                    }
                }
                writer.memo_next = if max_slot >= 0 { max_slot + 1 } else { 0 };
            }
        }
        Ok(writer)
    }

    fn configure_instance(&mut self, instance: i64) -> Result<(), ()> {
        if let Some(own) = value::instance_attr(instance, "dispatch_table") {
            self.dispatch_table = Some(own);
        } else {
            let class = value::instance_class_value(instance);
            let has_class_table = class
                .and_then(|class| value::class_lookup(class, "dispatch_table"))
                .is_some();
            if has_class_table {
                if let Some(table) = optional_attr(instance, "dispatch_table")? {
                    self.dispatch_table = Some(table);
                }
            }
        }
        let default_persistent = if let Some(own) = value::instance_attr(instance, "persistent_id") {
            let _ = own;
            false
        } else if let Some(class) = value::instance_class_value(instance) {
            match value::class_lookup(class, "persistent_id") {
                Some(value::ClassEntry::Method(_, function))
                | Some(value::ClassEntry::Attr(function)) => {
                    value::function_native_name(function) == Some("Pickler.persistent_id")
                }
                None => false,
            }
        } else {
            false
        };
        if !default_persistent {
            if let Some(hook) = optional_attr(instance, "persistent_id")? {
                self.persistent_hook = Some(hook);
            }
        }
        if let Some(hook) = optional_attr(instance, "reducer_override")? {
            self.reducer_hook = Some(hook);
        }
        Ok(())
    }

    fn begin_dump(&mut self) -> Result<(), ()> {
        if self.proto >= 2 {
            let header = [op::PROTO, self.proto as u8];
            self.sink.write(&header)?;
        }
        self.framing = self.proto >= 4;
        self.frame_active = false;
        self.frame.clear();
        Ok(())
    }

    fn finish_dump(&mut self) -> Result<(), ()> {
        self.write_bytes_slice(std::slice::from_ref(&op::STOP))?;
        if self.framing {
            self.commit_frame(true)?;
        }
        Ok(())
    }

    fn into_output(self) -> Option<Vec<u8>> {
        match self.sink {
            Sink::Memory(bytes) => Some(bytes),
            Sink::File(_) => None,
        }
    }

    fn write_raw(&mut self, bytes: &[u8]) -> Result<(), ()> {
        self.sink.write(bytes)
    }

    fn write_bytes_slice(&mut self, bytes: &[u8]) -> Result<(), ()> {
        if !self.framing {
            return self.sink.write(bytes);
        }
        if !self.frame_active {
            self.frame_active = true;
            self.frame.clear();
        }
        self.frame.extend_from_slice(bytes);
        Ok(())
    }

    fn commit_frame(&mut self, force: bool) -> Result<(), ()> {
        if !self.framing || !self.frame_active {
            return Ok(());
        }
        if self.frame.len() < FRAME_SIZE_TARGET && !force {
            return Ok(());
        }
        let len = self.frame.len();
        self.frame_active = false;
        if len == 0 {
            self.frame.clear();
            return Ok(());
        }
        let result = if len >= FRAME_SIZE_MIN {
            let mut header = [0u8; FRAME_HEADER_SIZE];
            header[0] = op::FRAME;
            header[1..].copy_from_slice(&(len as u64).to_le_bytes());
            let sink = &mut self.sink;
            let frame = &self.frame;
            match sink.write(&header) {
                Ok(()) => sink.write(frame),
                Err(()) => Err(()),
            }
        } else {
            self.sink.write(&self.frame)
        };
        self.frame.clear();
        result
    }

    fn boundary(&mut self) -> Result<(), ()> {
        if self.framing && self.frame_active && self.frame.len() >= FRAME_SIZE_TARGET {
            self.commit_frame(false)?;
        }
        Ok(())
    }

    fn write_large_payload(&mut self, header: &[u8], payload: &[u8]) -> Result<(), ()> {
        if self.framing {
            self.commit_frame(true)?;
        }
        self.write_raw(header)?;
        self.write_raw(payload)?;
        Ok(())
    }

    fn write_payload(&mut self, header: &[u8], payload: &[u8]) -> Result<(), ()> {
        if payload.len() >= FRAME_SIZE_TARGET {
            self.write_large_payload(header, payload)
        } else {
            self.write_bytes_slice(header)?;
            self.write_bytes_slice(payload)
        }
    }

    fn memo_get_slot(&self, obj: i64) -> Option<i64> {
        self.memo_entries.get(raw_identity(obj))
    }

    fn emit_memo_put(&mut self, idx: i64) -> Result<(), ()> {
        if self.proto >= 4 {
            return self.write_bytes_slice(&[op::MEMOIZE]);
        }
        if self.bin {
            if idx < 256 {
                let data = [op::BINPUT, idx as u8];
                return self.write_bytes_slice(&data);
            }
            if idx <= 0xffff_ffff {
                let mut data = [0u8; 5];
                data[0] = op::LONG_BINPUT;
                data[1..].copy_from_slice(&(idx as u32).to_le_bytes());
                return self.write_bytes_slice(&data);
            }
            raise_pickling("memo id too large for LONG_BINPUT");
            return Err(());
        }
        let text = format!("{idx}\n");
        let mut data = Vec::with_capacity(1 + text.len());
        data.push(op::PUT);
        data.extend_from_slice(text.as_bytes());
        self.write_bytes_slice(&data)
    }

    fn emit_memo_get(&mut self, idx: i64) -> Result<(), ()> {
        if !self.bin {
            let text = format!("{idx}\n");
            let mut data = Vec::with_capacity(1 + text.len());
            data.push(op::GET);
            data.extend_from_slice(text.as_bytes());
            return self.write_bytes_slice(&data);
        }
        if idx < 256 {
            let data = [op::BINGET, idx as u8];
            self.write_bytes_slice(&data)
        } else if (0..=0xffff_ffff).contains(&idx) {
            let mut data = [0u8; 5];
            data[0] = op::LONG_BINGET;
            data[1..].copy_from_slice(&(idx as u32).to_le_bytes());
            self.write_bytes_slice(&data)
        } else {
            raise_pickling("memo id too large for LONG_BINGET");
            Err(())
        }
    }

    fn memo_put(&mut self, obj: i64) -> Result<(), ()> {
        let idx = self.memo_next;
        self.memo_next += 1;
        self.memo_entries.insert(raw_identity(obj), idx);
        if let Some(dict) = self.memo_dict {
            let mark = root_pair(obj, dict);
            let key = int_value(raw_identity(obj));
            crate::heap::push_scoped_root(key);
            let slot_value = int_value(idx);
            crate::heap::push_scoped_root(slot_value);
            let item = value::tuple_new(vec![slot_value, obj]);
            crate::heap::push_scoped_root(item);
            crate::container::dict_set(dict, key, item);
            crate::heap::release_roots(mark);
            if pending() {
                return Err(());
            }
        } else if let Some(mut kept) = value::list_items_mut(self.memo_keep) {
            kept.push(obj);
            crate::heap::write_barrier_edge(self.memo_keep, obj);
        }
        self.emit_memo_put(idx)
    }

    fn serialize(&mut self, obj: i64) -> Result<(), ()> {
        self.begin_dump()?;
        self.save(obj)?;
        self.finish_dump()
    }

    fn save(&mut self, obj: i64) -> Result<(), ()> {
        self.save_with(obj, true)
    }

    fn save_with(&mut self, obj: i64, save_persistent_id: bool) -> Result<(), ()> {
        let mark = root(obj);
        let result = self.save_inner(obj, save_persistent_id);
        crate::heap::release_roots(mark);
        result
    }

    fn save_inner(&mut self, obj: i64, save_persistent_id: bool) -> Result<(), ()> {
        self.boundary()?;
        if save_persistent_id {
            if let Some(hook) = self.persistent_hook {
                let pid = call_one(hook, obj)?;
                if pending() {
                    return Err(());
                }
                if pid != NONE {
                    return self.save_pers(pid);
                }
            }
        }
        if obj == NONE {
            return self.write_bytes_slice(&[op::NONE]);
        }
        if obj == TRUE || obj == FALSE {
            if self.proto >= 2 {
                let code = if obj == TRUE { op::NEWTRUE } else { op::NEWFALSE };
                return self.write_bytes_slice(&[code]);
            }
            let data: &[u8] = if obj == TRUE { b"I01\n" } else { b"I00\n" };
            return self.write_bytes_slice(data);
        }
        if value::is_int(obj) || value::is_bigint(obj) {
            return self.save_long(obj);
        }
        if value::as_instance(obj).is_none() {
            if let Some(number) = value::as_float(obj) {
                if self.bin {
                    let mut data = [0u8; 9];
                    data[0] = op::BINFLOAT;
                    data[1..].copy_from_slice(&number.to_bits().to_be_bytes());
                    return self.write_bytes_slice(&data);
                }
                return self.save_float(obj);
            }
        }
        if let Some(slot) = self.memo_get_slot(obj) {
            return self.emit_memo_get(slot);
        }
        if let Some(bytes) = value::plain_bytes(obj) {
            return self.save_bytes(obj, bytes);
        }
        if let Some(text) = value::plain_str_data(obj) {
            return self.save_unicode(obj, text.as_str());
        }
        if value::as_instance(obj).is_none() {
            if let Some(items) = value::as_list(obj) {
                let mut snapshot = self.scratch.pop().unwrap_or_default();
                snapshot.clear();
                snapshot.extend_from_slice(items);
                let mark = crate::heap::root_values(&snapshot);
                let result = self.save_list(obj, &snapshot);
                crate::heap::release_roots(mark);
                self.return_scratch(snapshot);
                return result;
            }
            if let Some(data) = value::as_dict_data(obj) {
                let entries = data.entries();
                let mut snapshot = self.scratch.pop().unwrap_or_default();
                snapshot.clear();
                snapshot.reserve(entries.len() * 2);
                for &(key, value) in entries {
                    snapshot.push(key);
                    snapshot.push(value);
                }
                let mark = crate::heap::root_values(&snapshot);
                let result = self.save_dict(obj, &snapshot);
                crate::heap::release_roots(mark);
                self.return_scratch(snapshot);
                return result;
            }
            if let Some(items) = value::as_tuple(obj) {
                let mut snapshot = self.scratch.pop().unwrap_or_default();
                snapshot.clear();
                snapshot.extend_from_slice(items);
                let mark = crate::heap::root_values(&snapshot);
                let result = self.save_tuple(obj, &snapshot);
                crate::heap::release_roots(mark);
                self.return_scratch(snapshot);
                return result;
            }
            if value::is_plain_set(obj) {
                let mut snapshot = self.scratch.pop().unwrap_or_default();
                snapshot.clear();
                if let Some(items) = value::as_set(obj) {
                    snapshot.extend_from_slice(items);
                }
                let mark = crate::heap::root_values(&snapshot);
                let result = self.save_set(obj, &snapshot);
                crate::heap::release_roots(mark);
                self.return_scratch(snapshot);
                return result;
            }
        }
        if value::is_exact_frozenset(obj) {
            let mut snapshot = self.scratch.pop().unwrap_or_default();
            snapshot.clear();
            if let Some(items) = value::as_frozenset(obj) {
                snapshot.extend_from_slice(items);
            }
            let mark = crate::heap::root_values(&snapshot);
            let result = self.save_frozenset(obj, &snapshot);
            crate::heap::release_roots(mark);
            self.return_scratch(snapshot);
            return result;
        }
        if value::as_instance(obj).is_none() {
            if let Some(bytes) = value::as_bytearray(obj) {
                return self.save_bytearray(obj, bytes.clone());
            }
        }
        let buffer_class = pickle_buffer_class();
        if value::as_instance(obj).is_some_and(|state| state.class == buffer_class) {
            return self.save_picklebuffer(obj);
        }
        if let Some(hook) = self.reducer_hook {
            let result = call_one(hook, obj)?;
            if pending() {
                return Err(());
            }
            if result != value::NOT_IMPLEMENTED {
                return self.process_reduce(result, obj);
            }
        }
        if is_type_value(obj) {
            return self.save_type(obj);
        }
        if let Some(function) = value::as_function(obj) {
            let direct_global = !matches!(
                &function.body,
                value::FunctionBody::Partial { .. }
                    | value::FunctionBody::BoundMethod { .. }
                    | value::FunctionBody::AttributeGetter { .. }
                    | value::FunctionBody::ItemGetter { .. }
                    | value::FunctionBody::MethodCaller { .. }
            );
            if direct_global {
                return self.save_global(obj, None);
            }
        }
        if let Some(reducer) = self.lookup_dispatch_reducer(obj)? {
            let reduce_value = call_one(reducer, obj)?;
            if pending() {
                return Err(());
            }
            return self.process_reduce(reduce_value, obj);
        }
        if let Some(reduce_ex) = optional_attr(obj, "__reduce_ex__")? {
            let protocol = int_value(self.proto);
            let mark = root_pair(reduce_ex, protocol);
            let reduce_value = crate::core::builtins::call(
                reduce_ex,
                1,
                &protocol as *const i64,
            );
            crate::heap::release_roots(mark);
            if pending() {
                return Err(());
            }
            return self.process_reduce(reduce_value, obj);
        }
        if let Some(reduce) = optional_attr(obj, "__reduce__")? {
            let reduce_value = crate::core::builtins::call(reduce, 0, std::ptr::null());
            if pending() {
                return Err(());
            }
            return self.process_reduce(reduce_value, obj);
        }
        raise_pickling(&format!(
            "Can't pickle {} object",
            type_display(obj)
        ));
        Err(())
    }

    fn return_scratch(&mut self, mut buffer: Vec<i64>) {
        buffer.clear();
        if self.scratch.len() < 32 {
            self.scratch.push(buffer);
        }
    }

    fn lookup_dispatch_reducer(&mut self, obj: i64) -> Result<Option<i64>, ()> {
        let table = if let Some(table) = self.dispatch_table {
            Some(table)
        } else if !self.copyreg_checked {
            self.copyreg_checked = true;
            let table = copyreg_dispatch_table()?;
            self.copyreg_table = table;
            table
        } else {
            self.copyreg_table
        };
        let Some(table) = table else {
            return Ok(None);
        };
        if table == NONE {
            return Ok(None);
        }
        let key = value::type_class(obj);
        mapping_lookup(table, key)
    }

    fn save_pers(&mut self, pid: i64) -> Result<(), ()> {
        if self.bin {
            self.save_with(pid, false)?;
            self.write_bytes_slice(&[op::BINPERSID])
        } else {
            let str_function = crate::modules::module_get_by_name("builtins", "str");
            if pending() {
                return Err(());
            }
            let text_value = call_one(str_function, pid)?;
            let text = match value::as_str(text_value) {
                Some(text) => text.to_string(),
                None => {
                    raise_pickling("persistent IDs in protocol 0 must be ASCII strings");
                    return Err(());
                }
            };
            if !text.is_ascii() {
                raise_pickling("persistent IDs in protocol 0 must be ASCII strings");
                return Err(());
            }
            let mut data = Vec::with_capacity(1 + text.len() + 1);
            data.push(op::PERSID);
            data.extend_from_slice(text.as_bytes());
            data.push(b'\n');
            self.write_bytes_slice(&data)
        }
    }

    fn quick_large_write(&mut self, header: &[u8], payload: &[u8]) -> Result<(), ()> {
        self.write_payload(header, payload)
    }

    fn save_long(&mut self, obj: i64) -> Result<(), ()> {
        if let Some(val) = value::as_integer(obj) {
            if self.bin {
                if (0..=0xff).contains(&val) {
                    return self.write_bytes_slice(&[op::BININT1, val as u8]);
                }
                if (0..=0xffff).contains(&val) {
                    let mut data = [0u8; 3];
                    data[0] = op::BININT2;
                    data[1..].copy_from_slice(&(val as u16).to_le_bytes());
                    return self.write_bytes_slice(&data);
                }
                if (i32::MIN as i64..=i32::MAX as i64).contains(&val) {
                    let mut data = [0u8; 5];
                    data[0] = op::BININT;
                    data[1..].copy_from_slice(&(val as i32).to_le_bytes());
                    return self.write_bytes_slice(&data);
                }
            } else if (i32::MIN as i64..=i32::MAX as i64).contains(&val) {
                let text = format!("{val}\n");
                let mut data = Vec::with_capacity(1 + text.len());
                data.push(op::INT);
                data.extend_from_slice(text.as_bytes());
                return self.write_bytes_slice(&data);
            } else {
                let text = format!("{val}L\n");
                let mut data = Vec::with_capacity(1 + text.len());
                data.push(op::LONG);
                data.extend_from_slice(text.as_bytes());
                return self.write_bytes_slice(&data);
            }
        }
        let number = match value::as_integer(obj) {
            Some(val) => BigInt::from(val),
            None => match value::to_bigint(obj) {
                Some(number) => number,
                None => {
                    raise_pickling("int too large to pickle");
                    return Err(());
                }
            },
        };
        let signed32 = number >= BigInt::from(i32::MIN) && number <= BigInt::from(i32::MAX);
        if signed32 && !self.bin {
            let text = format!("{number}\n");
            let mut data = Vec::with_capacity(1 + text.len());
            data.push(op::INT);
            data.extend_from_slice(text.as_bytes());
            return self.write_bytes_slice(&data);
        }
        if self.proto >= 2 {
            let bytes = encode_long(&number);
            if bytes.len() > 0x7fff_ffff {
                crate::exc::raise_with_message(OVERFLOW_ERROR, "int too large to pickle");
                return Err(());
            }
            if bytes.len() < 256 {
                let mut header = [0u8; 2];
                header[0] = op::LONG1;
                header[1] = bytes.len() as u8;
                self.write_bytes_slice(&header)?;
            } else {
                let mut header = [0u8; 5];
                header[0] = op::LONG4;
                header[1..].copy_from_slice(&(bytes.len() as i32).to_le_bytes());
                self.write_bytes_slice(&header)?;
            }
            return self.write_bytes_slice(&bytes);
        }
        let text = format!("{number}L\n");
        let mut data = Vec::with_capacity(1 + text.len());
        data.push(op::LONG);
        data.extend_from_slice(text.as_bytes());
        self.write_bytes_slice(&data)
    }

    fn save_float(&mut self, obj: i64) -> Result<(), ()> {
        let Some(number) = value::as_float(obj) else {
            raise_pickling("float expected");
            return Err(());
        };
        if self.bin {
            let mut data = [0u8; 9];
            data[0] = op::BINFLOAT;
            data[1..].copy_from_slice(&number.to_bits().to_be_bytes());
            return self.write_bytes_slice(&data);
        }
        let text = value::format_float(number);
        let mut data = Vec::with_capacity(2 + text.len());
        data.push(op::FLOAT);
        data.extend_from_slice(text.as_bytes());
        data.push(b'\n');
        self.write_bytes_slice(&data)
    }

    fn bytes_header(&self, len: usize, readonly: bool) -> Result<Vec<u8>, ()> {
        if readonly {
            if len <= 0xff {
                return Ok(vec![op::SHORT_BINBYTES, len as u8]);
            }
            if len <= 0xffff_ffff {
                let mut header = vec![op::BINBYTES];
                header.extend_from_slice(&(len as u32).to_le_bytes());
                return Ok(header);
            }
            if self.proto >= 4 {
                let mut header = vec![op::BINBYTES8];
                header.extend_from_slice(&(len as u64).to_le_bytes());
                return Ok(header);
            }
            crate::exc::raise_with_message(
                OVERFLOW_ERROR,
                "serializing a bytes object larger than 4 GiB requires pickle protocol 4 or higher",
            );
            return Err(());
        }
        let mut header = vec![op::BYTEARRAY8];
        header.extend_from_slice(&(len as u64).to_le_bytes());
        Ok(header)
    }

    fn latin1_name(&mut self) -> i64 {
        if let Some(item) = self.latin1_name {
            return item;
        }
        let item = value::str_alloc("latin1".to_string());
        crate::heap::push_scoped_root(item);
        self.latin1_name = Some(item);
        item
    }

    fn codecs_encode(&mut self) -> Result<i64, ()> {
        if let Some(item) = self.codecs_encode {
            return Ok(item);
        }
        let mut item = crate::modules::module_get_by_name("_codecs", "encode");
        if pending() {
            crate::exc::clear();
            item = value::native_function_new("_codecs", "encode", 2);
        }
        if item == NONE {
            item = value::native_function_new("_codecs", "encode", 2);
        }
        crate::heap::push_scoped_root(item);
        self.codecs_encode = Some(item);
        Ok(item)
    }

    fn save_buffer_data(
        &mut self,
        obj: i64,
        data: &[u8],
        readonly: bool,
    ) -> Result<(), ()> {
        let header = self.bytes_header(data.len(), readonly)?;
        if data.len() >= FRAME_SIZE_TARGET {
            self.write_large_payload(&header, data)?;
        } else {
            self.write_bytes_slice(&header)?;
            self.write_bytes_slice(data)?;
        }
        self.memo_put(obj)
    }

    fn save_bytes(&mut self, obj: i64, data: &[u8]) -> Result<(), ()> {
        let owned = data.to_vec();
        if self.proto < 3 {
            if owned.is_empty() {
                let callable = crate::modules::module_get_by_name("builtins", "bytes");
                if pending() {
                    return Err(());
                }
                let args = value::tuple_new(Vec::new());
                let mark = root_pair(callable, args);
                let reduce = value::tuple_new(vec![callable, args]);
                crate::heap::push_scoped_root(reduce);
                let result = self.save_reduce(obj, reduce);
                crate::heap::release_roots(mark);
                return result;
            }
            let Ok(encode) = self.codecs_encode() else {
                return Err(());
            };
            let latin1 = value::str_from_codes(owned.iter().map(|byte| *byte as u32));
            let latin1_value = value::str_alloc(latin1);
            let latin_name = self.latin1_name();
            let mark = crate::heap::root_values(&[encode, latin1_value, latin_name]);
            let args = value::tuple_new(vec![latin1_value, latin_name]);
            crate::heap::push_scoped_root(args);
            let reduce = value::tuple_new(vec![encode, args]);
            crate::heap::push_scoped_root(reduce);
            let result = self.save_reduce(obj, reduce);
            crate::heap::release_roots(mark);
            return result;
        }
        self.save_buffer_data(obj, &owned, true)
    }

    fn save_bytearray(&mut self, obj: i64, data: Vec<u8>) -> Result<(), ()> {
        if self.proto < 5 {
            let callable = crate::modules::module_get_by_name("builtins", "bytearray");
            if pending() {
                return Err(());
            }
            let mark = root(callable);
            let args = if data.is_empty() {
                value::tuple_new(Vec::new())
            } else {
                let bytes = value::bytes_new(data);
                crate::heap::push_scoped_root(bytes);
                value::tuple_new(vec![bytes])
            };
            crate::heap::push_scoped_root(args);
            let reduce = value::tuple_new(vec![callable, args]);
            crate::heap::push_scoped_root(reduce);
            let result = self.save_reduce(obj, reduce);
            crate::heap::release_roots(mark);
            return result;
        }
        self.save_buffer_data(obj, &data, false)
    }

    fn encode_str_surrogatepass(text: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity(text.len());
        for code in value::str_codes(text) {
            if code <= 0x7f {
                out.push(code as u8);
            } else if code <= 0x7ff {
                out.push(0xc0 | ((code >> 6) & 0x1f) as u8);
                out.push(0x80 | (code & 0x3f) as u8);
            } else if code <= 0xffff {
                out.push(0xe0 | ((code >> 12) & 0x0f) as u8);
                out.push(0x80 | ((code >> 6) & 0x3f) as u8);
                out.push(0x80 | (code & 0x3f) as u8);
            } else {
                out.push(0xf0 | ((code >> 18) & 0x07) as u8);
                out.push(0x80 | ((code >> 12) & 0x3f) as u8);
                out.push(0x80 | ((code >> 6) & 0x3f) as u8);
                out.push(0x80 | (code & 0x3f) as u8);
            }
        }
        out
    }

    fn escape_unicode_proto0(text: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity(text.len());
        for code in value::str_codes(text) {
            if code >= 0x10000 {
                out.extend_from_slice(format!("\\U{:08x}", code).as_bytes());
            } else if code >= 256
                || code == b'\\' as u32
                || code == 0
                || code == b'\n' as u32
                || code == b'\r' as u32
                || code == 0x1a
            {
                out.extend_from_slice(format!("\\u{:04x}", code).as_bytes());
            } else {
                out.push(code as u8);
            }
        }
        out
    }

    fn save_unicode(&mut self, obj: i64, text: &str) -> Result<(), ()> {
        if !self.bin {
            let encoded = Self::escape_unicode_proto0(text);
            self.write_bytes_slice(&[op::UNICODE])?;
            self.write_bytes_slice(&encoded)?;
            self.write_bytes_slice(b"\n")?;
            return self.memo_put(obj);
        }
        let encoded;
        let bytes: &[u8] = if text.is_ascii() {
            text.as_bytes()
        } else {
            encoded = Self::encode_str_surrogatepass(text);
            &encoded
        };
        let len = bytes.len();
        if len <= 0xff && self.proto >= 4 {
            let header = [op::SHORT_BINUNICODE, len as u8];
            self.write_bytes_slice(&header)?;
            self.write_bytes_slice(bytes)?;
        } else if len <= 0xffff_ffff {
            let mut header = [0u8; 5];
            header[0] = op::BINUNICODE;
            header[1..].copy_from_slice(&(len as u32).to_le_bytes());
            if len >= FRAME_SIZE_TARGET {
                self.write_large_payload(&header, bytes)?;
            } else {
                self.write_bytes_slice(&header)?;
                self.write_bytes_slice(bytes)?;
            }
        } else if self.proto >= 4 {
            let mut header = [0u8; 9];
            header[0] = op::BINUNICODE8;
            header[1..].copy_from_slice(&(len as u64).to_le_bytes());
            if len >= FRAME_SIZE_TARGET {
                self.write_large_payload(&header, bytes)?;
            } else {
                self.write_bytes_slice(&header)?;
                self.write_bytes_slice(bytes)?;
            }
        } else {
            crate::exc::raise_with_message(
                OVERFLOW_ERROR,
                "serializing a string larger than 4 GiB requires pickle protocol 4 or higher",
            );
            return Err(());
        }
        self.memo_put(obj)
    }

    fn save_tuple(&mut self, obj: i64, items: &[i64]) -> Result<(), ()> {
        if items.is_empty() {
            return if self.bin {
                self.write_bytes_slice(&[op::EMPTY_TUPLE])
            } else {
                self.write_bytes_slice(&[op::MARK, op::TUPLE])
            };
        }
        let len = items.len();
        if len <= 3 && self.proto >= 2 {
            for &item in items {
                self.save_inner(item, true)?;
            }
            if let Some(slot) = self.memo_get_slot(obj) {
                for _ in 0..len {
                    self.write_bytes_slice(&[op::POP])?;
                }
                return self.emit_memo_get(slot);
            }
            let code = match len {
                1 => op::TUPLE1,
                2 => op::TUPLE2,
                _ => op::TUPLE3,
            };
            return self
                .write_bytes_slice(&[code])
                .and_then(|_| self.memo_put(obj));
        }
        self.write_bytes_slice(&[op::MARK])?;
        for &item in items {
            self.save_inner(item, true)?;
        }
        if let Some(slot) = self.memo_get_slot(obj) {
            return if self.bin {
                self.write_bytes_slice(&[op::POP_MARK])
                    .and_then(|_| self.emit_memo_get(slot))
            } else {
                for _ in 0..=len {
                    self.write_bytes_slice(&[op::POP])?;
                }
                self.emit_memo_get(slot)
            };
        }
        self.write_bytes_slice(&[op::TUPLE])
            .and_then(|_| self.memo_put(obj))
    }

    fn save_list(&mut self, obj: i64, items: &[i64]) -> Result<(), ()> {
        if self.bin {
            self.write_bytes_slice(&[op::EMPTY_LIST])?;
        } else {
            self.write_bytes_slice(&[op::MARK, op::LIST])?;
        }
        self.memo_put(obj)?;
        if items.is_empty() {
            return Ok(());
        }
        if self.proto == 0 {
            for &item in items {
                self.save_inner(item, true)?;
                self.write_bytes_slice(&[op::APPEND])?;
            }
            return Ok(());
        }
        if items.len() == 1 {
            self.save_inner(items[0], true)?;
            return self.write_bytes_slice(&[op::APPEND]);
        }
        let mut index = 0;
        while index < items.len() {
            self.write_bytes_slice(&[op::MARK])?;
            let end = (index + BATCHSIZE).min(items.len());
            for &item in &items[index..end] {
                self.save_inner(item, true)?;
            }
            self.write_bytes_slice(&[op::APPENDS])?;
            index = end;
        }
        Ok(())
    }

    fn save_dict(&mut self, obj: i64, pairs: &[i64]) -> Result<(), ()> {
        if self.bin {
            self.write_bytes_slice(&[op::EMPTY_DICT])?;
        } else {
            self.write_bytes_slice(&[op::MARK, op::DICT])?;
        }
        self.memo_put(obj)?;
        let count = pairs.len() / 2;
        if count == 0 {
            return Ok(());
        }
        if self.proto == 0 {
            for pair in pairs.as_chunks::<2>().0 {
                self.save_inner(pair[0], true)?;
                self.save_inner(pair[1], true)?;
                self.write_bytes_slice(&[op::SETITEM])?;
            }
            return Ok(());
        }
        if count == 1 {
            self.save_inner(pairs[0], true)?;
            self.save_inner(pairs[1], true)?;
            return self.write_bytes_slice(&[op::SETITEM]);
        }
        let mut index = 0;
        while index < count {
            self.write_bytes_slice(&[op::MARK])?;
            let end = (index + BATCHSIZE).min(count);
            for pair in pairs[index * 2..end * 2].as_chunks::<2>().0 {
                self.save_inner(pair[0], true)?;
                self.save_inner(pair[1], true)?;
            }
            self.write_bytes_slice(&[op::SETITEMS])?;
            index = end;
        }
        Ok(())
    }

    fn save_set_reduce(&mut self, obj: i64, items: &[i64], class_name: &str) -> Result<(), ()> {
        let callable = crate::modules::module_get_by_name("builtins", class_name);
        if pending() {
            return Err(());
        }
        let mark = root(callable);
        let list = value::list_new(items.to_vec());
        crate::heap::push_scoped_root(list);
        let args = value::tuple_new(vec![list]);
        crate::heap::push_scoped_root(args);
        let reduce = value::tuple_new(vec![callable, args]);
        crate::heap::push_scoped_root(reduce);
        let result = self.save_reduce(obj, reduce);
        crate::heap::release_roots(mark);
        result
    }

    fn save_set(&mut self, obj: i64, items: &[i64]) -> Result<(), ()> {
        if self.proto < 4 {
            return self.save_set_reduce(obj, items, "set");
        }
        self.write_bytes_slice(&[op::EMPTY_SET])?;
        self.memo_put(obj)?;
        if items.is_empty() {
            return Ok(());
        }
        let mut index = 0;
        while index < items.len() {
            self.write_bytes_slice(&[op::MARK])?;
            let end = (index + BATCHSIZE).min(items.len());
            for &item in &items[index..end] {
                self.save_inner(item, true)?;
            }
            self.write_bytes_slice(&[op::ADDITEMS])?;
            index = end;
        }
        Ok(())
    }

    fn save_frozenset(&mut self, obj: i64, items: &[i64]) -> Result<(), ()> {
        if self.proto < 4 {
            return self.save_set_reduce(obj, items, "frozenset");
        }
        self.write_bytes_slice(&[op::MARK])?;
        for &item in items {
            self.save_inner(item, true)?;
        }
        if let Some(slot) = self.memo_get_slot(obj) {
            return self
                .write_bytes_slice(&[op::POP_MARK])
                .and_then(|_| self.emit_memo_get(slot));
        }
        self.write_bytes_slice(&[op::FROZENSET])
            .and_then(|_| self.memo_put(obj))
    }

    fn save_picklebuffer(&mut self, obj: i64) -> Result<(), ()> {
        if self.proto < 5 {
            raise_pickling("PickleBuffer can only be pickled with protocol >= 5");
            return Err(());
        }
        if pickle_buffer_released(obj) {
            crate::exc::raise_with_message(
                VALUE_ERROR,
                "operation forbidden on released PickleBuffer object",
            );
            return Err(());
        }
        let Some(source) = value::instance_attr(obj, "_buffer") else {
            raise_pickling("PickleBuffer can not be pickled when pointing to a non-contiguous buffer");
            return Err(());
        };
        let (data, readonly) = if let Some(view) = value::as_memoryview(source) {
            if view.released {
                crate::exc::raise_with_message(
                    VALUE_ERROR,
                    "operation forbidden on released PickleBuffer object",
                );
                return Err(());
            }
            let readonly = view.readonly;
            match value::memoryview_bytes(view) {
                Ok(bytes) => (bytes, readonly),
                Err(_) => {
                    raise_pickling("PickleBuffer can not be pickled when pointing to a non-contiguous buffer");
                    return Err(());
                }
            }
        } else if let Some(bytes) = value::as_bytes(source) {
            if value::as_bytearray(source).is_some() {
                (bytes.to_vec(), false)
            } else {
                (bytes.to_vec(), true)
            }
        } else {
            raise_pickling("PickleBuffer can not be pickled when pointing to a non-contiguous buffer");
            return Err(());
        };
        let mut in_band = true;
        if self.buffer_callback != NONE {
            let result = call_one(self.buffer_callback, obj)?;
            if pending() {
                return Err(());
            }
            in_band = value::truthy(result);
        }
        if in_band {
            self.save_buffer_data(obj, &data, readonly)
        } else {
            self.write_bytes_slice(&[op::NEXT_BUFFER])?;
            if readonly {
                self.write_bytes_slice(&[op::READONLY_BUFFER])?;
            }
            Ok(())
        }
    }

    fn process_reduce(&mut self, reduce_value: i64, obj: i64) -> Result<(), ()> {
        let mark = root_pair(reduce_value, obj);
        let result = if let Some(name) = value::as_str(reduce_value) {
            let owned = name.to_string();
            self.save_global(obj, Some(&owned))
        } else if value::as_tuple(reduce_value).is_none() {
            raise_pickling(&format!(
                "__reduce__ must return a string or tuple, not {}",
                type_display(reduce_value)
            ));
            Err(())
        } else {
            self.save_reduce(obj, reduce_value)
        };
        crate::heap::release_roots(mark);
        result
    }

    fn is_iterator_like(obj: i64) -> bool {
        if value::as_iter(obj).is_some() || value::as_fiber(obj).is_some() {
            return true;
        }
        value::instance_class_value(obj)
            .and_then(|class| value::class_lookup(class, "__next__"))
            .is_some()
    }

    fn save_reduce(&mut self, obj: i64, reduce_tuple: i64) -> Result<(), ()> {
        let mark = root_pair(obj, reduce_tuple);
        let Some(tuple) = value::as_tuple(reduce_tuple) else {
            crate::heap::release_roots(mark);
            raise_pickling("reduce tuple expected");
            return Err(());
        };
        let values = tuple.to_vec();
        if values.len() < 2 || values.len() > 6 {
            crate::heap::release_roots(mark);
            raise_pickling("tuple returned by __reduce__ must contain 2 through 6 elements");
            return Err(());
        }
        let callable = values[0];
        let args = values[1];
        let state = values.get(2).copied().filter(|item| *item != NONE);
        let listitems = values.get(3).copied().filter(|item| *item != NONE);
        let dictitems = values.get(4).copied().filter(|item| *item != NONE);
        let state_setter = values.get(5).copied().filter(|item| *item != NONE);
        if crate::core::builtins::callable(callable) != TRUE {
            crate::heap::release_roots(mark);
            raise_pickling(&format!(
                "first item of the tuple returned by __reduce__ must be callable, not {}",
                type_display(callable)
            ));
            return Err(());
        }
        if value::as_tuple(args).is_none() {
            crate::heap::release_roots(mark);
            raise_pickling(&format!(
                "second item of the tuple returned by __reduce__ must be a tuple, not {}",
                type_display(args)
            ));
            return Err(());
        }
        if let Some(items) = listitems {
            if !Self::is_iterator_like(items) {
                crate::heap::release_roots(mark);
                raise_pickling(&format!(
                    "fourth item of the tuple returned by __reduce__ must be an iterator, not {}",
                    type_display(items)
                ));
                return Err(());
            }
        }
        if let Some(items) = dictitems {
            if !Self::is_iterator_like(items) {
                crate::heap::release_roots(mark);
                raise_pickling(&format!(
                    "fifth item of the tuple returned by __reduce__ must be an iterator, not {}",
                    type_display(items)
                ));
                return Err(());
            }
        }
        if let Some(setter) = state_setter {
            if crate::core::builtins::callable(setter) != TRUE {
                crate::heap::release_roots(mark);
                raise_pickling(&format!(
                    "sixth item of the tuple returned by __reduce__ must be callable, not {}",
                    type_display(setter)
                ));
                return Err(());
            }
        }
        let func_name = if self.proto >= 2 {
            optional_attr(callable, "__name__")
                .ok()
                .flatten()
                .and_then(value::as_str)
                .map(str::to_owned)
        } else {
            None
        };
        let use_newobj_ex = func_name.as_deref() == Some("__newobj_ex__");
        let use_newobj = !use_newobj_ex && func_name.as_deref() == Some("__newobj__");
        let mut result;
        if use_newobj_ex {
            let args_tuple = value::as_tuple(args).map(<[i64]>::to_vec).unwrap_or_default();
            if args_tuple.len() != 3 {
                raise_pickling(&format!(
                    "__newobj_ex__ expected 3 arguments, got {}",
                    args_tuple.len()
                ));
                result = Err(());
            } else {
                let cls = args_tuple[0];
                let new_args = args_tuple[1];
                let kwargs = args_tuple[2];
                if !is_type_value(cls) {
                    raise_pickling(&format!(
                        "first argument to __newobj_ex__() must be a class, not {}",
                        type_display(cls)
                    ));
                    result = Err(());
                } else if value::as_tuple(new_args).is_none() {
                    raise_pickling(&format!(
                        "second argument to __newobj_ex__() must be a tuple, not {}",
                        type_display(new_args)
                    ));
                    result = Err(());
                } else if value::as_dict(new_args).is_some() || value::as_dict(kwargs).is_none() {
                    raise_pickling(&format!(
                        "third argument to __newobj_ex__() must be a dict, not {}",
                        type_display(kwargs)
                    ));
                    result = Err(());
                } else if value::type_class(obj) != cls {
                    raise_pickling(&format!(
                        "first argument to __newobj_ex__() must be {}, not {}",
                        type_display(obj),
                        value::repr(cls)
                    ));
                    result = Err(());
                } else if self.proto >= 4 {
                    result = self
                        .save(cls)
                        .and_then(|_| self.save(new_args))
                        .and_then(|_| self.save(kwargs))
                        .and_then(|_| self.write_bytes_slice(&[op::NEWOBJ_EX]));
                } else {
                    result = self
                        .save(callable)
                        .and_then(|_| self.save(args))
                        .and_then(|_| self.write_bytes_slice(&[op::REDUCE]));
                }
            }
        } else if use_newobj {
            let args_tuple = value::as_tuple(args).map(<[i64]>::to_vec).unwrap_or_default();
            if args_tuple.is_empty() {
                raise_pickling("__newobj__ expected at least 1 argument, got 0");
                result = Err(());
            } else {
                let cls = args_tuple[0];
                if !is_type_value(cls) {
                    raise_pickling(&format!(
                        "first argument to __newobj__() must be a class, not {}",
                        type_display(cls)
                    ));
                    result = Err(());
                } else if value::type_class(obj) != cls {
                    raise_pickling(&format!(
                        "first argument to __newobj__() must be {}, not {}",
                        type_display(obj),
                        value::repr(cls)
                    ));
                    result = Err(());
                } else {
                    let rest = value::tuple_new(args_tuple[1..].to_vec());
                    crate::heap::push_scoped_root(rest);
                    result = self
                        .save(cls)
                        .and_then(|_| self.save(rest))
                        .and_then(|_| self.write_bytes_slice(&[op::NEWOBJ]));
                }
            }
        } else {
            result = self
                .save(callable)
                .and_then(|_| self.save(args))
                .and_then(|_| self.write_bytes_slice(&[op::REDUCE]));
        }
        if result.is_err() {
            crate::heap::release_roots(mark);
            return Err(());
        }
        if let Some(slot) = self.memo_get_slot(obj) {
            let result = self
                .write_bytes_slice(&[op::POP])
                .and_then(|_| self.emit_memo_get(slot));
            crate::heap::release_roots(mark);
            return result;
        }
        if let Err(()) = self.memo_put(obj) {
            crate::heap::release_roots(mark);
            return Err(());
        }
        if let Some(items) = listitems {
            if self.batch_appends(items, obj).is_err() {
                crate::heap::release_roots(mark);
                return Err(());
            }
        }
        if let Some(items) = dictitems {
            if self.batch_setitems(items, obj).is_err() {
                crate::heap::release_roots(mark);
                return Err(());
            }
        }
        if let Some(state_value) = state {
            if let Some(setter) = state_setter {
                result = self
                    .save(setter)
                    .and_then(|_| self.save(obj))
                    .and_then(|_| self.save(state_value))
                    .and_then(|_| self.write_bytes_slice(&[op::TUPLE2]))
                    .and_then(|_| self.write_bytes_slice(&[op::REDUCE]))
                    .and_then(|_| self.write_bytes_slice(&[op::POP]));
            } else {
                result = self
                    .save(state_value)
                    .and_then(|_| self.write_bytes_slice(&[op::BUILD]));
            }
            if result.is_err() {
                crate::heap::release_roots(mark);
                return Err(());
            }
        }
        crate::heap::release_roots(mark);
        Ok(())
    }

    fn next_iter_item(iterator: i64) -> Result<Option<i64>, ()> {
        let mut item = NONE;
        let status = crate::iter::iter_next(iterator, &mut item);
        if pending() {
            return Err(());
        }
        if status == 0 {
            Ok(None)
        } else {
            crate::heap::push_scoped_root(item);
            Ok(Some(item))
        }
    }

    fn batch_appends(&mut self, iterator: i64, origobj: i64) -> Result<(), ()> {
        let mark = root_pair(iterator, origobj);
        let result = (|| -> Result<(), ()> {
            if self.proto == 0 {
                while let Some(item) = Self::next_iter_item(iterator)? {
                    self.save(item)?;
                    self.write_bytes_slice(&[op::APPEND])?;
                }
                return Ok(());
            }
            while let Some(first) = Self::next_iter_item(iterator)? {
                let Some(mut current) = Self::next_iter_item(iterator)? else {
                    self.save(first)?;
                    self.write_bytes_slice(&[op::APPEND])?;
                    break;
                };
                self.write_bytes_slice(&[op::MARK])?;
                self.save(first)?;
                let mut count = 1usize;
                while count < BATCHSIZE {
                    self.save(current)?;
                    count += 1;
                    if count == BATCHSIZE {
                        break;
                    }
                    match Self::next_iter_item(iterator)? {
                        Some(next) => current = next,
                        None => break,
                    }
                }
                self.write_bytes_slice(&[op::APPENDS])?;
                if count < BATCHSIZE {
                    break;
                }
            }
            Ok(())
        })();
        crate::heap::release_roots(mark);
        result
    }

    fn next_pair(iterator: i64) -> Result<Option<(i64, i64)>, ()> {
        let Some(item) = Self::next_iter_item(iterator)? else {
            return Ok(None);
        };
        let Some(items) = value::as_tuple(item) else {
            crate::exc::raise_with_message(TYPE_ERROR, "dict items iterator must return 2-tuples");
            return Err(());
        };
        if items.len() != 2 {
            crate::exc::raise_with_message(TYPE_ERROR, "dict items iterator must return 2-tuples");
            return Err(());
        }
        Ok(Some((items[0], items[1])))
    }

    fn batch_setitems(&mut self, iterator: i64, origobj: i64) -> Result<(), ()> {
        let mark = root_pair(iterator, origobj);
        let result = (|| -> Result<(), ()> {
            if self.proto == 0 {
                while let Some((key, val)) = Self::next_pair(iterator)? {
                    self.save(key)?;
                    self.save(val)?;
                    self.write_bytes_slice(&[op::SETITEM])?;
                }
                return Ok(());
            }
            while let Some((first_key, first_val)) = Self::next_pair(iterator)? {
                let Some((mut key, mut val)) = Self::next_pair(iterator)? else {
                    self.save(first_key)?;
                    self.save(first_val)?;
                    self.write_bytes_slice(&[op::SETITEM])?;
                    break;
                };
                self.write_bytes_slice(&[op::MARK])?;
                self.save(first_key)?;
                self.save(first_val)?;
                let mut count = 1usize;
                while count < BATCHSIZE {
                    self.save(key)?;
                    self.save(val)?;
                    count += 1;
                    if count == BATCHSIZE {
                        break;
                    }
                    match Self::next_pair(iterator)? {
                        Some((next_key, next_val)) => {
                            key = next_key;
                            val = next_val;
                        }
                        None => break,
                    }
                }
                self.write_bytes_slice(&[op::SETITEMS])?;
                if count < BATCHSIZE {
                    break;
                }
            }
            Ok(())
        })();
        crate::heap::release_roots(mark);
        result
    }

    fn save_type(&mut self, obj: i64) -> Result<(), ()> {
        if let Some(state) = value::as_class(obj) {
            let _ = state;
            let none_class = value::type_class(NONE);
            let ellipsis_class = value::type_class(value::ELLIPSIS);
            let not_impl_class = value::type_class(value::NOT_IMPLEMENTED);
            let singleton = if obj == none_class {
                Some(NONE)
            } else if obj == ellipsis_class {
                Some(value::ELLIPSIS)
            } else if obj == not_impl_class {
                Some(value::NOT_IMPLEMENTED)
            } else {
                None
            };
            if let Some(singleton) = singleton {
                let callable = crate::modules::module_get_by_name("builtins", "type");
                if pending() {
                    return Err(());
                }
                let mark = crate::heap::root_values(&[callable, singleton]);
                let args = value::tuple_new(vec![singleton]);
                crate::heap::push_scoped_root(args);
                let reduce = value::tuple_new(vec![callable, args]);
                crate::heap::push_scoped_root(reduce);
                let result = self.save_reduce(obj, reduce);
                crate::heap::release_roots(mark);
                return result;
            }
        }
        self.save_global(obj, None)
    }

    fn save_global(&mut self, obj: i64, name_override: Option<&str>) -> Result<(), ()> {
        let mark = root(obj);
        let result = self.save_global_inner(obj, name_override);
        crate::heap::release_roots(mark);
        result
    }

    fn save_global_inner(&mut self, obj: i64, name_override: Option<&str>) -> Result<(), ()> {
        let class_like = is_type_value(obj);
        let (module_name, global_name) = if name_override.is_none() && class_like {
            match class_reference(obj) {
                Ok(pair) => pair,
                Err(_) => return Err(()),
            }
        } else {
            let global_name = if let Some(name) = name_override {
                name.to_string()
            } else {
                let attr = optional_attr(obj, "__qualname__")?
                    .filter(|item| value::as_str(*item).is_some())
                    .or_else(|| {
                        optional_attr(obj, "__name__")
                            .ok()
                            .flatten()
                            .filter(|item| value::as_str(*item).is_some())
                    });
                match attr.and_then(value::as_str) {
                    Some(name) => name.to_string(),
                    None => {
                        raise_pickling(&format!(
                            "Can't pickle {}: it has no __qualname__ or __name__",
                            value::repr(obj)
                        ));
                        return Err(());
                    }
                }
            };
            if global_name.split('.').any(|part| part == "<locals>") {
                raise_pickling(&format!(
                    "Can't pickle local object {}",
                    value::repr(obj)
                ));
                return Err(());
            }
            let module_name = match optional_attr(obj, "__module__")? {
                Some(item) => match value::as_str(item) {
                    Some(text) if !text.is_empty() => text.to_string(),
                    _ => "__main__".to_string(),
                },
                None => "__main__".to_string(),
            };
            let resolved = resolve_class_reference(&module_name, &global_name).ok();
            let native_function = value::as_function(obj).is_some_and(|function| {
                matches!(
                    &function.body,
                    value::FunctionBody::Native { .. } | value::FunctionBody::Builtin(_)
                )
            });
            match resolved {
                Some(item) => {
                    if item != obj {
                        let equivalent = value::as_function(item).is_some_and(|function| {
                            matches!(
                                &function.body,
                                value::FunctionBody::Native { .. } | value::FunctionBody::Builtin(_)
                            )
                        }) && value::function_qualname(item) == global_name;
                        if !equivalent && !native_function {
                            raise_pickling(&format!(
                                "Can't pickle {}: it's not the same object as {}.{}",
                                value::repr(obj),
                                module_name,
                                global_name
                            ));
                            return Err(());
                        }
                    }
                }
                None => {
                    if pending() {
                        crate::exc::clear();
                    }
                    // A `__main__` function may not be mirrored into the
                    // globals store yet when pickled from another thread; its
                    // name is validated by the reader against the live main
                    // module frame instead.
                    let main_function = module_name == "__main__"
                        && value::as_function(obj).is_some()
                        && !global_name.contains("<locals>")
                        && super::reader::main_function_known(&global_name);
                    if !native_function && !main_function {
                        raise_pickling(&format!(
                            "Can't pickle {}: it's not found as {}.{}",
                            value::repr(obj),
                            module_name,
                            global_name
                        ));
                        return Err(());
                    }
                }
            }
            (module_name, global_name)
        };
        if self.proto >= 4 {
            let module_value = value::str_alloc(module_name);
            let name_value = value::str_alloc(name_override_text_or(&global_name));
            let roots = crate::heap::root_values(&[module_value, name_value]);
            let result = self
                .save(module_value)
                .and_then(|_| self.save(name_value))
                .and_then(|_| self.write_bytes_slice(&[op::STACK_GLOBAL]))
                .and_then(|_| self.memo_put(obj));
            crate::heap::release_roots(roots);
            return result;
        }
        let (module_name, mut global_name) = if self.proto < 3 && self.fix_imports {
            fix_imports_reverse(&module_name, &global_name)
        } else {
            (module_name, global_name)
        };
        let getattr_function = crate::modules::module_get_by_name("builtins", "getattr");
        if pending() {
            return Err(());
        }
        let mut dotted = global_name.split('.').map(str::to_string).collect::<Vec<_>>();
        if dotted.is_empty() {
            dotted.push(String::new());
        }
        global_name = dotted[0].clone();
        if dotted.len() > 1 {
            let mark_dotted = root(getattr_function);
            let mut result = Ok(());
            for _part in &dotted[1..] {
                result = self.save(getattr_function);
                if result.is_ok() && self.proto < 2 {
                    result = self.write_bytes_slice(&[op::MARK]);
                }
                if result.is_err() {
                    break;
                }
            }
            crate::heap::release_roots(mark_dotted);
            if result.is_err() {
                return Err(());
            }
        }
        let encoding_utf8 = self.proto == 3;
        let module_bytes = if encoding_utf8 || module_name.is_ascii() {
            module_name.as_bytes().to_vec()
        } else {
            raise_pickling(&format!(
                "can't pickle module identifier {} using pickle protocol {}",
                py_str_repr(&module_name),
                self.proto
            ));
            return Err(());
        };
        let global_bytes = if encoding_utf8 || global_name.is_ascii() {
            global_name.as_bytes().to_vec()
        } else {
            raise_pickling(&format!(
                "can't pickle global identifier {} using pickle protocol {}",
                py_str_repr(&global_name),
                self.proto
            ));
            return Err(());
        };
        self.write_bytes_slice(&[op::GLOBAL])?;
        self.write_bytes_slice(&module_bytes)?;
        self.write_bytes_slice(b"\n")?;
        self.write_bytes_slice(&global_bytes)?;
        self.write_bytes_slice(b"\n")?;
        if dotted.len() > 1 {
            for part in dotted.iter().skip(1) {
                let part_value = value::str_alloc(part.clone());
                let mark_part = root(part_value);
                let result = self
                    .save(part_value)
                    .and_then(|_| {
                        if self.proto < 2 {
                            self.write_bytes_slice(&[op::TUPLE])
                        } else {
                            self.write_bytes_slice(&[op::TUPLE2])
                        }
                    })
                    .and_then(|_| self.write_bytes_slice(&[op::REDUCE]));
                crate::heap::release_roots(mark_part);
                result?;
            }
        }
        self.memo_put(obj)
    }
}

fn name_override_text_or(name: &str) -> String {
    name.to_string()
}

fn encode_long(number: &BigInt) -> Vec<u8> {
    if number == &BigInt::from(0) {
        return Vec::new();
    }
    let negative = number.sign() == Sign::Minus;
    let magnitude = if negative {
        -number
    } else {
        number.clone()
    };
    let bits = magnitude.bits();
    let nbytes = ((bits >> 3) + 1) as usize;
    let (_, magnitude_bytes) = magnitude.to_bytes_le();
    if !negative {
        let mut result = vec![0u8; nbytes];
        let copy = magnitude_bytes.len().min(result.len());
        result[..copy].copy_from_slice(&magnitude_bytes[..copy]);
        return result;
    }
    let modulus = BigInt::from(1) << (nbytes * 8);
    let twos = modulus - magnitude;
    let (_, twos_bytes) = twos.to_bytes_le();
    let mut result = vec![0u8; nbytes];
    let copy = twos_bytes.len().min(result.len());
    result[..copy].copy_from_slice(&twos_bytes[..copy]);
    if result.len() > 1 && result[result.len() - 1] == 0xff && (result[result.len() - 2] & 0x80) != 0
    {
        result.pop();
    }
    result
}

fn init_option(args: &[i64], keywords: &[(String, i64)], name: &str, pos: usize) -> Option<i64> {
    if let Some((_, item)) = keywords.iter().find(|(key, _)| key == name) {
        return Some(*item);
    }
    args.get(pos).copied()
}

fn keyword_option(keywords: &[(String, i64)], name: &str) -> Option<i64> {
    keywords
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, item)| *item)
}

fn truthy_scalar(item: i64) -> bool {
    match item {
        NONE => false,
        TRUE => true,
        FALSE => false,
        _ => value::truthy(item),
    }
}

pub(super) fn dumps_bytes(
    obj: i64,
    protocol: i64,
    fix_imports: bool,
    buffer_callback: i64,
) -> i64 {
    if buffer_callback != NONE && protocol < 5 {
        crate::exc::raise_with_message(VALUE_ERROR, "buffer_callback needs protocol >= 5");
        return NONE;
    }
    let mark = crate::heap::root_values(&[obj, buffer_callback]);
    let writer = Writer::new(
        Sink::Memory(Vec::with_capacity(1024)),
        protocol,
        fix_imports,
        buffer_callback,
        None,
        None,
    );
    let result = match writer {
        Ok(mut writer) => match writer.serialize(obj) {
            Ok(()) => writer
                .into_output()
                .map(value::bytes_new)
                .unwrap_or(NONE),
            Err(()) => NONE,
        },
        Err(()) => NONE,
    };
    crate::heap::release_roots(mark);
    result
}

pub(super) fn dump_file(
    obj: i64,
    file: i64,
    protocol: i64,
    fix_imports: bool,
    buffer_callback: i64,
) -> i64 {
    if buffer_callback != NONE && protocol < 5 {
        crate::exc::raise_with_message(VALUE_ERROR, "buffer_callback needs protocol >= 5");
        return NONE;
    }
    let mark = crate::heap::root_values(&[obj, file, buffer_callback]);
    if validate_write_attr(file).is_err() {
        crate::heap::release_roots(mark);
        return NONE;
    }
    let writer = Writer::new(
        Sink::File(file),
        protocol,
        fix_imports,
        buffer_callback,
        None,
        None,
    );
    let result = match writer {
        Ok(mut writer) => match writer.serialize(obj) {
            Ok(()) => NONE,
            Err(()) => NONE,
        },
        Err(()) => NONE,
    };
    crate::heap::release_roots(mark);
    result
}

pub(super) fn pickler_init(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let Some(instance) = args.first().copied() else {
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            "Pickler.__init__() missing self",
        );
    };
    if value::as_instance(instance).is_none() {
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            &format!(
                "descriptor '__init__' requires a 'Pickler' object but received a '{}'",
                value::type_name(instance)
            ),
        );
    }
    let Some(file) = args.get(1).copied() else {
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            "Pickler.__init__() missing required argument 'file' (pos 1)",
        );
    };
    let mut roots_source = vec![instance, file];
    roots_source.extend_from_slice(&args[2..]);
    roots_source.extend(keywords.iter().map(|(_, item)| *item));
    let mark = crate::heap::root_values(&roots_source);
    let protocol_arg = init_option(args, keywords, "protocol", 2).unwrap_or(NONE);
    let Ok(protocol) = pickle_resolve_protocol(protocol_arg) else {
        crate::heap::release_roots(mark);
        return NONE;
    };
    if validate_write_attr(file).is_err() {
        crate::heap::release_roots(mark);
        return NONE;
    }
    let fix_imports_arg = init_option(args, keywords, "fix_imports", 3).unwrap_or(TRUE);
    let requested_fix_imports = truthy_scalar(fix_imports_arg);
    let fix_imports = requested_fix_imports && protocol < 3;
    let buffer_callback =
        init_option(args, keywords, "buffer_callback", 4).unwrap_or(NONE);
    if buffer_callback != NONE && protocol < 5 {
        crate::exc::raise_with_message(VALUE_ERROR, "buffer_callback needs protocol >= 5");
        crate::heap::release_roots(mark);
        return NONE;
    }
    let memo = value::dict_new(Vec::new());
    let protocol_value = int_value(protocol);
    let bin_value = value::bool_value(protocol >= 1);
    let fix_value = value::bool_value(fix_imports);
    crate::heap::push_scoped_root(memo);
    crate::heap::push_scoped_root(protocol_value);
    crate::heap::push_scoped_root(bin_value);
    let roots2 = crate::heap::root_values(&[
        memo,
        protocol_value,
        bin_value,
        fix_value,
        buffer_callback,
    ]);
    value::instance_setattr(instance, "file".to_string(), file);
    value::instance_setattr(instance, "protocol".to_string(), protocol_value);
    value::instance_setattr(instance, "fix_imports".to_string(), fix_value);
    value::instance_setattr(instance, "buffer_callback".to_string(), buffer_callback);
    value::instance_setattr(instance, "memo".to_string(), memo);
    value::instance_setattr(instance, "bin".to_string(), bin_value);
    value::instance_setattr(instance, "fast".to_string(), FALSE);
    crate::heap::release_roots(roots2);
    crate::heap::release_roots(mark);
    NONE
}

pub(super) fn pickler_dump(instance: i64, obj: i64) -> i64 {
    let Some(state) = value::as_instance(instance) else {
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            &format!(
                "descriptor 'dump' requires a 'Pickler' object but received a '{}'",
                value::type_name(instance)
            ),
        );
    };
    let class_name = value::class_display_name(state.class)
        .unwrap_or("Pickler")
        .to_string();
    let Some(file) = value::instance_attr(instance, "file") else {
        pickle_pickling_error(&format!(
            "Pickler.__init__() was not called by {class_name}.__init__()"
        ));
        return NONE;
    };
    let protocol = value::instance_attr(instance, "protocol")
        .and_then(|item| value::as_integer(item).or_else(|| value::as_bigint(item).and_then(|n| n.to_i64())))
        .unwrap_or(0);
    let fix_imports = value::instance_attr(instance, "fix_imports")
        .map(value::truthy)
        .unwrap_or(true);
    let buffer_callback =
        value::instance_attr(instance, "buffer_callback").unwrap_or(NONE);
    let memo = match value::instance_attr(instance, "memo") {
        Some(item) if value::as_dict(item).is_some() => item,
        _ => {
            let created = value::dict_new(Vec::new());
            let mark = root(created);
            value::instance_setattr(instance, "memo".to_string(), created);
            crate::heap::release_roots(mark);
            created
        }
    };
    let mark = crate::heap::root_values(&[instance, file, memo, buffer_callback, obj]);
    let writer = Writer::new(
        Sink::File(file),
        protocol,
        fix_imports,
        buffer_callback,
        Some(instance),
        Some(memo),
    );
    let result = match writer {
        Ok(mut writer) => match writer.serialize(obj) {
            Ok(()) => NONE,
            Err(()) => NONE,
        },
        Err(()) => NONE,
    };
    crate::heap::release_roots(mark);
    result
}

pub(super) fn pickler_clear_memo(instance: i64) -> i64 {
    if value::as_instance(instance).is_none() {
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            &format!(
                "descriptor 'clear_memo' requires a 'Pickler' object but received a '{}'",
                value::type_name(instance)
            ),
        );
    }
    let memo = value::dict_new(Vec::new());
    let mark = crate::heap::root_values(&[instance, memo]);
    value::instance_setattr(instance, "memo".to_string(), memo);
    crate::heap::release_roots(mark);
    NONE
}
