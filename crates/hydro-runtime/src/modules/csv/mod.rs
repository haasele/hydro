//! `csv` / `_csv`: dialect-aware CSV reading and writing.
//!
//! The reader and writer surfaces live in [`crate::csv`]; this module owns the
//! dialect registry (`excel`, `excel-tab`, `unix`, plus registered dialects),
//! the `csv.Dialect`/`Sniffer`/`Error` classes, the format-parameter rules and
//! the generalised parser used when a dialect is passed explicitly.
//!
//! `csv` is the public CPython module and `_csv` its C accelerator; both
//! spellings serve the same implementation, so every `*_module` hook accepts
//! either name and behaves identically.

use super::ModuleDef;
use super::*;

const CSV_QUOTE_MINIMAL: i64 = 0;
const CSV_QUOTE_ALL: i64 = 1;

/// One resolved CSV dialect: the eight attributes `_csv.Dialect` stores.
///
/// `delimiter` and the two optional characters mirror CPython's one-character
/// string attributes; `lineterminator` stays a `String` because the writer is
/// free to use any terminator.
#[derive(Clone)]
struct CsvDialect {
    delimiter: char,
    quotechar: Option<char>,
    escapechar: Option<char>,
    doublequote: bool,
    skipinitialspace: bool,
    lineterminator: String,
    quoting: i64,
    strict: bool,
}

impl CsvDialect {
    /// CPython's `excel` dialect (the base of every other one).
    fn excel() -> CsvDialect {
        CsvDialect {
            delimiter: ',',
            quotechar: Some('"'),
            escapechar: None,
            doublequote: true,
            skipinitialspace: false,
            lineterminator: "\r\n".to_string(),
            quoting: CSV_QUOTE_MINIMAL,
            strict: false,
        }
    }

    /// `excel-tab`: `excel` with a TAB delimiter.
    fn excel_tab() -> CsvDialect {
        CsvDialect {
            delimiter: '\t',
            ..CsvDialect::excel()
        }
    }

    /// `unix`: `excel` with `\n` records and every field quoted.
    fn unix() -> CsvDialect {
        CsvDialect {
            lineterminator: "\n".to_string(),
            quoting: CSV_QUOTE_ALL,
            ..CsvDialect::excel()
        }
    }
}

/// The process-global, case-sensitive dialect registry, in registration
/// order. Built-in dialects are installed on first use; `register_dialect`
/// replaces an existing entry in place and `unregister_dialect` removes it.
static CSV_DIALECTS: LazyLock<Mutex<Vec<(String, CsvDialect)>>> = LazyLock::new(|| {
    Mutex::new(vec![
        ("excel".to_string(), CsvDialect::excel()),
        ("excel-tab".to_string(), CsvDialect::excel_tab()),
        ("unix".to_string(), CsvDialect::unix()),
    ])
});

fn csv_registry() -> &'static Mutex<Vec<(String, CsvDialect)>> {
    &CSV_DIALECTS
}

/// Locks the registry, recovering the guard if a previous panic poisoned it.
fn csv_registry_guard() -> MutexGuard<'static, Vec<(String, CsvDialect)>> {
    csv_registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn csv_dialect_lookup(name: &str) -> Option<CsvDialect> {
    csv_registry_guard()
        .iter()
        .find(|(key, _)| key.as_str() == name)
        .map(|(_, dialect)| dialect.clone())
}

/// `csv.field_size_limit` state: CPython's initial 128 KiB, process-global.
static CSV_FIELD_SIZE_LIMIT: AtomicI64 = AtomicI64::new(131_072);

// -------------------------------------------------------------------------
// csv classes
// -------------------------------------------------------------------------

/// Cached `csv.Error` class: a plain `Exception` subclass.
pub(crate) fn csv_error_class() -> i64 {
    let key = "csv.Error.class";
    if let Some(class) = globals::registry_get(key) {
        return class;
    }
    let class = value::class_new(
        "Error".to_string(),
        exc::exception_class(exc::EXCEPTION),
        Vec::new(),
    );
    let roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(key, class);
    heap::release_roots(roots);
    class
}

/// Raises `csv.Error(message)` and returns the pending dummy value.
fn csv_error(message: &str) -> i64 {
    let class = csv_error_class();
    let text = value::str_alloc(message.to_string());
    let roots = heap::root_values(&[class, text]);
    let instance = crate::builtins::call(class, 1, [text].as_ptr());
    heap::release_roots(roots);
    if exc::pending() {
        return NONE;
    }
    exc::raise_value(instance)
}

/// Cached `csv.Dialect` class.
///
/// The class attributes are the eight dialect slots with CPython's `None`
/// placeholder values; `get_dialect` returns an instance of this class with
/// every attribute resolved. Subclasses defined by user code (`class
/// MyDialect(csv.Dialect): ...`) freeze their own values on the derived class,
/// which is what pandas passes to `csv.reader`.
pub(crate) fn csv_dialect_class() -> i64 {
    let key = "csv.Dialect.class";
    if let Some(class) = globals::registry_get(key) {
        return class;
    }
    let attrs: Vec<(String, i64)> = [
        "delimiter",
        "quotechar",
        "escapechar",
        "doublequote",
        "skipinitialspace",
        "lineterminator",
        "quoting",
        "strict",
    ]
    .iter()
    .map(|name| (name.to_string(), NONE))
    .collect();
    let class = value::class_new_full(
        "Dialect".to_string(),
        value::object_class(),
        Vec::new(),
        attrs,
    );
    let roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(key, class);
    heap::release_roots(roots);
    class
}

/// Cached `csv.Sniffer` class, whose `sniff` method is a native function value.
pub(crate) fn csv_sniffer_class() -> i64 {
    let key = "csv.Sniffer.class";
    if let Some(class) = globals::registry_get(key) {
        return class;
    }
    let sniff = value::native_function_new("csv", "Sniffer.sniff", 3);
    let method_roots = heap::root_values(std::slice::from_ref(&sniff));
    let class = value::class_new_full(
        "Sniffer".to_string(),
        value::object_class(),
        vec![("sniff".to_string(), sniff, hydro_ir::MethodKind::Normal)],
        Vec::new(),
    );
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(key, class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    class
}

/// Builds a `csv.Dialect` instance carrying one dialect's eight attributes.
fn csv_dialect_instance(dialect: &CsvDialect) -> i64 {
    let class = csv_dialect_class();
    let instance = value::instance_new(class);
    let roots = heap::root_values(&[instance]);
    let set = |name: &str, item: i64| {
        let item_roots = heap::root_values(&[item]);
        value::instance_setattr(instance, name.to_string(), item);
        heap::release_roots(item_roots);
    };
    set("delimiter", value::str_alloc(dialect.delimiter.to_string()));
    set(
        "quotechar",
        dialect
            .quotechar
            .map(|ch| value::str_alloc(ch.to_string()))
            .unwrap_or(NONE),
    );
    set(
        "escapechar",
        dialect
            .escapechar
            .map(|ch| value::str_alloc(ch.to_string()))
            .unwrap_or(NONE),
    );
    set(
        "doublequote",
        if dialect.doublequote { TRUE } else { FALSE },
    );
    set(
        "skipinitialspace",
        if dialect.skipinitialspace {
            TRUE
        } else {
            FALSE
        },
    );
    set(
        "lineterminator",
        value::str_alloc(dialect.lineterminator.clone()),
    );
    set("quoting", encode_int(dialect.quoting));
    set("strict", if dialect.strict { TRUE } else { FALSE });
    heap::release_roots(roots);
    instance
}

// -------------------------------------------------------------------------
// Dialect attribute conversion
// -------------------------------------------------------------------------

fn csv_type_error(message: String) -> i64 {
    exc::raise_with_message(TYPE_ERROR, &message)
}

/// Reads one attribute from a dialect class or instance without running user
/// attribute hooks: instance values first, then the class linearization.
fn csv_dialect_attr(target: i64, name: &str) -> Option<i64> {
    if let Some(item) = value::instance_attr(target, name) {
        return Some(item);
    }
    let class = value::instance_class_value(target).or_else(|| {
        if value::as_class(target).is_some() {
            Some(target)
        } else {
            None
        }
    })?;
    match value::class_lookup(class, name)? {
        value::ClassEntry::Attr(item) => Some(item),
        value::ClassEntry::Method(_, function) => Some(function),
    }
}

/// `None` or a one-character string, CPython's character-attribute rule.
fn csv_char_attr(item: i64, name: &str, allow_none: bool) -> Result<Option<char>, i64> {
    if item == NONE {
        if allow_none {
            return Ok(None);
        }
        return Err(csv_type_error(format!(
            "{name} must be a 1-character string"
        )));
    }
    let Some(text) = value::as_str(item) else {
        return Err(csv_type_error(format!(
            "{name} must be a 1-character string, not {}",
            value::type_name(item)
        )));
    };
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) => Ok(Some(ch)),
        _ => Err(csv_type_error(format!(
            "{name} must be a 1-character string"
        ))),
    }
}

/// Applies one dialect format parameter (the `**fmtparams` of CPython's
/// reader/register_dialect) to `dialect`.
fn csv_apply_fmtparam(dialect: &mut CsvDialect, name: &str, item: i64) -> Result<(), i64> {
    match name {
        "delimiter" => {
            // A delimiter may never be a newline; CPython rejects that.
            let ch = csv_char_attr(item, "delimiter", false)?.unwrap_or(',');
            if matches!(ch, '\r' | '\n') {
                return Err(csv_error("\"delimiter\" must be a 1-character string"));
            }
            dialect.delimiter = ch;
        }
        "quotechar" => dialect.quotechar = csv_char_attr(item, "quotechar", true)?,
        "escapechar" => dialect.escapechar = csv_char_attr(item, "escapechar", true)?,
        "doublequote" => dialect.doublequote = value::truthy(item),
        "skipinitialspace" => dialect.skipinitialspace = value::truthy(item),
        "lineterminator" => {
            let Some(text) = value::as_str(item) else {
                return Err(csv_type_error(format!(
                    "lineterminator must be a string, not {}",
                    value::type_name(item)
                )));
            };
            dialect.lineterminator = text.to_string();
        }
        "quoting" => {
            let Some(quoting) = value::as_integer(item) else {
                return Err(csv_type_error(format!(
                    "quoting must be an integer, not {}",
                    value::type_name(item)
                )));
            };
            if !(0..=5).contains(&quoting) {
                return Err(csv_error("bad quoting value"));
            }
            dialect.quoting = quoting;
        }
        "strict" => dialect.strict = value::truthy(item),
        _ => {
            return Err(csv_type_error(format!(
                "'{name}' is an invalid keyword argument for this function"
            )))
        }
    }
    Ok(())
}

/// Resolves the base dialect argument of `reader`/`register_dialect`.
///
/// A string names a registered dialect (unknown names raise `csv.Error`), a
/// class or instance contributes whichever of the eight attributes it defines
/// (missing ones keep the `excel` default, matching CPython's attribute
/// fallback for dialect classes), and `None` means `excel`.
fn csv_dialect_from(target: i64) -> Result<CsvDialect, i64> {
    if target == NONE {
        return Ok(CsvDialect::excel());
    }
    if let Some(name) = value::as_str(target) {
        return match csv_dialect_lookup(name) {
            Some(dialect) => Ok(dialect),
            None => Err(csv_error("unknown dialect")),
        };
    }
    if value::as_class(target).is_some() || value::as_instance(target).is_some() {
        let mut dialect = CsvDialect::excel();
        for name in [
            "delimiter",
            "quotechar",
            "escapechar",
            "doublequote",
            "skipinitialspace",
            "lineterminator",
            "quoting",
            "strict",
        ] {
            if let Some(item) = csv_dialect_attr(target, name) {
                // `csv.Dialect`'s placeholder attributes are `None`; an
                // undefined slot keeps the `excel` default instead of failing
                // the whole dialect, which is how a subclass that only
                // overrides some fields behaves in practice.
                if item == NONE {
                    continue;
                }
                csv_apply_fmtparam(&mut dialect, name, item)?;
            }
        }
        return Ok(dialect);
    }
    Err(csv_type_error(format!(
        "\"{}\" is not a valid dialect",
        value::type_name(target)
    )))
}

// -------------------------------------------------------------------------
// Entry points
// -------------------------------------------------------------------------

pub(crate) fn csv_call(function: &str, args: &[i64]) -> i64 {
    match function {
        "reader" => match args.get(1) {
            Some(&dialect) => csv_reader_with(args[0], Some(dialect), &[], false, "csv.reader"),
            None => crate::csv::reader_new(args[0]),
        },
        "writer" => crate::csv::writer_new(args[0]),
        "DictReader" => match args.get(1) {
            Some(&dialect) => csv_reader_with(args[0], Some(dialect), &[], true, "csv.DictReader"),
            None => crate::csv::dict_reader_new(args[0]),
        },
        "DictWriter" => crate::csv::dict_writer_new(args[0], args[1]),
        "register_dialect" => {
            let Some(&name) = args.first() else {
                return csv_type_error(
                    "register_dialect() missing required argument 'name'".to_string(),
                );
            };
            csv_register(name, args.get(1).copied(), &[])
        }
        "unregister_dialect" => csv_unregister(args[0]),
        "get_dialect" => csv_get_dialect(args[0]),
        "list_dialects" => csv_list_dialects(),
        "field_size_limit" => csv_field_size_limit(args),
        "Sniffer.sniff" => csv_sniff(args),
        _ => missing_attribute("csv", function),
    }
}

/// Keyword-aware csv dispatch: `reader`/`DictReader` receive `dialect` and the
/// format parameters, `register_dialect` the base dialect and `**fmtparams`.
pub(crate) fn csv_call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    match function {
        "reader" | "DictReader" => {
            let dict_mode = function == "DictReader";
            let function_name = if dict_mode {
                "csv.DictReader"
            } else {
                "csv.reader"
            };
            let Some(&file) = args.first() else {
                return csv_type_error(format!(
                    "{function_name}() missing required argument 'file'"
                ));
            };
            let mut dialect = args.get(1).copied();
            let mut fmtparams = Vec::new();
            for (name, item) in keywords {
                if name == "dialect" {
                    if dialect.is_some() {
                        return csv_type_error(format!(
                            "{function_name}() got multiple values for argument 'dialect'"
                        ));
                    }
                    dialect = Some(*item);
                } else {
                    fmtparams.push((name.clone(), *item));
                }
            }
            csv_reader_with(file, dialect, &fmtparams, dict_mode, function_name)
        }
        "register_dialect" => {
            let Some(&name) = args.first() else {
                return csv_type_error(
                    "register_dialect() missing required argument 'name'".to_string(),
                );
            };
            let mut dialect = args.get(1).copied();
            let mut fmtparams = Vec::new();
            for (name, item) in keywords {
                if name == "dialect" {
                    if dialect.is_some() {
                        return csv_type_error(
                            "register_dialect() got multiple values for argument 'dialect'"
                                .to_string(),
                        );
                    }
                    dialect = Some(*item);
                } else {
                    fmtparams.push((name.clone(), *item));
                }
            }
            csv_register(name, dialect, &fmtparams)
        }
        // `csv.Sniffer().sniff(sample, delimiters=...)`: the binder moved a
        // named `delimiters` argument into its slot, so the positional shape
        // is already correct.
        "Sniffer.sniff" => {
            if let Some((name, _)) = keywords.first() {
                return csv_type_error(format!(
                    "sniff() got an unexpected keyword argument '{name}'"
                ));
            }
            csv_sniff(args)
        }
        _ if keywords.is_empty() => csv_call(function, args),
        _ => csv_type_error(format!(
            "csv.{function}() does not accept keyword arguments"
        )),
    }
}

/// `csv.reader`/`csv.DictReader` with a resolved dialect and format
/// parameters. The whole remaining file content is parsed with the dialect's
/// delimiter, quote and escape rules; the row storage and yielding stay the
/// shared [`crate::csv`] representation.
fn csv_reader_with(
    file: i64,
    dialect: Option<i64>,
    fmtparams: &[(String, i64)],
    dict_mode: bool,
    function: &str,
) -> i64 {
    let Some(state) = value::as_file(file) else {
        return csv_type_error(format!(
            "{function}() argument 1 must be a file object, not {}",
            value::type_name(file)
        ));
    };
    let mut dialect = match dialect {
        Some(target) => match csv_dialect_from(target) {
            Ok(dialect) => dialect,
            Err(error) => return error,
        },
        None => CsvDialect::excel(),
    };
    for (name, item) in fmtparams {
        if let Err(error) = csv_apply_fmtparam(&mut dialect, name, *item) {
            return error;
        }
    }
    let content = match state.read(None) {
        Ok(content) => content,
        Err(error) => return value::raise_file_error(error),
    };
    let mut rows = match csv_parse_rows(&content, &dialect) {
        Ok(rows) => rows,
        Err(message) => return csv_error(&message),
    };
    let header = if dict_mode {
        if rows.is_empty() {
            None
        } else {
            Some(rows.remove(0))
        }
    } else {
        None
    };
    value::csv_reader_new(rows, header)
}

/// Parses one document with `dialect`. This is the generalised form of
/// [`crate::csv::parse_rows`]: the same record/quote/escape state machine, but
/// every delimiter, quote character, escape character, whitespace and quoting
/// rule comes from the dialect. Record terminators stay `\r\n`, `\n` and lone
/// `\r`, like CPython's reader.
fn csv_parse_rows(text: &str, dialect: &CsvDialect) -> Result<Vec<Vec<String>>, String> {
    let chars: Vec<char> = text.chars().collect();
    let quoting_enabled = dialect.quoting != 3;
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut started = false;
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if quoted {
            if let Some(escape) = dialect.escapechar {
                if ch == escape {
                    if index + 1 < chars.len() {
                        field.push(chars[index + 1]);
                        index += 2;
                    } else {
                        field.push(ch);
                        index += 1;
                    }
                    continue;
                }
            }
            if quoting_enabled && Some(ch) == dialect.quotechar {
                if dialect.doublequote
                    && index + 1 < chars.len()
                    && Some(chars[index + 1]) == dialect.quotechar
                {
                    field.push(ch);
                    index += 2;
                } else {
                    quoted = false;
                    index += 1;
                }
            } else {
                field.push(ch);
                index += 1;
            }
            continue;
        }
        if let Some(escape) = dialect.escapechar {
            if ch == escape {
                if index + 1 < chars.len() {
                    field.push(chars[index + 1]);
                    index += 2;
                } else {
                    field.push(ch);
                    index += 1;
                }
                started = true;
                continue;
            }
        }
        if quoting_enabled && Some(ch) == dialect.quotechar {
            if started {
                if dialect.doublequote
                    && index + 1 < chars.len()
                    && Some(chars[index + 1]) == dialect.quotechar
                {
                    field.push(ch);
                    index += 2;
                    continue;
                }
                // Non-strict keeps a quote inside an unquoted field literally,
                // CPython's default reading rule.
                field.push(ch);
            } else {
                quoted = true;
                started = true;
            }
            index += 1;
            continue;
        }
        if ch == dialect.delimiter {
            row.push(std::mem::take(&mut field));
            started = false;
            index += 1;
            if dialect.skipinitialspace {
                while index < chars.len() && chars[index] == ' ' {
                    index += 1;
                }
            }
            continue;
        }
        if ch == '\r' || ch == '\n' {
            if started || !row.is_empty() {
                row.push(std::mem::take(&mut field));
            }
            rows.push(std::mem::take(&mut row));
            started = false;
            if ch == '\r' && index + 1 < chars.len() && chars[index + 1] == '\n' {
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        field.push(ch);
        started = true;
        index += 1;
    }
    if quoted {
        return Err("unexpected end of data".to_string());
    }
    if started || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    Ok(rows)
}

/// `csv.register_dialect(name, dialect='excel', **fmtparams)`.
fn csv_register(name: i64, dialect: Option<i64>, fmtparams: &[(String, i64)]) -> i64 {
    let Some(name) = value::as_str(name) else {
        return csv_type_error(format!(
            "dialect name must be a string, not {}",
            value::type_name(name)
        ));
    };
    let name = name.to_string();
    let mut resolved = match dialect {
        Some(target) => match csv_dialect_from(target) {
            Ok(dialect) => dialect,
            Err(error) => return error,
        },
        None => CsvDialect::excel(),
    };
    for (param, item) in fmtparams {
        if let Err(error) = csv_apply_fmtparam(&mut resolved, param, *item) {
            return error;
        }
    }
    let mut registry = csv_registry_guard();
    match registry
        .iter_mut()
        .find(|(key, _)| key.as_str() == name.as_str())
    {
        Some((_, existing)) => *existing = resolved,
        None => registry.push((name, resolved)),
    }
    NONE
}

/// `csv.unregister_dialect(name)`.
fn csv_unregister(name: i64) -> i64 {
    let Some(name) = value::as_str(name) else {
        return csv_type_error(format!(
            "dialect name must be a string, not {}",
            value::type_name(name)
        ));
    };
    let mut registry = csv_registry_guard();
    let Some(position) = registry.iter().position(|(key, _)| key.as_str() == name) else {
        return csv_error("unknown dialect");
    };
    registry.remove(position);
    NONE
}

/// `csv.get_dialect(name)`: a fresh `csv.Dialect` instance.
fn csv_get_dialect(name: i64) -> i64 {
    let Some(name) = value::as_str(name) else {
        return csv_type_error(format!(
            "dialect name must be a string, not {}",
            value::type_name(name)
        ));
    };
    match csv_dialect_lookup(name) {
        Some(dialect) => csv_dialect_instance(&dialect),
        None => csv_error("unknown dialect"),
    }
}

/// `csv.list_dialects()`: every registered name in registration order.
fn csv_list_dialects() -> i64 {
    let names: Vec<String> = csv_registry_guard()
        .iter()
        .map(|(name, _)| name.clone())
        .collect();
    let list = value::list_new(Vec::new());
    let roots = heap::root_values(std::slice::from_ref(&list));
    for name in names {
        let item = value::str_alloc(name);
        let item_roots = heap::root_values(std::slice::from_ref(&item));
        container::list_append(list, item);
        heap::release_roots(item_roots);
    }
    heap::release_roots(roots);
    list
}

/// `csv.field_size_limit([new_limit])`: returns the previous (or current)
/// limit.
fn csv_field_size_limit(args: &[i64]) -> i64 {
    if args.is_empty() {
        return encode_int(CSV_FIELD_SIZE_LIMIT.load(Ordering::Relaxed));
    }
    let Some(limit) = value::as_integer(args[0]) else {
        return csv_type_error(format!(
            "limit must be an integer, not {}",
            value::type_name(args[0])
        ));
    };
    encode_int(CSV_FIELD_SIZE_LIMIT.swap(limit, Ordering::Relaxed))
}

/// `csv.Sniffer().sniff(sample, delimiters=None)`.
///
/// Counts each candidate delimiter outside quoted regions of the sample and
/// returns a `csv.Dialect` instance whose `delimiter` is the most frequent
/// candidate. `delimiters` may be a string or a sequence of one-character
/// strings; `None` uses CPython's default candidate list.
fn csv_sniff(args: &[i64]) -> i64 {
    // `args[0]` is the receiver.
    let Some(sample) = args.get(1).and_then(|item| value::as_str(*item)) else {
        return csv_type_error(format!(
            "sniff() argument must be a string, not {}",
            args.get(1)
                .map(|item| value::type_name(*item))
                .unwrap_or("None")
        ));
    };
    let mut candidates: Vec<char> = match args.get(2).copied() {
        None | Some(NONE) => vec![',', '\t', ';', ' ', ':'],
        Some(target) => {
            if let Some(text) = value::as_str(target) {
                text.chars().collect()
            } else if let Some(items) = value::as_list(target).or_else(|| value::as_tuple(target)) {
                let mut chars = Vec::new();
                for item in items {
                    let Some(text) = value::as_str(*item) else {
                        return csv_type_error(format!(
                            "delimiters must be a string or a sequence of strings, not {}",
                            value::type_name(*item)
                        ));
                    };
                    chars.extend(text.chars());
                }
                chars
            } else {
                return csv_type_error(format!(
                    "delimiters must be a string or a sequence of strings, not {}",
                    value::type_name(target)
                ));
            }
        }
    };
    candidates.retain(|candidate| !matches!(*candidate, '\r' | '\n'));
    if candidates.is_empty() {
        return csv_error("Could not determine delimiter");
    }
    // Count candidates outside the sample's quote regions. The sniffer's
    // quote default is `"`, matching CPython's `Sniffer.sniff`.
    let quote = '"';
    let mut counts = vec![0usize; candidates.len()];
    let mut quoted = false;
    let mut chars = sample.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == quote {
            if quoted && chars.peek() == Some(&quote) {
                chars.next();
            } else {
                quoted = !quoted;
            }
            continue;
        }
        if quoted {
            continue;
        }
        if let Some(position) = candidates.iter().position(|candidate| *candidate == ch) {
            counts[position] += 1;
        }
    }
    let Some(best) = counts
        .iter()
        .enumerate()
        .filter(|(_, count)| **count > 0)
        .max_by_key(|(position, count)| (**count, std::cmp::Reverse(*position)))
        .map(|(position, _)| position)
    else {
        return csv_error("Could not determine delimiter");
    };
    let dialect = CsvDialect {
        delimiter: candidates[best],
        ..CsvDialect::excel()
    };
    csv_dialect_instance(&dialect)
}

// -------------------------------------------------------------------------
// Registry hooks
// -------------------------------------------------------------------------

/// The `QUOTE_*` values and the csv classes, for `csv` and `_csv`.
fn constant_module(module: &str, name: &str) -> Option<i64> {
    if !matches!(module, "csv" | "_csv") {
        return None;
    }
    match name {
        // The classes are real values: `pandas` subclasses `Dialect`, calls
        // `Sniffer().sniff(...)` and catches `csv.Error`.
        "Dialect" => Some(csv_dialect_class()),
        "Sniffer" => Some(csv_sniffer_class()),
        "Error" => Some(csv_error_class()),
        "QUOTE_MINIMAL" => Some(encode_int(0)),
        "QUOTE_ALL" => Some(encode_int(1)),
        "QUOTE_NONNUMERIC" => Some(encode_int(2)),
        "QUOTE_NONE" => Some(encode_int(3)),
        "QUOTE_STRINGS" => Some(encode_int(4)),
        "QUOTE_NOTNULL" => Some(encode_int(5)),
        _ => None,
    }
}

/// The class attributes of `csv` and `_csv`.
fn getattr_module(module: &str, name: &str) -> Option<i64> {
    if !matches!(module, "csv" | "_csv") {
        return None;
    }
    match name {
        "Dialect" => Some(csv_dialect_class()),
        "Sniffer" => Some(csv_sniffer_class()),
        "Error" => Some(csv_error_class()),
        _ => None,
    }
}

mod specs;

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(csv_call),
    call_kw: Some(csv_call_kw),
    constant_module: Some(constant_module),
    getattr_module: Some(getattr_module),
    function_spec: Some(specs::function_spec),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;
