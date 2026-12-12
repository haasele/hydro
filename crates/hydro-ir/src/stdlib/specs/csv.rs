//! `csv` stdlib module spec.

use super::super::prelude::*;

pub(crate) static CSV_FUNCTIONS: [FunctionSpec; 9] = [
        // `reader(file, dialect='excel', **fmtparams)`: the reader entry also
        // accepts `dialect` positionally and every dialect format parameter by
        // keyword, exactly like CPython's `_csv.reader`.
        kw_dynamic("reader", 1, 2, Type::Any, &["file", "dialect"]),
        // `writer(file, dialect='excel', **fmtparams)`: CPython's writer takes
        // the dialect positionally or by name and forwards every remaining
        // format parameter (including `lineterminator`) to the writer dialect.
        kw_dynamic("writer", 1, 2, Type::Any, &["file", "dialect"]),
        // `DictReader(f, fieldnames=None, restkey=None, restval=None,
        // dialect='excel', *args, **kwds)`: `dialect` and the format
        // parameters are keyword-only here.
        kw_dynamic("DictReader", 1, 1, Type::Any, &["file"]),
        // `DictWriter(f, fieldnames, restval='', extrasaction='raise',
        // dialect='excel', *args, **kwds)` forwards the format parameters to
        // the writer it wraps, so `lineterminator` works here too.
        kw_dynamic(
            "DictWriter",
            2,
            5,
            Type::Any,
            &["file", "fieldnames", "restval", "extrasaction", "dialect"],
        ),
        // The process-global dialect registry. `register_dialect` takes the
        // base dialect as its second positional/keyword argument and any
        // remaining `**fmtparams`.
        kw_dynamic("register_dialect", 1, 2, Type::None, &["name", "dialect"]),
        f("unregister_dialect", 1, 1, Type::None),
        // `get_dialect(name)`: a concrete `csv.Dialect`-like instance.
        f("get_dialect", 1, 1, Type::Any),
        f("list_dialects", 0, 0, Type::List),
        // `field_size_limit([new_limit])`: the old (or current) limit.
        f("field_size_limit", 0, 1, Type::Int),
];

pub(crate) static CSV_CONSTANTS: [ConstantSpec; 12] = [
        c("QUOTE_MINIMAL", Type::Int),
        c("QUOTE_ALL", Type::Int),
        c("QUOTE_NONNUMERIC", Type::Int),
        c("QUOTE_NONE", Type::Int),
        c("QUOTE_STRINGS", Type::Int),
        c("QUOTE_NOTNULL", Type::Int),
        // The real classes: `Dialect` is the base pandas subclasses,
        // `Sniffer` detects a dialect from a sample and `Error` is the
        // exception every csv failure raises.
        c("Dialect", Type::Any),
        c("Sniffer", Type::Any),
        c("Error", Type::Any),
        // The three built-in dialect classes the pure-Python wrapper defines as
        // subclasses of `Dialect`.
        c("excel", Type::Any),
        c("excel_tab", Type::Any),
        c("unix_dialect", Type::Any),
];

pub static CSV: ModuleSpec = ModuleSpec {
    name: "csv",
    functions: &CSV_FUNCTIONS,
    constants: &CSV_CONSTANTS,
};
