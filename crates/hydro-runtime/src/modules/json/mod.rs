//! `json` / `_json`: the CPython-compatible JSON codec.
//!
//! `dumps`/`dump` render runtime values with CPython's separators, float
//! spelling and `ensure_ascii` escaping; `loads`/`load` parse a complete
//! document and apply the keyword-only decoder hooks (`object_hook`,
//! `parse_float`, `parse_int`, `parse_constant`, `object_pairs_hook`, `cls`).
//! Keyword slots are pre-bound by the frontend, so the dispatcher only has to
//! reject names that belong to no JSON signature.

use super::ModuleDef;
use super::*;

fn nesting_error(action: &str) -> i64 {
    exc::raise_with_message(
        RECURSION_ERROR,
        &format!("maximum recursion depth exceeded while {action}"),
    )
}

fn serialize_error(v: i64) -> i64 {
    exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "Object of type {} is not JSON serializable",
            value::type_name_of(v)
        ),
    )
}

fn circular_error() -> i64 {
    exc::raise_with_message(VALUE_ERROR, "Circular reference detected")
}

/// The cached `json.JSONDecodeError` class (a `ValueError` subclass).
fn json_decode_error_class() -> i64 {
    const KEY: &str = "json.JSONDecodeError.class";
    const GENERATION: &str = "json.JSONDecodeError.generation";
    let generation =
        value::encode_int(i64::try_from(crate::heap::generation()).unwrap_or(i64::MAX))
            .unwrap_or(NONE);
    if globals::registry_get(GENERATION) == Some(generation) {
        if let Some(class) = globals::registry_get(KEY) {
            return class;
        }
    }
    let base = exc::exception_class(VALUE_ERROR);
    let class = value::class_new_full(
        "JSONDecodeError".to_string(),
        base,
        Vec::new(),
        // `json.JSONDecodeError` is defined in `json.decoder`, so CPython's
        // traceback renders the module-qualified spelling.
        vec![(
            "__module__".to_string(),
            value::str_alloc("json.decoder".to_string()),
        )],
    );
    let roots = crate::heap::root_values(&[class]);
    globals::registry_set(KEY, class);
    globals::registry_set(GENERATION, generation);
    crate::heap::release_roots(roots);
    class
}

/// `(lineno, colno)` of a byte `pos` in `source`, both 1-based.
fn json_line_col(source: &str, pos: usize) -> (i64, i64) {
    let mut lineno = 1i64;
    let mut line_start = 0usize;
    for (index, ch) in source.char_indices() {
        if index >= pos {
            break;
        }
        if ch == '\n' {
            lineno += 1;
            line_start = index + 1;
        }
    }
    let colno = pos.saturating_sub(line_start) as i64 + 1;
    (lineno, colno)
}

/// Raises `json.JSONDecodeError(msg, source, pos)` carrying CPython's
/// `msg`/`pos`/`lineno`/`colno`/`doc` attributes.
fn json_parse_error_at(message: &str, source: &str, pos: usize) -> i64 {
    let class = json_decode_error_class();
    let (lineno, colno) = json_line_col(source, pos);
    // CPython's `JSONDecodeError.__init__` renders the reported position into
    // the exception's `args`, so `str(e)` and the traceback end with
    // `msg: line L column C (char P)`; the bare `msg` stays an attribute.
    let rendered = format!("{message}: line {lineno} column {colno} (char {pos})");
    let message_value = value::str_alloc(message.to_string());
    let rendered_value = value::str_alloc(rendered.clone());
    let source_value = value::str_alloc(source.to_string());
    let roots = crate::heap::root_values(&[class, message_value, rendered_value, source_value]);
    let instance = crate::builtins::call(class, 1, &rendered_value as *const i64);
    if exc::pending() {
        crate::heap::release_roots(roots);
        return NONE;
    }
    // A class whose native `ValueError` ancestor was discarded by an
    // `exc::init()` epoch change instantiates as a plain object; wrap the
    // payload so the raised value is always a `JSONDecodeError` instance.
    let instance = if value::as_exc_instance(instance).is_some() {
        instance
    } else {
        let data = match value::exception_data(instance) {
            Some(data) => data.clone(),
            None => {
                let plain =
                    exc::exception_value(VALUE_ERROR, &rendered, vec![rendered.to_string()]);
                match value::exception_clone(plain) {
                    Some(data) => data,
                    None => {
                        crate::heap::release_roots(roots);
                        return NONE;
                    }
                }
            }
        };
        value::exc_instance_new(class, data)
    };
    let instance_roots = crate::heap::root_values(&[instance]);
    for (name, item) in [
        ("msg", message_value),
        ("doc", source_value),
        ("pos", ops::int_result(pos as i64)),
        ("lineno", ops::int_result(lineno)),
        ("colno", ops::int_result(colno)),
    ] {
        value::instance_setattr(instance, name.to_string(), item);
    }
    let result = exc::raise_value(instance);
    crate::heap::release_roots(instance_roots);
    crate::heap::release_roots(roots);
    result
}


pub(crate) fn json_call(function: &str, args: &[i64]) -> i64 {
    match function {
        "dumps" => json_dumps(args),
        "loads" => json_loads(args),
        "dump" => json_dump(args),
        "load" => json_load(args[0]),
        "JSONEncoder.__init__" => NONE,
        "JSONDecoder.__init__" => NONE,
        "JSONEncoder.encode" => json_encoder_encode(args),
        "JSONEncoder.default" => json_encoder_default(args),
        "JSONDecoder.decode" => json_decoder_decode(args),
        _ => missing_attribute("json", function),
    }
}

/// `json.JSONEncoder.encode(obj)`: serialise with the encoder's own
/// configuration and its `default` hook (a subclass override wins).
fn json_encoder_encode(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "encode() missing self");
    };
    let Some(&obj) = args.get(1) else {
        return exc::raise_with_message(TYPE_ERROR, "encode() missing required argument 'o'");
    };
    let roots = crate::heap::root_values(&[instance, obj]);
    let default = crate::core::methods::getattr(instance, b"default".as_ptr(), 7);
    if exc::pending() {
        crate::heap::release_roots(roots);
        return default;
    }
    let mut options = JsonOptions::defaults();
    options.default = default;
    let mut out = String::new();
    let mut stack: Vec<i64> = Vec::new();
    let result = match dumps_value(obj, 0, &mut stack, &mut out, &options) {
        Ok(()) => value::str_alloc(out),
        Err(err) => err,
    };
    crate::heap::release_roots(roots);
    result
}

/// `json.JSONEncoder.default(obj)`: the base hook rejects unknown objects.
fn json_encoder_default(args: &[i64]) -> i64 {
    let Some(&obj) = args.get(1) else {
        return exc::raise_with_message(TYPE_ERROR, "default() missing required argument 'o'");
    };
    serialize_error(obj)
}

/// `json.JSONDecoder.decode(s)`: parse one complete JSON document.
fn json_decoder_decode(args: &[i64]) -> i64 {
    let Some(text) = args.get(1).copied() else {
        return exc::raise_with_message(TYPE_ERROR, "decode() missing required argument 's'");
    };
    json_loads(&[text])
}

/// `json.JSONEncoder` / `json.JSONDecoder`: real classes so user code can
/// subclass them and override `default`/`decode`.
fn json_class(name: &'static str) -> i64 {
    let key = format!("json.{name}.class");
    if let Some(class) = globals::registry_get(&key) {
        return class;
    }
    let methods = match name {
        "JSONEncoder" => vec![
            (
                "__init__".to_string(),
                value::native_function_new("json", "JSONEncoder.__init__", usize::MAX),
                hydro_ir::MethodKind::Normal,
            ),
            (
                "encode".to_string(),
                value::native_function_new("json", "JSONEncoder.encode", 2),
                hydro_ir::MethodKind::Normal,
            ),
            (
                "default".to_string(),
                value::native_function_new("json", "JSONEncoder.default", 2),
                hydro_ir::MethodKind::Normal,
            ),
        ],
        _ => vec![
            (
                "__init__".to_string(),
                value::native_function_new("json", "JSONDecoder.__init__", usize::MAX),
                hydro_ir::MethodKind::Normal,
            ),
            (
                "decode".to_string(),
                value::native_function_new("json", "JSONDecoder.decode", 2),
                hydro_ir::MethodKind::Normal,
            ),
        ],
    };
    let class = value::class_new_full(name.to_string(), NONE, methods, Vec::new());
    crate::heap::add_thread_root(class);
    globals::registry_set(&key, class);
    class
}

fn json_getattr(name: &str) -> Option<i64> {
    match name {
        "JSONEncoder" => Some(json_class("JSONEncoder")),
        "JSONDecoder" => Some(json_class("JSONDecoder")),
        _ => None,
    }
}

/// Arity metadata for the `JSONEncoder`/`JSONDecoder` methods, which are
/// native method values rather than module functions.
static JSON_METHOD_SPECS: [hydro_ir::stdlib::FunctionSpec; 5] = [
    native_member("JSONEncoder.__init__", 1, usize::MAX),
    native_member("JSONEncoder.encode", 2, 2),
    native_member("JSONEncoder.default", 2, 2),
    native_member("JSONDecoder.__init__", 1, usize::MAX),
    native_member("JSONDecoder.decode", 2, 2),
];

fn json_function_spec(name: &str) -> Option<&'static hydro_ir::stdlib::FunctionSpec> {
    JSON_METHOD_SPECS.iter().find(|spec| spec.name == name)
}

/// Keyword-only decoder options of `json.loads`.
///
/// The frontend reorders keyword arguments into the positional layout
/// declared by the `json` module spec:
/// `loads(s, *, object_hook=None, parse_float=None, parse_int=None,
/// parse_constant=None, object_pairs_hook=None, cls=None)`. Omitted slots
/// arrive as `None`, which selects the built-in decoder behaviour.
#[derive(Clone, Copy)]
struct JsonDecoderOptions {
    object_hook: i64,
    parse_float: i64,
    parse_int: i64,
    parse_constant: i64,
    object_pairs_hook: i64,
    cls: i64,
}

impl JsonDecoderOptions {
    /// The CPython defaults: no custom hooks and the native decoder.
    fn defaults() -> JsonDecoderOptions {
        JsonDecoderOptions {
            object_hook: NONE,
            parse_float: NONE,
            parse_int: NONE,
            parse_constant: NONE,
            object_pairs_hook: NONE,
            cls: NONE,
        }
    }

    /// Reads the option slots from a `loads` argument list. The slot order is
    /// the `loads` parameter order after `s`, as declared in the spec.
    fn from_args(args: &[i64]) -> JsonDecoderOptions {
        let slot = |index: usize| args.get(index + 1).copied().unwrap_or(NONE);
        JsonDecoderOptions {
            object_hook: slot(0),
            parse_float: slot(1),
            parse_int: slot(2),
            parse_constant: slot(3),
            object_pairs_hook: slot(4),
            cls: slot(5),
        }
    }
}

/// Calls a decoder hook with one argument, propagating a raised exception.
fn json_hook(hook: i64, argument: i64) -> Result<i64, i64> {
    let mark = heap::root_values(&[argument]);
    let result = crate::core::builtins::call(hook, 1, &argument);
    heap::release_roots(mark);
    if exc::pending() {
        Err(NONE)
    } else {
        Ok(result)
    }
}

/// `loads(s, ..., cls=...)`: CPython constructs `cls(**options)` and delegates
/// to its `decode` method, because a custom decoder class owns the whole
/// parse. The hooks are forwarded only when supplied, exactly like
/// `json.loads`.
fn json_decode_with_class(class: i64, text: &str, options: JsonDecoderOptions) -> i64 {
    let mark = heap::root_values(&[]);
    let mut pairs: Vec<i64> = Vec::with_capacity(10);
    for (name, hook) in [
        ("object_hook", options.object_hook),
        ("object_pairs_hook", options.object_pairs_hook),
        ("parse_float", options.parse_float),
        ("parse_int", options.parse_int),
        ("parse_constant", options.parse_constant),
    ] {
        if hook == NONE {
            continue;
        }
        let name = value::str_alloc(name.to_string());
        heap::push_scoped_root(name);
        heap::push_scoped_root(hook);
        pairs.push(name);
        pairs.push(hook);
    }
    let instance =
        crate::core::builtins::call_kw(class, 0, std::ptr::null(), pairs.len() / 2, pairs.as_ptr());
    heap::release_roots(mark);
    if exc::pending() {
        return NONE;
    }
    let argument = value::str_alloc(text.to_string());
    let mark = heap::root_values(&[instance, argument]);
    let result = crate::core::methods::call_kw(
        instance,
        b"decode".as_ptr(),
        "decode".len(),
        1,
        &argument,
        0,
        std::ptr::null(),
    );
    heap::release_roots(mark);
    if exc::pending() {
        NONE
    } else {
        result
    }
}

/// Upper bound for `indent`: a pathological level must not exhaust memory.
const MAX_JSON_INDENT: usize = 256;

/// Formatting options of `json.dumps`/`json.dump`.
///
/// The frontend reorders keyword arguments into positional slots and pads the
/// omitted ones with `None`, so every option is `None`-able and trailing
/// `None` values keep the CPython defaults.
struct JsonOptions {
    indent: Option<usize>,
    ensure_ascii: bool,
    sort_keys: bool,
    item_separator: String,
    key_separator: String,
    allow_nan: bool,
    /// The `default=` callable, or `None`.
    default: i64,
    /// The `cls=` encoder class, or `None` (handled by [`json_dumps`]).
    cls: i64,
}

impl JsonOptions {
    fn defaults() -> JsonOptions {
        JsonOptions {
            indent: None,
            ensure_ascii: true,
            sort_keys: false,
            item_separator: ", ".to_string(),
            key_separator: ": ".to_string(),
            allow_nan: true,
            default: NONE,
            cls: NONE,
        }
    }
}

fn json_option_type_error(function: &str, option: &str, expected: &str, received: i64) -> i64 {
    exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "{function}() argument '{option}' must be {expected}, not {}",
            value::type_name(received)
        ),
    )
}

/// Decodes `indent`, `ensure_ascii`, `separators` and `sort_keys` starting at
/// `offset` in `args`. Absent or `None` slots select the CPython defaults.
fn json_options(args: &[i64], offset: usize, function: &str) -> Result<JsonOptions, i64> {
    let mut options = JsonOptions::defaults();
    if let Some(&indent) = args.get(offset) {
        if indent != NONE {
            let Some(level) = value::as_integer(indent) else {
                return Err(json_option_type_error(
                    function,
                    "indent",
                    "an integer or None",
                    indent,
                ));
            };
            options.indent = Some(usize::try_from(level).unwrap_or(0).min(MAX_JSON_INDENT));
        }
    }
    if let Some(&ensure_ascii) = args.get(offset + 1) {
        if ensure_ascii != NONE {
            options.ensure_ascii = value::truthy(ensure_ascii);
        }
    }
    if let Some(&separators) = args.get(offset + 2) {
        if separators != NONE {
            let Some(items) = value::as_tuple(separators).or_else(|| value::as_list(separators))
            else {
                return Err(json_option_type_error(
                    function,
                    "separators",
                    "a tuple",
                    separators,
                ));
            };
            let (Some(item_separator), Some(key_separator)) = (
                items.first().and_then(|item| value::as_str(*item)),
                items.get(1).and_then(|item| value::as_str(*item)),
            ) else {
                return Err(exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("{function}() argument 'separators' must be a tuple of two strings"),
                ));
            };
            options.item_separator = item_separator.to_string();
            options.key_separator = key_separator.to_string();
        }
    }
    if let Some(&sort_keys) = args.get(offset + 3) {
        if sort_keys != NONE {
            options.sort_keys = value::truthy(sort_keys);
        }
    }
    // `skipkeys` (`offset + 4`) and `check_circular` (`offset + 5`) keep their
    // CPython defaults; Hydro's serializer only accepts string keys and tracks
    // cycles unconditionally.
    if let Some(&allow_nan) = args.get(offset + 6) {
        if allow_nan != NONE {
            options.allow_nan = value::truthy(allow_nan);
        }
    }
    if let Some(&default) = args.get(offset + 7) {
        options.default = default;
    }
    if let Some(&cls) = args.get(offset + 8) {
        options.cls = cls;
    }
    Ok(options)
}

/// Validates the `file` argument of `json.dump`/`json.load`.
fn json_file(file: i64, function: &str) -> Result<&'static value::FileState, i64> {
    match value::as_file(file) {
        Some(state) => Ok(state),
        None => Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "{function}() argument 'file' must be a file object, not {}",
                value::type_name(file)
            ),
        )),
    }
}

/// `json.dump(obj, file, indent=None, ensure_ascii=True, separators=None,
/// sort_keys=False)`: serialises like [`json_dumps`] and writes the result
/// with a single `FileState::write` call.
fn json_dump(args: &[i64]) -> i64 {
    let state = match json_file(args[1], "dump") {
        Ok(state) => state,
        Err(err) => return err,
    };
    let options = match json_options(args, 2, "dump") {
        Ok(options) => options,
        Err(err) => return err,
    };
    let mut out = String::new();
    let mut stack: Vec<i64> = Vec::new();
    if let Err(err) = dumps_value(args[0], 0, &mut stack, &mut out, &options) {
        return err;
    }
    match state.write(&out) {
        Ok(_) => NONE,
        Err(error) => value::raise_file_error(error),
    }
}

/// `json.load(file)`: reads the remaining file text and parses it with the
/// same parser as [`json_loads`].
fn json_load(file: i64) -> i64 {
    let state = match json_file(file, "load") {
        Ok(state) => state,
        Err(err) => return err,
    };
    match state.read(None) {
        Ok(source) => parse_json(source, JsonDecoderOptions::defaults()),
        Err(error) => value::raise_file_error(error),
    }
}

/// `json.dumps(obj, indent=None, ensure_ascii=True, separators=None,
/// sort_keys=False)`: CPython defaults are `", "`/`": "` separators, insertion
/// order and `ensure_ascii=True`.
fn json_dumps(args: &[i64]) -> i64 {
    let mut options = match json_options(args, 1, "dumps") {
        Ok(options) => options,
        Err(err) => return err,
    };
    // `dumps(obj, cls=Encoder)` constructs the encoder and runs it. A subclass
    // usually only overrides `default`, so the encoder's bound `default` is the
    // observable hook: serialise with it and the configured options.
    if options.cls != NONE {
        let instance = crate::builtins::call(options.cls, 0, std::ptr::null());
        if exc::pending() {
            return instance;
        }
        let roots = crate::heap::root_values(std::slice::from_ref(&instance));
        let bound = crate::core::methods::getattr(instance, b"default".as_ptr(), 7);
        let output = if exc::pending() {
            bound
        } else if value::as_function(bound).is_some() {
            options.default = bound;
            options.cls = NONE;
            let mut out = String::new();
            let mut stack: Vec<i64> = Vec::new();
            match dumps_value(args[0], 0, &mut stack, &mut out, &options) {
                Ok(()) => value::str_alloc(out),
                Err(err) => err,
            }
        } else {
            exc::raise_with_message(
                exc::TYPE_ERROR,
                "dumps() cls must provide a default() method",
            )
        };
        crate::heap::release_roots(roots);
        return output;
    }
    let mut out = String::new();
    let mut stack: Vec<i64> = Vec::new();
    match dumps_value(args[0], 0, &mut stack, &mut out, &options) {
        Ok(()) => value::str_alloc(out),
        Err(err) => err,
    }
}

/// Appends `width * depth` spaces; `indent` is already clamped by
/// [`json_options`], so the repeated push stays bounded.
fn write_indent(out: &mut String, width: usize, depth: usize) {
    for _ in 0..width.saturating_mul(depth) {
        out.push(' ');
    }
}

/// Appends the JSON form of `v`. Only heap objects created through
/// [`dumps_value`]'s errors can trigger a collection here, so the borrows into
/// containers taken below are never read again after an allocation.
fn dumps_value(
    v: i64,
    depth: usize,
    stack: &mut Vec<i64>,
    out: &mut String,
    options: &JsonOptions,
) -> Result<(), i64> {
    if v == NONE {
        out.push_str("null");
        return Ok(());
    }
    if v == TRUE {
        out.push_str("true");
        return Ok(());
    }
    if v == FALSE {
        out.push_str("false");
        return Ok(());
    }
    if let Some(n) = value::as_integer(v) {
        use std::fmt::Write as _;
        let _ = write!(out, "{n}");
        return Ok(());
    }
    if let Some(n) = value::as_bigint(v) {
        // Arbitrary-precision integers keep their exact decimal form.
        out.push_str(&n.to_string());
        return Ok(());
    }
    if let Some(s) = value::as_str(v) {
        write_json_string(s, options.ensure_ascii, out);
        return Ok(());
    }
    if let Some(f) = value::as_float(v) {
        if !options.allow_nan && (f.is_nan() || f.is_infinite()) {
            return Err(exc::raise_with_message(
                VALUE_ERROR,
                &format!(
                    "Out of range float values are not JSON compliant: {f}"
                ),
            ));
        }
        out.push_str(&json_float(f));
        return Ok(());
    }
    if let Some(items) = value::as_list(v).or_else(|| value::as_tuple(v)) {
        if stack.contains(&v) {
            return Err(circular_error());
        }
        if !crate::fiber::may_nest() {
            return Err(nesting_error("encoding a JSON object"));
        }
        stack.push(v);
        out.push('[');
        for (index, item) in items.iter().enumerate() {
            if index > 0 {
                if options.indent.is_some() {
                    out.push(',');
                } else {
                    out.push_str(&options.item_separator);
                }
            }
            if let Some(level) = options.indent {
                out.push('\n');
                write_indent(out, level, depth + 1);
            }
            dumps_value(*item, depth + 1, stack, out, options)?;
        }
        if let Some(level) = options.indent {
            if !items.is_empty() {
                out.push('\n');
                write_indent(out, level, depth);
            }
        }
        out.push(']');
        stack.pop();
        return Ok(());
    }
    if let Some(pairs) = value::as_dict(v) {
        if stack.contains(&v) {
            return Err(circular_error());
        }
        if !crate::fiber::may_nest() {
            return Err(nesting_error("encoding a JSON object"));
        }
        if options.sort_keys {
            // Render the keys once; `sort_keys` then only reorders this table.
            // Rendering allocates Rust strings (never Hydro objects), so the
            // values stay reachable through the dict while the table is built.
            let mut entries: Vec<(String, i64)> = Vec::with_capacity(pairs.len());
            for (key, item) in pairs.iter() {
                entries.push((json_key(*key, options.ensure_ascii)?, *item));
            }
            entries.sort_by(|left, right| left.0.cmp(&right.0));
            stack.push(v);
            out.push('{');
            for (index, (key, item)) in entries.iter().enumerate() {
                write_dict_separator(out, options, index, depth);
                out.push_str(key);
                out.push_str(&options.key_separator);
                dumps_value(*item, depth + 1, stack, out, options)?;
            }
            if let Some(level) = options.indent {
                if !entries.is_empty() {
                    out.push('\n');
                    write_indent(out, level, depth);
                }
            }
        } else {
            // No reordering needed: stream keys straight into the output.
            stack.push(v);
            out.push('{');
            for (index, (key, item)) in pairs.iter().enumerate() {
                write_dict_separator(out, options, index, depth);
                write_json_key(*key, options.ensure_ascii, out)?;
                out.push_str(&options.key_separator);
                dumps_value(*item, depth + 1, stack, out, options)?;
            }
            if let Some(level) = options.indent {
                if !pairs.is_empty() {
                    out.push('\n');
                    write_indent(out, level, depth);
                }
            }
        }
        out.push('}');
        stack.pop();
        return Ok(());
    }
    // CPython's encoder falls back to the `default=` callable for any object it
    // does not know, encoding whatever that returns in its place. A `default`
    // that hands the same object back would recurse forever, so that case is
    // reported as non-serializable.
    if options.default != NONE {
        let replacement = crate::builtins::call(options.default, 1, std::slice::from_ref(&v).as_ptr());
        if exc::pending() {
            return Err(NONE);
        }
        if replacement == v {
            return Err(serialize_error(v));
        }
        let roots = crate::heap::root_values(std::slice::from_ref(&replacement));
        let result = dumps_value(replacement, depth, stack, out, options);
        crate::heap::release_roots(roots);
        return result;
    }
    Err(serialize_error(v))
}

/// Writes the separator (and indentation) that precedes dict entry `index`.
fn write_dict_separator(out: &mut String, options: &JsonOptions, index: usize, depth: usize) {
    if index > 0 {
        if options.indent.is_some() {
            out.push(',');
        } else {
            out.push_str(&options.item_separator);
        }
    }
    if let Some(level) = options.indent {
        out.push('\n');
        write_indent(out, level, depth + 1);
    }
}

/// Appends a rendered dict key to `out` (string keys without a temporary).
fn write_json_key(key: i64, ensure_ascii: bool, out: &mut String) -> Result<(), i64> {
    if let Some(s) = value::as_str(key) {
        write_json_string(s, ensure_ascii, out);
        return Ok(());
    }
    out.push_str(&json_key(key, ensure_ascii)?);
    Ok(())
}

/// Renders a dict key. Scalars are accepted and always emitted as a quoted
/// JSON string; other types raise CPython's key `TypeError`.
fn json_key(key: i64, ensure_ascii: bool) -> Result<String, i64> {
    if let Some(s) = value::as_str(key) {
        let mut out = String::new();
        write_json_string(s, ensure_ascii, &mut out);
        return Ok(out);
    }
    let scalar = if key == NONE {
        Some("null".to_string())
    } else if key == TRUE {
        Some("true".to_string())
    } else if key == FALSE {
        Some("false".to_string())
    } else if let Some(n) = value::as_integer(key) {
        Some(n.to_string())
    } else if let Some(n) = value::as_bigint(key) {
        Some(n.to_string())
    } else {
        value::as_float(key).map(json_float)
    };
    match scalar {
        Some(text) => {
            let mut out = String::with_capacity(text.len() + 2);
            out.push('"');
            out.push_str(&text);
            out.push('"');
            Ok(out)
        }
        None => Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "keys must be str, int, float, bool or None, not {}",
                value::type_name(key)
            ),
        )),
    }
}

/// CPython's json float rendering: shortest round-tripping representation
/// with `NaN`/`Infinity` spellings.
fn json_float(f: f64) -> String {
    if f.is_nan() {
        return "NaN".to_string();
    }
    if f.is_infinite() {
        return if f.is_sign_negative() {
            "-Infinity".to_string()
        } else {
            "Infinity".to_string()
        };
    }
    value::format_float(f)
}

/// Appends `s` as a JSON string. With `ensure_ascii` everything outside
/// printable ASCII is written as `\uXXXX` (surrogate pairs above the BMP);
/// without it non-ASCII text stays raw while control characters keep their
/// escapes.
fn write_json_string(s: &str, ensure_ascii: bool, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if (ch as u32) < 0x20 => write_unicode_escape(ch as u32, out),
            ch if ensure_ascii && (ch as u32) >= 0x7f => write_unicode_escape(ch as u32, out),
            ch => out.push(ch),
        }
    }
    out.push('"');
}

fn write_unicode_escape(code: u32, out: &mut String) {
    use std::fmt::Write as _;
    if code <= 0xffff {
        // Writing into a String cannot fail.
        let _ = write!(out, "\\u{code:04x}");
        return;
    }
    let rest = code - 0x10000;
    let high = 0xd800 + (rest >> 10);
    let low = 0xdc00 + (rest & 0x3ff);
    let _ = write!(out, "\\u{high:04x}\\u{low:04x}");
}

/// `json.detect_encoding(bytes)`: the encoding of a JSON document supplied as
/// bytes, following CPython's BOM and null-byte sniffing.
fn detect_encoding(data: &[u8]) -> &'static str {
    if data.starts_with(&[0x00, 0x00, 0xFE, 0xFF]) || data.starts_with(&[0xFF, 0xFE, 0x00, 0x00]) {
        return "utf-32";
    }
    if data.starts_with(&[0xFE, 0xFF]) || data.starts_with(&[0xFF, 0xFE]) {
        return "utf-16";
    }
    if data.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return "utf-8-sig";
    }
    if data.len() >= 4 {
        // 00 00 -- -- : utf-32-be; 00 XX -- -- : utf-16-be.
        if data[0] == 0 {
            return if data[1] == 0 {
                "utf-32-be"
            } else {
                "utf-16-be"
            };
        }
        // XX 00 00 00 : utf-32-le; XX 00 00 XX / XX 00 XX -- : utf-16-le.
        if data[1] == 0 {
            return if data[2] == 0 && data[3] == 0 {
                "utf-32-le"
            } else {
                "utf-16-le"
            };
        }
    } else if data.len() == 2 {
        if data[0] == 0 {
            return "utf-16-be";
        }
        if data[1] == 0 {
            return "utf-16-le";
        }
    }
    "utf-8"
}

/// `json.loads(s, *, object_hook=None, parse_float=None, parse_int=None,
/// parse_constant=None, object_pairs_hook=None, cls=None)`: parses a `str`,
/// `bytes` or `bytearray` into runtime values, applying the keyword-only
/// decoder hooks. Bytes are decoded with the sniffed encoding under
/// `surrogatepass`, exactly like `Lib/json/__init__.py`.
fn json_loads(args: &[i64]) -> i64 {
    let options = JsonDecoderOptions::from_args(args);
    let Some(&input) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "loads() missing required argument 's'");
    };
    let text = if let Some(text) = value::as_str(input) {
        text.to_string()
    } else {
        let data = match value::as_bytes(input) {
            Some(data) => data,
            None => match value::as_bytearray(input) {
                Some(items) => items.as_slice(),
                None => {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!(
                            "the JSON object must be str, bytes or bytearray, not {}",
                            value::type_name(input)
                        ),
                    )
                }
            },
        };
        match crate::modules::codecs::decode_surrogatepass(data, detect_encoding(data)) {
            Ok(text) => text,
            Err(raised) => return raised,
        }
    };
    if options.cls != NONE {
        return json_decode_with_class(options.cls, &text, options);
    }
    // The parser must not depend on a reference into a heap object while new
    // objects are being created; `text` is already a private copy.
    parse_json(text, options)
}

/// Parses a complete JSON document (shared by `loads` and file `load`).
fn parse_json(source: String, options: JsonDecoderOptions) -> i64 {
    let mut parser = JsonParser {
        source,
        pos: 0,
        options,
    };
    match parser.parse_document() {
        Ok(result) => result,
        Err(err) => err,
    }
}

struct JsonParser {
    source: String,
    pos: usize,
    options: JsonDecoderOptions,
}

impl JsonParser {
    fn bytes(&self) -> &[u8] {
        self.source.as_bytes()
    }

    /// Current byte, or `None` at end of input.
    fn byte(&self) -> Option<u8> {
        self.bytes().get(self.pos).copied()
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.byte(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    /// Builds and raises a `JSONDecodeError` at the current position.
    fn error(&self, message: &str) -> i64 {
        json_parse_error_at(message, &self.source, self.pos)
    }

    /// Builds and raises a `JSONDecodeError` at an explicit position.
    fn error_at(&self, message: &str, pos: usize) -> i64 {
        json_parse_error_at(message, &self.source, pos)
    }

    fn consume(&mut self, word: &str) -> bool {
        // `pos` is always on a char boundary and `word` is ASCII.
        if self.source[self.pos..].starts_with(word) {
            self.pos += word.len();
            true
        } else {
            false
        }
    }

    fn literal(&mut self, word: &str) -> Result<(), i64> {
        if self.consume(word) {
            Ok(())
        } else {
            Err(self.error("Expecting value"))
        }
    }

    fn parse_document(&mut self) -> Result<i64, i64> {
        self.skip_whitespace();
        if self.byte().is_none() {
            return Err(self.error("Expecting value"));
        }
        let result = self.parse_value()?;
        self.skip_whitespace();
        if self.pos < self.bytes().len() {
            return Err(self.error("Extra data"));
        }
        Ok(result)
    }

    fn parse_value(&mut self) -> Result<i64, i64> {
        self.skip_whitespace();
        match self.byte() {
            Some(b'{') => self.parse_object(),
            Some(b'[') => self.parse_array(),
            Some(b'"') => {
                let text = self.parse_string()?;
                Ok(value::str_alloc(text))
            }
            Some(b't') => {
                self.literal("true")?;
                Ok(TRUE)
            }
            Some(b'f') => {
                self.literal("false")?;
                Ok(FALSE)
            }
            Some(b'n') => {
                self.literal("null")?;
                Ok(NONE)
            }
            Some(b'N') => {
                self.literal("NaN")?;
                self.constant("NaN", f64::NAN)
            }
            Some(b'I') => {
                self.literal("Infinity")?;
                self.constant("Infinity", f64::INFINITY)
            }
            Some(b'-') if self.source[self.pos..].starts_with("-Infinity") => {
                self.pos += "-Infinity".len();
                self.constant("-Infinity", f64::NEG_INFINITY)
            }
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            _ => Err(self.error("Expecting value")),
        }
    }

    /// Builds `NaN`/`Infinity`/`-Infinity`, applying `parse_constant` when the
    /// caller supplied one. CPython passes the token text to the hook.
    fn constant(&mut self, text: &str, fallback: f64) -> Result<i64, i64> {
        if self.options.parse_constant != NONE {
            return json_hook(
                self.options.parse_constant,
                value::str_alloc(text.to_string()),
            );
        }
        Ok(value::float_new(fallback))
    }

    fn parse_array(&mut self) -> Result<i64, i64> {
        if !crate::fiber::may_nest() {
            return Err(nesting_error("decoding a JSON document"));
        }
        self.pos += 1; // '['
        let array = value::list_new(Vec::new());
        self.skip_whitespace();
        if self.byte() == Some(b']') {
            self.pos += 1;
            return Ok(array);
        }
        loop {
            let item = self.parse_value()?;
            if let Some(mut items) = value::list_items_mut(array) {
                items.push(item);
                crate::heap::write_barrier_edge(array, item);
            }
            self.skip_whitespace();
            match self.byte() {
                Some(b',') => {
                    self.pos += 1;
                    // CPython reports a trailing comma as its own error at the
                    // character before the closing bracket.
                    self.skip_whitespace();
                    if self.byte() == Some(b']') {
                        return Err(
                            self.error_at("Illegal trailing comma before end of array", self.pos - 1)
                        );
                    }
                }
                Some(b']') => {
                    self.pos += 1;
                    return Ok(array);
                }
                _ => return Err(self.error("Expecting ',' delimiter")),
            }
        }
    }

    fn parse_object(&mut self) -> Result<i64, i64> {
        if !crate::fiber::may_nest() {
            return Err(nesting_error("decoding a JSON document"));
        }
        self.pos += 1; // '{'
        let object = value::dict_new(Vec::new());
        // `object_pairs_hook` sees the raw pairs in source order, including
        // duplicate keys, and replaces the dict. The tuples are appended to a
        // list as they are parsed, so the collector reaches them through the
        // tagged local instead of an unscanned Rust vector.
        let pairs = (self.options.object_pairs_hook != NONE).then(|| value::list_new(Vec::new()));
        self.skip_whitespace();
        if self.byte() == Some(b'}') {
            self.pos += 1;
            return self.finish_object(object, pairs);
        }
        loop {
            self.skip_whitespace();
            if self.byte() != Some(b'"') {
                return Err(self.error(
                    "Expecting property name enclosed in double quotes",
                ));
            }
            let raw_key = self.parse_string()?;
            // Root the key in a tagged local while the value is parsed.
            let key = value::str_alloc(raw_key);
            self.skip_whitespace();
            if self.byte() != Some(b':') {
                return Err(self.error("Expecting ':' delimiter"));
            }
            self.pos += 1;
            let item = self.parse_value()?;
            if let Some(mut pairs) = value::dict_pairs_mut(object) {
                crate::container::dict_insert_barrier(object, &mut pairs, key, item);
            }
            if let Some(pairs) = pairs {
                let pair = value::tuple_new(vec![key, item]);
                crate::container::list_append(pairs, pair);
            }
            self.skip_whitespace();
            match self.byte() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'}') => {
                    self.pos += 1;
                    return self.finish_object(object, pairs);
                }
                _ => return Err(self.error("Expecting ',' delimiter")),
            }
        }
    }

    /// Applies the object hooks to a finished object.
    ///
    /// `object_pairs_hook` receives the raw `(key, value)` list (duplicates
    /// included) and replaces the result; `object_hook` receives the dict the
    /// parser built and is ignored when `object_pairs_hook` is set, matching
    /// CPython's decoder.
    fn finish_object(&self, object: i64, pairs: Option<i64>) -> Result<i64, i64> {
        if self.options.object_pairs_hook != NONE {
            return json_hook(self.options.object_pairs_hook, pairs.unwrap_or(NONE));
        }
        if self.options.object_hook != NONE {
            return json_hook(self.options.object_hook, object);
        }
        Ok(object)
    }

    fn parse_number(&mut self) -> Result<i64, i64> {
        let start = self.pos;
        if self.byte() == Some(b'-') {
            self.pos += 1;
        }
        match self.byte() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                while matches!(self.byte(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(self.error("Expecting value")),
        }
        let mut is_float = false;
        if self.byte() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            let digits = self.pos;
            while matches!(self.byte(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == digits {
                return Err(self.error("Expecting value"));
            }
        }
        if matches!(self.byte(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.byte(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let digits = self.pos;
            while matches!(self.byte(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == digits {
                return Err(self.error("Expecting value"));
            }
        }
        // Copy the token before any allocation: `text` borrows `self.source`.
        let text = self.source[start..self.pos].to_string();
        if is_float {
            if self.options.parse_float != NONE {
                return json_hook(self.options.parse_float, value::str_alloc(text));
            }
            match text.parse::<f64>() {
                Ok(f) => Ok(value::float_new(f)),
                Err(_) => Err(self.error("Expecting value")),
            }
        } else {
            if self.options.parse_int != NONE {
                return json_hook(self.options.parse_int, value::str_alloc(text));
            }
            match text.parse::<num_bigint::BigInt>() {
                // `bigint_new` normalizes values inside the tagged range to
                // immediates, so small integers keep the fast path.
                Ok(n) => Ok(value::bigint_new(n)),
                Err(_) => Err(self.error("Expecting value")),
            }
        }
    }

    /// Parses a quoted string. `self.pos` must point at the opening quote.
    fn parse_string(&mut self) -> Result<String, i64> {
        self.pos += 1; // opening quote
        let mut out: Vec<u8> = Vec::new();
        loop {
            let Some(byte) = self.byte() else {
                return Err(self.error("Unterminated string starting at"));
            };
            match byte {
                b'"' => {
                    self.pos += 1;
                    return match String::from_utf8(out) {
                        Ok(text) => Ok(text),
                        Err(_) => Err(self.error("Invalid UTF-8 sequence")),
                    };
                }
                b'\\' => {
                    self.pos += 1;
                    self.parse_escape(&mut out)?;
                }
                0x00..=0x1f => {
                    return Err(self.error("Invalid control character at"));
                }
                _ => {
                    // Copy one complete UTF-8 scalar verbatim. The input is a
                    // Rust `String`, so `pos` is always on a char boundary.
                    let ch = self.source[self.pos..].chars().next().unwrap_or('\u{fffd}');
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                    self.pos += ch.len_utf8();
                }
            }
        }
    }

    /// Handles the escape sequence after a backslash (`self.pos` is past it).
    fn parse_escape(&mut self, out: &mut Vec<u8>) -> Result<(), i64> {
        let Some(byte) = self.byte() else {
            return Err(self.error("Unterminated string starting at"));
        };
        self.pos += 1;
        match byte {
            b'"' => out.push(b'"'),
            b'\\' => out.push(b'\\'),
            b'/' => out.push(b'/'),
            b'b' => out.push(0x08),
            b'f' => out.push(0x0c),
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b't' => out.push(b'\t'),
            b'u' => {
                let Some(code) = self.parse_hex4() else {
                    return Err(self.error("Invalid \\uXXXX escape"));
                };
                let scalar = if (0xd800..=0xdbff).contains(&code) {
                    // A high surrogate must be followed by a low surrogate;
                    // lone and invalid pairs become U+FFFD because Rust strings
                    // cannot store surrogate code points.
                    let saved = self.pos;
                    if self.consume("\\u") {
                        match self.parse_hex4() {
                            Some(low) if (0xdc00..=0xdfff).contains(&low) => {
                                0x10000 + ((code - 0xd800) << 10) + (low - 0xdc00)
                            }
                            _ => {
                                self.pos = saved;
                                0xfffd
                            }
                        }
                    } else {
                        0xfffd
                    }
                } else if (0xdc00..=0xdfff).contains(&code) {
                    0xfffd
                } else {
                    code
                };
                push_scalar(out, scalar);
            }
            _ => return Err(self.error("Invalid \\escape")),
        }
        Ok(())
    }

    /// Reads exactly four hex digits, leaving `pos` untouched on failure.
    fn parse_hex4(&mut self) -> Option<u32> {
        let bytes = self.bytes();
        if self.pos + 4 > bytes.len() {
            return None;
        }
        let mut code = 0u32;
        for index in 0..4 {
            let digit = (bytes[self.pos + index] as char).to_digit(16)?;
            code = code * 16 + digit;
        }
        self.pos += 4;
        Some(code)
    }
}

fn push_scalar(out: &mut Vec<u8>, scalar: u32) {
    let ch = char::from_u32(scalar).unwrap_or('\u{fffd}');
    let mut buf = [0u8; 4];
    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
}

/// Keyword dispatch for `json`/`_json`.
///
/// The spec declares the keyword names, so the generic binder has already
/// moved every supplied name into its positional slot. A name left here
/// belongs to no JSON signature and raises CPython's `TypeError`.
fn call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if let Some((name, _)) = keywords.first() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("{function}() got an unexpected keyword argument '{name}'"),
        );
    }
    json_call(function, args)
}

/// `constant_value`'s `json` arm: the dedicated `JSONDecodeError` subclass.
fn constant_module(module: &str, name: &str) -> Option<i64> {
    match (module, name) {
        ("json" | "_json", "JSONDecodeError") => Some(json_decode_error_class()),
        _ => None,
    }
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(json_call),
    call_kw: Some(call_kw),
    constant_module: Some(constant_module),
    getattr: Some(json_getattr),
    function_spec: Some(json_function_spec),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;
