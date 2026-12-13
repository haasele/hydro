//! `csv` supplemental call specs.
//!
//! `csv.Sniffer.sniff(sample, delimiters=None)` is the class method value
//! installed on the cached `Sniffer` class; `csv_call` dispatches it. The
//! receiver is the first argument, like every native class method.
//!
//! The same holds for the `csv.writer`/`csv.DictWriter` methods: they are
//! native function values installed on the cached writer classes, so their
//! specs name the receiver (`self`) first and `csv_call` receives it as the
//! first argument.

use hydro_ir::stdlib;

use super::*;

/// The names the central spec table does not declare.
pub(crate) static SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    (
        "Sniffer.sniff",
        native_dynamic_member("Sniffer.sniff", 2, 3, &["self", "sample", "delimiters"]),
    ),
    (
        "Sniffer.has_header",
        native_keyword_member("Sniffer.has_header", 2, 2, &["self", "sample"]),
    ),
    // `writer.writerow(row)` / `DictWriter.writerow(rowdict)`.
    (
        "writer.writerow",
        native_keyword_member("writer.writerow", 2, 2, &["self", "row"]),
    ),
    (
        "writer.writerows",
        native_keyword_member("writer.writerows", 2, 2, &["self", "rows"]),
    ),
    // `DictWriter.writeheader()`; a plain `writer` has no such method.
    (
        "writer.writeheader",
        native_keyword_member("writer.writeheader", 1, 1, &["self"]),
    ),
    // `str(csv.writer(...))` keeps the accelerator's rendering.
    (
        "writer.__str__",
        native_keyword_member("writer.__str__", 1, 1, &["self"]),
    ),
];

/// Resolves a supplemental entry by its module-prefixed suffix.
pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}
