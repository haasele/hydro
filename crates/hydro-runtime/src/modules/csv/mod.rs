//! `csv` / `_csv`: dialect-aware CSV reading and writing.
//!
//! The reader's row storage lives in [`crate::csv`]; this module owns the
//! dialect registry (`excel`, `excel-tab`, `unix`, plus registered dialects),
//! the `csv.Dialect`/`Sniffer`/`Error` classes, the format-parameter rules, the
//! generalised parser used when a dialect is passed explicitly, and the
//! `csv.writer`/`csv.DictWriter` objects themselves.
//!
//! A writer is an instance of the cached `writer` class (or of its
//! `DictWriter` subclass). Its attribute table holds the target, the resolved
//! dialect and, for the dict variant, the field names, so every format
//! parameter — `lineterminator` included — is honoured when a record is
//! serialised and the collector keeps the target alive.
//!
//! `csv` is the public CPython module and `_csv` its C accelerator; both
//! spellings serve the same implementation, so every `*_module` hook accepts
//! either name and behaves identically.

use super::ModuleDef;
use super::*;

const CSV_QUOTE_MINIMAL: i64 = 0;
const CSV_QUOTE_ALL: i64 = 1;
const CSV_QUOTE_NONNUMERIC: i64 = 2;
const CSV_QUOTE_NONE: i64 = 3;
const CSV_QUOTE_STRINGS: i64 = 4;
const CSV_QUOTE_NOTNULL: i64 = 5;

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

/// Cached built-in dialect classes `csv.excel`, `csv.excel_tab` and
/// `csv.unix_dialect`.
///
/// CPython defines them as subclasses of `csv.Dialect` that override a few
/// slots; user code subclasses them (for example `class EscapedExcel(csv.excel):
/// quoting = csv.QUOTE_NONE`), so they must be real class values whose
/// attributes the dialect resolver reads through the MRO.
fn csv_builtin_dialect_class(name: &str) -> i64 {
    let key = format!("csv.{name}.class");
    if let Some(class) = globals::registry_get(&key) {
        return class;
    }
    let parent = csv_dialect_class();
    let (delimiter, lineterminator, quoting) = match name {
        "excel_tab" => ('\t', "\r\n", CSV_QUOTE_MINIMAL),
        "unix_dialect" => (',', "\n", CSV_QUOTE_ALL),
        _ => (',', "\r\n", CSV_QUOTE_MINIMAL),
    };
    let attrs = vec![
        ("delimiter".to_string(), value::str_alloc(delimiter.to_string())),
        ("quotechar".to_string(), value::str_alloc("\"".to_string())),
        ("doublequote".to_string(), TRUE),
        ("skipinitialspace".to_string(), FALSE),
        (
            "lineterminator".to_string(),
            value::str_alloc(lineterminator.to_string()),
        ),
        ("quoting".to_string(), encode_int(quoting)),
    ];
    let class = value::class_new_full(name.to_string(), parent, Vec::new(), attrs);
    let roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(&key, class);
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
    let has_header = value::native_function_new("csv", "Sniffer.has_header", 2);
    let method_roots = heap::root_values(&[sniff, has_header]);
    let class = value::class_new_full(
        "Sniffer".to_string(),
        value::object_class(),
        vec![
            ("sniff".to_string(), sniff, hydro_ir::MethodKind::Normal),
            (
                "has_header".to_string(),
                has_header,
                hydro_ir::MethodKind::Normal,
            ),
        ],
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

/// Raises `ValueError(message)`, the class CPython's `DictWriter` uses for a
/// row with keys outside `fieldnames`.
fn csv_value_error(message: &str) -> i64 {
    exc::raise_with_message(VALUE_ERROR, message)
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
        "reader" => csv_reader_with(args[0], args.get(1).copied(), &[], false, None, None, None),
        // `writer(file, dialect='excel', **fmtparams)`: the positional shape
        // also accepts the dialect, like CPython's `_csv.writer`.
        "writer" => {
            let Some(&file) = args.first() else {
                return csv_type_error("csv.writer() missing required argument 'file'".to_string());
            };
            csv_writer_with(file, args.get(1).copied(), &[], "csv.writer")
        }
        // `DictReader(f, fieldnames=None, restkey=None, restval=None,
        // dialect='excel', *args, **kwds)`.
        "DictReader" => csv_reader_with(
            args[0],
            args.get(4).copied(),
            &[],
            true,
            args.get(1).copied(),
            args.get(2).copied(),
            args.get(3).copied(),
        ),
        // `DictWriter(f, fieldnames, restval='', extrasaction='raise',
        // dialect='excel', **kwds)`.
        "DictWriter" => {
            let Some(&file) = args.first() else {
                return csv_type_error(
                    "csv.DictWriter() missing required argument 'f'".to_string(),
                );
            };
            let Some(&fieldnames) = args.get(1) else {
                return csv_type_error(
                    "csv.DictWriter() missing required argument 'fieldnames'".to_string(),
                );
            };
            csv_dict_writer_with(
                file,
                fieldnames,
                args.get(2).copied().unwrap_or(NONE),
                args.get(3).copied().unwrap_or(NONE),
                args.get(4).copied(),
                &[],
            )
        }
        // Writer methods, reached through a native function value bound to the
        // writer instance (the receiver is the first argument).
        "writer.writerow" => {
            let Some(&writer) = args.first() else {
                return csv_type_error("writer.writerow() missing self".to_string());
            };
            csv_writerow(writer, args.get(1).copied().unwrap_or(NONE))
        }
        "writer.writerows" => {
            let Some(&writer) = args.first() else {
                return csv_type_error("writer.writerows() missing self".to_string());
            };
            csv_writerows(writer, args.get(1).copied().unwrap_or(NONE))
        }
        "writer.writeheader" => csv_writeheader(args.first().copied().unwrap_or(NONE)),
        // `str(csv.writer(...))` keeps the accelerator's rendering.
        "writer.__str__" => value::str_from_bytes(b"<csv.writer>"),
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
        "Sniffer.has_header" => csv_has_header(args),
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
            // `DictReader` consumes `fieldnames`/`restkey`/`restval` before
            // `dialect`; a plain `reader`'s second slot is the dialect.
            let mut dialect = if dict_mode {
                args.get(4).copied()
            } else {
                args.get(1).copied()
            };
            let mut fieldnames = args.get(1).copied().filter(|_| dict_mode);
            let mut restkey = args.get(2).copied().filter(|_| dict_mode);
            let mut restval = args.get(3).copied().filter(|_| dict_mode);
            let mut fmtparams = Vec::new();
            for (name, item) in keywords {
                match name.as_str() {
                    "dialect" => {
                        if dialect.is_some() {
                            return csv_type_error(format!(
                                "{function_name}() got multiple values for argument 'dialect'"
                            ));
                        }
                        dialect = Some(*item);
                    }
                    "fieldnames" if dict_mode => fieldnames = Some(*item),
                    "restkey" if dict_mode => restkey = Some(*item),
                    "restval" if dict_mode => restval = Some(*item),
                    _ => fmtparams.push((name.clone(), *item)),
                }
            }
            csv_reader_with(
                file,
                dialect,
                &fmtparams,
                dict_mode,
                fieldnames,
                restkey,
                restval,
            )
        }
        // `csv.writer(file, dialect='excel', **fmtparams)`: the dialect may be
        // named or positional and every other name is a format parameter
        // (`lineterminator`, `delimiter`, `quoting`, ...).
        "writer" => {
            let Some(&file) = args.first() else {
                return csv_type_error("csv.writer() missing required argument 'file'".to_string());
            };
            let (dialect, fmtparams) =
                match csv_writer_dialect_args(args.get(1).copied(), keywords, "csv.writer") {
                    Ok(options) => options,
                    Err(error) => return error,
                };
            csv_writer_with(file, dialect, &fmtparams, "csv.writer")
        }
        // `csv.DictWriter(f, fieldnames, restval='', extrasaction='raise',
        // dialect='excel', **kwds)`: like CPython's Python class, the format
        // parameters pass through to the writer it wraps.
        "DictWriter" => {
            let Some(&file) = args.first() else {
                return csv_type_error(
                    "csv.DictWriter() missing required argument 'f'".to_string(),
                );
            };
            // `fieldnames`, `restval` and `extrasaction` are named parameters
            // of the Python class; every other keyword is a dialect format
            // parameter forwarded to the writer it wraps.
            let mut fieldnames = args.get(1).copied();
            let mut restval = args.get(2).copied();
            let mut extrasaction = args.get(3).copied();
            let mut fmt_keywords: Vec<(String, i64)> = Vec::new();
            for (name, item) in keywords {
                match name.as_str() {
                    "fieldnames" => fieldnames = Some(*item),
                    "restval" => restval = Some(*item),
                    "extrasaction" => extrasaction = Some(*item),
                    _ => fmt_keywords.push((name.clone(), *item)),
                }
            }
            let Some(fieldnames) = fieldnames else {
                return csv_type_error(
                    "csv.DictWriter() missing required argument 'fieldnames'".to_string(),
                );
            };
            let (dialect, fmtparams) = match csv_writer_dialect_args(
                args.get(4).copied(),
                &fmt_keywords,
                "csv.DictWriter",
            ) {
                Ok(options) => options,
                Err(error) => return error,
            };
            csv_dict_writer_with(
                file,
                fieldnames,
                restval.unwrap_or(NONE),
                extrasaction.unwrap_or(NONE),
                dialect,
                &fmtparams,
            )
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
    fieldnames: Option<i64>,
    restkey: Option<i64>,
    restval: Option<i64>,
) -> i64 {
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
    // `csv.reader` accepts a native file or any iterable of strings (the
    // `io.StringIO` case). The whole document is materialised, so a file-like
    // object is read through `read()` and everything else is joined from its
    // lines.
    let content = if let Some(state) = value::as_file(file) {
        match state.read(None) {
            Ok(content) => content,
            Err(error) => return value::raise_file_error(error),
        }
    } else {
        let iterator = crate::iter::iter_of(file);
        if exc::pending() {
            return NONE;
        }
        let roots = heap::root_values(&[iterator]);
        let mut text = String::new();
        loop {
            let mut item = NONE;
            let status = crate::iter::iter_next(iterator, &mut item);
            if exc::pending() {
                heap::release_roots(roots);
                return NONE;
            }
            if status == 0 {
                break;
            }
            match value::as_str(item) {
                Some(line) => {
                    // Each item is one line, with or without its own line
                    // terminator: CPython's parser ends a record at the item
                    // boundary, so a missing terminator must not merge it with
                    // the next line (`csv.reader(["a,b", "c,d"])` is two rows).
                    if !text.is_empty()
                        && !matches!(text.as_bytes().last(), Some(b'\n' | b'\r'))
                    {
                        text.push('\n');
                    }
                    text.push_str(line);
                }
                None => {
                    heap::release_roots(roots);
                    return csv_type_error(format!(
                        "iterator should return strings, not {} (the file should be opened in text mode)",
                        value::type_name(item)
                    ));
                }
            }
        }
        heap::release_roots(roots);
        text
    };
    let mut rows = match csv_parse_rows(&content, &dialect) {
        Ok(rows) => rows,
        Err(message) => return csv_error(&message),
    };
    // `fieldnames=` supplies the header directly and leaves every row as
    // data; otherwise a `DictReader` consumes the first record as the header.
    let header = if dict_mode {
        match fieldnames {
            Some(names) if names != NONE => match csv_field_names(names) {
                Ok(names) => Some(names),
                Err(error) => return error,
            },
            _ => {
                if rows.is_empty() {
                    None
                } else {
                    Some(rows.remove(0))
                }
            }
        }
    } else {
        None
    };
    let restkey = match restkey {
        Some(value) if value != NONE => match value::as_str(value) {
            Some(name) => Some(name.to_string()),
            None => {
                return csv_type_error(format!(
                    "restkey must be a string or None, not {}",
                    value::type_name(value)
                ))
            }
        },
        _ => None,
    };
    let restval = match restval {
        Some(value) if value != NONE => match value::as_str(value) {
            Some(text) => Some(text.to_string()),
            None => {
                return csv_type_error(format!(
                    "restval must be a string or None, not {}",
                    value::type_name(value)
                ))
            }
        },
        _ => None,
    };
    value::csv_reader_new_full(rows, header, restkey, restval)
}

/// Converts a `fieldnames=` argument to the reader's owned field list.
fn csv_field_names(value_in: i64) -> Result<Vec<String>, i64> {
    let Some(items) = value::as_list(value_in).or_else(|| value::as_tuple(value_in)) else {
        return Err(csv_type_error(format!(
            "fieldnames must be a list or tuple, not {}",
            value::type_name(value_in)
        )));
    };
    let mut names = Vec::with_capacity(items.len());
    for item in items {
        let Some(name) = value::as_str(*item) else {
            return Err(csv_type_error(format!(
                "fieldnames must be strings, not {}",
                value::type_name(*item)
            )));
        };
        names.push(name.to_string());
    }
    Ok(names)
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

/// `csv.Sniffer().has_header(sample)`: CPython's heuristic -- a column whose
/// header cell is textual while its data cells are all numeric counts towards
/// "has a header".
fn csv_has_header(args: &[i64]) -> i64 {
    let Some(sample) = args.get(1).and_then(|item| value::as_str(*item)) else {
        return csv_type_error(format!(
            "has_header() argument must be a string, not {}",
            args.get(1)
                .map(|item| value::type_name(*item))
                .unwrap_or("None")
        ));
    };
    let dialect_value = csv_sniff(args);
    if exc::pending() {
        return dialect_value;
    }
    let dialect = match csv_dialect_from(dialect_value) {
        Ok(dialect) => dialect,
        Err(error) => return error,
    };
    let rows = match csv_parse_rows(sample, &dialect) {
        Ok(rows) => rows,
        Err(message) => return csv_error(&message),
    };
    if rows.len() < 2 {
        return value::bool_value(false);
    }
    let header = &rows[0];
    let mut textual_columns = 0i64;
    for (column, header_cell) in header.iter().enumerate() {
        if is_csv_number(header_cell) {
            continue;
        }
        let mut seen = false;
        let mut all_numeric = true;
        for row in &rows[1..] {
            if let Some(cell) = row.get(column) {
                seen = true;
                if !is_csv_number(cell) {
                    all_numeric = false;
                    break;
                }
            }
        }
        if seen && all_numeric {
            textual_columns += 1;
        }
    }
    value::bool_value(textual_columns > 0)
}

fn is_csv_number(text: &str) -> bool {
    text.trim().parse::<f64>().is_ok()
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
// Writer objects
// -------------------------------------------------------------------------

/// Instance attribute holding the writer's target file object.
const WRITER_TARGET: &str = "_file";
/// Instance attribute holding a `DictWriter`'s field names.
const WRITER_FIELDNAMES: &str = "fieldnames";
/// Instance attribute holding a `DictWriter`'s `restval`.
const WRITER_RESTVAL: &str = "_restval";
/// Instance attribute holding a `DictWriter`'s normalised `extrasaction`.
const WRITER_EXTRASACTION: &str = "_extrasaction";

/// What a `DictWriter` does with keys outside `fieldnames`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ExtrasAction {
    Raise,
    Ignore,
}

/// Cached `csv.writer` class: `csv.writer(...)` returns an instance of it.
///
/// The object keeps its target file, its resolved dialect and (for the
/// `DictWriter` subclass) the field names in its attribute table, which the
/// collector traces — the file therefore stays open as long as the writer is
/// reachable, matching CPython's C writer holding a reference to it.
fn csv_writer_class() -> i64 {
    let key = "csv.writer.class";
    if let Some(class) = globals::registry_get(key) {
        return class;
    }
    let writerow = value::native_function_new("csv", "writer.writerow", 2);
    let writerows = value::native_function_new("csv", "writer.writerows", 2);
    let text = value::native_function_new("csv", "writer.__str__", 1);
    let method_roots = heap::root_values(&[writerow, writerows, text]);
    let class = value::class_new_full(
        "writer".to_string(),
        value::object_class(),
        vec![
            (
                "writerow".to_string(),
                writerow,
                hydro_ir::MethodKind::Normal,
            ),
            (
                "writerows".to_string(),
                writerows,
                hydro_ir::MethodKind::Normal,
            ),
            ("__str__".to_string(), text, hydro_ir::MethodKind::Normal),
        ],
        Vec::new(),
    );
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(key, class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    class
}

/// Cached `csv.DictWriter` class: a `writer` subclass that adds
/// `writeheader()` and turns dict rows into field-ordered records.
fn csv_dict_writer_class() -> i64 {
    let key = "csv.DictWriter.class";
    if let Some(class) = globals::registry_get(key) {
        return class;
    }
    let writeheader = value::native_function_new("csv", "writer.writeheader", 1);
    let method_roots = heap::root_values(std::slice::from_ref(&writeheader));
    let base = csv_writer_class();
    let class = value::class_new_full(
        "DictWriter".to_string(),
        base,
        vec![(
            "writeheader".to_string(),
            writeheader,
            hydro_ir::MethodKind::Normal,
        )],
        Vec::new(),
    );
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(key, class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    class
}

/// The construction options of a writer object.
struct CsvWriterOptions {
    /// Tagged target file.
    file: i64,
    /// The fully resolved dialect (base dialect plus `**fmtparams`).
    dialect: CsvDialect,
    /// `Some` for a `DictWriter`: the field names, in record order.
    fieldnames: Option<i64>,
    /// `DictWriter`'s value for a missing key (`None` means the empty field).
    restval: i64,
    extrasaction: ExtrasAction,
}

/// Builds one writer object from its resolved options.
fn csv_writer_instance(options: CsvWriterOptions) -> i64 {
    let class = match options.fieldnames {
        Some(_) => csv_dict_writer_class(),
        None => csv_writer_class(),
    };
    let instance = value::instance_new(class);
    let roots = heap::root_values(std::slice::from_ref(&instance));
    let set = |name: &str, item: i64| {
        let item_roots = heap::root_values(&[item]);
        value::instance_setattr(instance, name.to_string(), item);
        heap::release_roots(item_roots);
    };
    set("dialect", csv_dialect_instance(&options.dialect));
    set(WRITER_TARGET, options.file);
    if let Some(fieldnames) = options.fieldnames {
        set(WRITER_FIELDNAMES, fieldnames);
        set(WRITER_RESTVAL, options.restval);
        set(
            WRITER_EXTRASACTION,
            value::str_alloc(
                match options.extrasaction {
                    ExtrasAction::Raise => "raise",
                    ExtrasAction::Ignore => "ignore",
                }
                .to_string(),
            ),
        );
    }
    heap::release_roots(roots);
    instance
}

/// The state a writer instance carries in its attribute table.
struct WriterState {
    file: i64,
    dialect: CsvDialect,
    /// `Some` for a `DictWriter`.
    fieldnames: Option<i64>,
    restval: i64,
    extrasaction: ExtrasAction,
}

/// Reads a writer instance back into [`WriterState`]. A missing target means
/// the receiver never came from `csv.writer`, so it is a type error rather
/// than an attribute error.
fn csv_writer_state(writer: i64) -> Result<WriterState, i64> {
    let Some(file) = value::instance_attr(writer, WRITER_TARGET) else {
        return Err(csv_type_error(format!(
            "descriptor 'writerow' for 'writer' objects does not apply to '{}' object",
            value::type_name(writer)
        )));
    };
    let Some(dialect) = value::instance_attr(writer, "dialect") else {
        return Err(csv_type_error(format!(
            "descriptor 'writerow' for 'writer' objects does not apply to '{}' object",
            value::type_name(writer)
        )));
    };
    let dialect = csv_dialect_from(dialect)?;
    let extrasaction = match value::instance_attr(writer, WRITER_EXTRASACTION)
        .and_then(|item| value::as_str(item).map(str::to_string))
        .as_deref()
    {
        Some("ignore") => ExtrasAction::Ignore,
        _ => ExtrasAction::Raise,
    };
    Ok(WriterState {
        file,
        dialect,
        fieldnames: value::instance_attr(writer, WRITER_FIELDNAMES),
        restval: value::instance_attr(writer, WRITER_RESTVAL).unwrap_or(NONE),
        extrasaction,
    })
}

/// The `(dialect, **fmtparams)` pair returned by [`csv_writer_dialect_args`].
type CsvWriterDialectArgs = (Option<i64>, Vec<(String, i64)>);

/// Splits the `dialect` slot and the `**fmtparams` of a writer call.
///
/// The compiler pads omitted keyword slots with `None`, so a `None` dialect
/// slot means "not supplied" and leaves the default in place.
fn csv_writer_dialect_args(
    positional: Option<i64>,
    keywords: &[(String, i64)],
    function: &str,
) -> Result<CsvWriterDialectArgs, i64> {
    let mut dialect = positional.filter(|item| *item != NONE);
    let mut fmtparams = Vec::new();
    for (name, item) in keywords {
        if name == "dialect" {
            if dialect.is_some() {
                return Err(csv_type_error(format!(
                    "{function}() got multiple values for argument 'dialect'"
                )));
            }
            dialect = Some(*item);
        } else {
            fmtparams.push((name.clone(), *item));
        }
    }
    Ok((dialect, fmtparams))
}

/// Resolves the base dialect plus the format parameters of a writer call.
fn csv_resolve_writer_dialect(
    dialect: Option<i64>,
    fmtparams: &[(String, i64)],
) -> Result<CsvDialect, i64> {
    let mut resolved = match dialect {
        Some(target) => csv_dialect_from(target)?,
        None => CsvDialect::excel(),
    };
    for (name, item) in fmtparams {
        csv_apply_fmtparam(&mut resolved, name, *item)?;
    }
    Ok(resolved)
}

/// `csv.writer(file, dialect='excel', **fmtparams)`.
fn csv_writer_with(
    file: i64,
    dialect: Option<i64>,
    fmtparams: &[(String, i64)],
    function: &str,
) -> i64 {
    if !csv_writer_target(file) {
        return csv_type_error(format!(
            "{function}() argument 1 must be a file object, not {}",
            value::type_name(file)
        ));
    }
    let dialect = match csv_resolve_writer_dialect(dialect, fmtparams) {
        Ok(dialect) => dialect,
        Err(error) => return error,
    };
    csv_writer_instance(CsvWriterOptions {
        file,
        dialect,
        fieldnames: None,
        restval: NONE,
        extrasaction: ExtrasAction::Raise,
    })
}

/// `csv.DictWriter(f, fieldnames, restval='', extrasaction='raise',
/// dialect='excel', **kwds)`.
fn csv_dict_writer_with(
    file: i64,
    fieldnames: i64,
    restval: i64,
    extrasaction: i64,
    dialect: Option<i64>,
    fmtparams: &[(String, i64)],
) -> i64 {
    if !csv_writer_target(file) {
        return csv_type_error(format!(
            "csv.DictWriter() argument 1 must be a file object, not {}",
            value::type_name(file)
        ));
    }
    // The names stay the object the caller passed (CPython's
    // `self.fieldnames = fieldnames`), but every entry must be a string.
    let Some(names) = value::as_list(fieldnames).or_else(|| value::as_tuple(fieldnames)) else {
        return csv_type_error(format!(
            "fieldnames must be a list or tuple, not {}",
            value::type_name(fieldnames)
        ));
    };
    for &name in names {
        if value::as_str(name).is_none() {
            return csv_type_error(format!(
                "fieldnames must be strings, not {}",
                value::type_name(name)
            ));
        }
    }
    let extrasaction = match csv_extrasaction(extrasaction) {
        Ok(extrasaction) => extrasaction,
        Err(error) => return error,
    };
    let dialect = match csv_resolve_writer_dialect(dialect, fmtparams) {
        Ok(dialect) => dialect,
        Err(error) => return error,
    };
    csv_writer_instance(CsvWriterOptions {
        file,
        dialect,
        fieldnames: Some(fieldnames),
        restval,
        extrasaction,
    })
}

/// `extrasaction` is one of `raise`/`ignore`, compared case-insensitively.
fn csv_extrasaction(item: i64) -> Result<ExtrasAction, i64> {
    if item == NONE {
        return Ok(ExtrasAction::Raise);
    }
    let Some(text) = value::as_str(item) else {
        return Err(csv_type_error(format!(
            "extrasaction must be a string, not {}",
            value::type_name(item)
        )));
    };
    match text.to_ascii_lowercase().as_str() {
        "raise" => Ok(ExtrasAction::Raise),
        "ignore" => Ok(ExtrasAction::Ignore),
        lowered => Err(exc::raise_with_message(
            VALUE_ERROR,
            &format!("extrasaction ({lowered}) must be 'raise' or 'ignore'"),
        )),
    }
}

/// One field of a writer record: the text CPython would write plus the type
/// facts the quoting mode reads.
struct CsvField {
    text: String,
    /// The value was `None` (written as an empty field).
    none: bool,
    /// The value is a number, which `QUOTE_NONNUMERIC` leaves unquoted.
    number: bool,
    /// The value is a `str`, which `QUOTE_STRINGS` quotes.
    string: bool,
}

/// Converts one field value, matching CPython's `str()` conversion and its
/// `None` -> empty-field rule.
fn csv_field(item: i64) -> CsvField {
    if item == NONE {
        return CsvField {
            text: String::new(),
            none: true,
            number: false,
            string: false,
        };
    }
    CsvField {
        text: value::to_string(item),
        none: false,
        number: value::as_integer(item).is_some() || value::as_float(item).is_some(),
        string: value::as_str(item).is_some(),
    }
}

/// `writer.writerow(row)`: one record of field values.
fn csv_writerow(writer: i64, row: i64) -> i64 {
    let state = match csv_writer_state(writer) {
        Ok(state) => state,
        Err(error) => return error,
    };
    let fields = match state.fieldnames {
        Some(names) => csv_dict_fields(&state, names, row),
        None => csv_row_fields(row),
    };
    let fields = match fields {
        Ok(fields) => fields,
        Err(error) => return error,
    };
    csv_write_record(state.file, &state.dialect, &fields)
}

/// `writer.writerows(rows)`: every record of the iterable.
fn csv_writerows(writer: i64, rows: i64) -> i64 {
    let Some(items) = value::as_list(rows).or_else(|| value::as_tuple(rows)) else {
        return csv_type_error(format!(
            "writerows() argument must be a list or tuple, not {}",
            value::type_name(rows)
        ));
    };
    // The rows stay reachable from the collector while the copied list is on
    // the Rust side only.
    let rows: Vec<i64> = items.to_vec();
    let roots = heap::root_values(&rows);
    for row in rows {
        csv_writerow(writer, row);
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
    }
    heap::release_roots(roots);
    NONE
}

/// `DictWriter.writeheader()`: the field names as one record.
fn csv_writeheader(writer: i64) -> i64 {
    let state = match csv_writer_state(writer) {
        Ok(state) => state,
        Err(error) => return error,
    };
    let Some(names) = state.fieldnames else {
        return csv_type_error(
            "writeheader() is only available on a csv.DictWriter".to_string(),
        );
    };
    let Some(names) = value::as_list(names).or_else(|| value::as_tuple(names)) else {
        return csv_type_error(format!(
            "fieldnames must be a list or tuple, not {}",
            value::type_name(names)
        ));
    };
    let mut fields = Vec::with_capacity(names.len());
    for &name in names {
        if value::as_str(name).is_none() {
            return csv_type_error(format!(
                "fieldnames must be strings, not {}",
                value::type_name(name)
            ));
        }
        fields.push(csv_field(name));
    }
    csv_write_record(state.file, &state.dialect, &fields)
}

/// Materialises one plain writer row.
///
/// Lists and tuples are the common case; a string iterates as one-character
/// fields, like CPython's generic iterable handling.
fn csv_row_fields(row: i64) -> Result<Vec<CsvField>, i64> {
    if let Some(items) = value::as_list(row).or_else(|| value::as_tuple(row)) {
        let fields: Vec<CsvField> = items.iter().map(|&item| csv_field(item)).collect();
        if exc::pending() {
            // `str(field)` raised (a broken `__str__` propagates unchanged).
            return Err(NONE);
        }
        return Ok(fields);
    }
    if let Some(text) = value::as_str(row) {
        return Ok(text
            .chars()
            .map(|ch| CsvField {
                text: ch.to_string(),
                none: false,
                number: false,
                string: true,
            })
            .collect());
    }
    Err(csv_error(&format!(
        "iterable expected, not {}",
        value::type_name(row)
    )))
}

/// Materialises one `DictWriter` row in field-name order. Missing keys use
/// `restval`; keys outside the field names raise unless the writer ignores
/// extras.
fn csv_dict_fields(state: &WriterState, names: i64, row: i64) -> Result<Vec<CsvField>, i64> {
    let Some(pairs) = value::as_dict(row) else {
        return Err(csv_type_error(format!(
            "writerow() argument must be a dict, not {}",
            value::type_name(row)
        )));
    };
    let Some(names) = value::as_list(names).or_else(|| value::as_tuple(names)) else {
        return Err(csv_type_error(format!(
            "fieldnames must be a list or tuple, not {}",
            value::type_name(names)
        )));
    };
    let mut ordered: Vec<&str> = Vec::with_capacity(names.len());
    for &name in names {
        let Some(text) = value::as_str(name) else {
            return Err(csv_type_error(format!(
                "fieldnames must be strings, not {}",
                value::type_name(name)
            )));
        };
        ordered.push(text);
    }
    if state.extrasaction == ExtrasAction::Raise {
        let has_extras = pairs.iter().any(|&(key, _)| {
            !value::as_str(key)
                .map(|key| ordered.contains(&key))
                .unwrap_or(false)
        });
        if has_extras {
            return Err(csv_value_error("dict contains fields not in fieldnames"));
        }
    }
    let mut fields = Vec::with_capacity(ordered.len());
    for name in ordered {
        let selected = pairs
            .iter()
            .find(|&&(key, _)| value::as_str(key) == Some(name))
            .map(|&(_, item)| item)
            .unwrap_or(state.restval);
        fields.push(csv_field(selected));
    }
    if exc::pending() {
        return Err(NONE);
    }
    Ok(fields)
}

/// Appends one serialised record to the writer's target and returns `None`.
fn csv_write_record(file: i64, dialect: &CsvDialect, fields: &[CsvField]) -> i64 {
    let mut text = String::new();
    // A record whose only field is empty must be quoted, otherwise the reader
    // cannot tell it from a blank line (CPython's single-empty-field rule).
    let single_empty = fields.len() == 1;
    for (position, field) in fields.iter().enumerate() {
        if position > 0 {
            text.push(dialect.delimiter);
        }
        // `skipinitialspace` drops a leading space after a delimiter, so an
        // empty field between two delimiters has to be quoted as well.
        let must_quote = (single_empty && field.text.is_empty())
            || (dialect.skipinitialspace && field.text.is_empty());
        match csv_format_field(dialect, field, must_quote) {
            Ok(rendered) => text.push_str(&rendered),
            Err(message) => return csv_error(message),
        }
    }
    text.push_str(&dialect.lineterminator);
    csv_write_text(file, &text)
}

/// Writes one serialised record to the writer's target.
///
/// A native file object is written directly; anything else is written through
/// its `write` method, which is the only thing CPython's writer uses (so
/// `io.StringIO` and user sinks work).
fn csv_write_text(file: i64, text: &str) -> i64 {
    if let Some(state) = value::as_file(file) {
        return match state.write(text) {
            Ok(_) => NONE,
            Err(error) => value::raise_file_error(error),
        };
    }
    let method = crate::methods::getattr(file, b"write".as_ptr(), 5);
    if exc::pending() {
        return NONE;
    }
    let text = value::str_alloc(text.to_string());
    let roots = heap::root_values(&[method, text]);
    crate::builtins::call(method, 1, &text as *const i64);
    heap::release_roots(roots);
    NONE
}

/// Whether `target` can receive CSV output: a native file object or an object
/// exposing a `write` method, like CPython's `csv.writer`.
fn csv_writer_target(target: i64) -> bool {
    if value::as_file(target).is_some() {
        return true;
    }
    // The probe is only a shape check: a `write` that raises still reports its
    // own error when the record is written.
    crate::methods::getattr(target, b"write".as_ptr(), 5);
    if exc::pending() {
        exc::clear();
        return false;
    }
    true
}

/// Renders one field with the dialect's quoting rules.
///
/// `must_quote` marks a field the reader could not tell apart from its
/// surroundings; when the quoting mode cannot quote that kind of field the
/// record is impossible to read back, which is CPython's `csv.Error`.
fn csv_format_field(
    dialect: &CsvDialect,
    field: &CsvField,
    must_quote: bool,
) -> Result<String, &'static str> {
    // Quoting is the reader's only signal for a delimiter, the quote
    // character (when it doubles), a record break — and, under
    // `QUOTE_MINIMAL`, nothing else. The escape character is escaped instead.
    let quoted_by_mode = match dialect.quoting {
        CSV_QUOTE_ALL => true,
        CSV_QUOTE_NONE => false,
        CSV_QUOTE_NONNUMERIC => !field.number,
        CSV_QUOTE_STRINGS => field.string,
        CSV_QUOTE_NOTNULL => !field.none,
        // `QUOTE_MINIMAL` (and any unknown value): quote only what a reader
        // would otherwise misread.
        _ => field.text.chars().any(|ch| {
            ch == dialect.delimiter
                || ch == '\r'
                || ch == '\n'
                || (dialect.doublequote && Some(ch) == dialect.quotechar)
        }),
    };
    // Whether the mode can quote this kind of field at all: `QUOTE_NONE`
    // never quotes, and the type-based modes quote only their own kinds.
    let quotable = match dialect.quoting {
        CSV_QUOTE_NONE => false,
        CSV_QUOTE_STRINGS => field.string,
        CSV_QUOTE_NOTNULL => !field.none,
        _ => true,
    };
    if must_quote && !quotable {
        return Err("single empty field record must be quoted");
    }
    if quoted_by_mode || must_quote {
        let Some(quotechar) = dialect.quotechar else {
            return Err("need to escape, but no escapechar set");
        };
        let mut rendered = String::with_capacity(field.text.len() + 2);
        rendered.push(quotechar);
        for ch in field.text.chars() {
            if Some(ch) == dialect.escapechar {
                // The escape character escapes itself inside a quoted field.
                rendered.push(ch);
                rendered.push(ch);
            } else if ch == quotechar {
                if dialect.doublequote {
                    rendered.push(ch);
                    rendered.push(ch);
                } else if let Some(escape) = dialect.escapechar {
                    rendered.push(escape);
                    rendered.push(ch);
                } else {
                    return Err("need to escape, but no escapechar set");
                }
            } else {
                rendered.push(ch);
            }
        }
        rendered.push(quotechar);
        return Ok(rendered);
    }
    // Unquoted: a character the reader would misread is escape-prefixed (the
    // escape character itself doubles).
    let mut rendered = String::with_capacity(field.text.len());
    for ch in field.text.chars() {
        let special = ch == dialect.delimiter
            || Some(ch) == dialect.quotechar
            || ch == '\r'
            || ch == '\n'
            || Some(ch) == dialect.escapechar;
        if special {
            let Some(escape) = dialect.escapechar else {
                return Err("need to escape, but no escapechar set");
            };
            rendered.push(escape);
        }
        rendered.push(ch);
    }
    Ok(rendered)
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
        "excel" if module == "csv" => Some(csv_builtin_dialect_class("excel")),
        "excel_tab" if module == "csv" => Some(csv_builtin_dialect_class("excel_tab")),
        "unix_dialect" if module == "csv" => Some(csv_builtin_dialect_class("unix_dialect")),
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
        "excel" if module == "csv" => Some(csv_builtin_dialect_class("excel")),
        "excel_tab" if module == "csv" => Some(csv_builtin_dialect_class("excel_tab")),
        "unix_dialect" if module == "csv" => Some(csv_builtin_dialect_class("unix_dialect")),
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
