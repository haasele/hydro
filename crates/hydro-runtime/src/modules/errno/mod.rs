//! `errno`: platform error constants, the `errorcode` reverse map and the
//! module attribute dictionary.
//!
//! The constant table is the Linux (asm-generic) numbering used by the
//! compatibility corpus. `errorcode` keeps the spelling CPython's
//! `_errno` produces when several names share a value (`EDEADLOCK` for 35,
//! `EAGAIN` for 11, `ENOTSUP` for 95); see [`ERRORCODE_ALIAS`].

use std::collections::HashSet;

use super::ModuleDef;
use crate::container;
use crate::exc::{self, ATTRIBUTE_ERROR};
use crate::value::{self, NONE};

/// `ECONNRESET`/`EINPROGRESS` track the host platform through libc on Unix;
/// the rest of the table is the Linux (asm-generic) numbering.
#[cfg(unix)]
const ECONNRESET_CODE: i32 = libc::ECONNRESET;
#[cfg(not(unix))]
const ECONNRESET_CODE: i32 = 104;

#[cfg(unix)]
const EINPROGRESS_CODE: i32 = libc::EINPROGRESS;
#[cfg(not(unix))]
const EINPROGRESS_CODE: i32 = 115;

/// `(name, value)` pairs in the order used by `errorcode` and `__dict__`.
const TABLE: &[(&str, i32)] = &[
    ("E2BIG", 7),
    ("EACCES", 13),
    ("EADDRINUSE", 98),
    ("EADDRNOTAVAIL", 99),
    ("EADV", 68),
    ("EAFNOSUPPORT", 97),
    ("EAGAIN", 11),
    ("EALREADY", 114),
    ("EBADE", 52),
    ("EBADF", 9),
    ("EBADFD", 77),
    ("EBADMSG", 74),
    ("EBADR", 53),
    ("EBADRQC", 56),
    ("EBADSLT", 57),
    ("EBFONT", 59),
    ("EBUSY", 16),
    ("ECANCELED", 125),
    ("ECHILD", 10),
    ("ECHRNG", 44),
    ("ECOMM", 70),
    ("ECONNABORTED", 103),
    ("ECONNREFUSED", 111),
    ("ECONNRESET", ECONNRESET_CODE),
    ("EDEADLK", 35),
    ("EDEADLOCK", 35),
    ("EDESTADDRREQ", 89),
    ("EDOM", 33),
    ("EDOTDOT", 73),
    ("EDQUOT", 122),
    ("EEXIST", 17),
    ("EFAULT", 14),
    ("EFBIG", 27),
    ("EFTYPE", 134),
    ("EHOSTDOWN", 112),
    ("EHOSTUNREACH", 113),
    ("EHWPOISON", 133),
    ("EIDRM", 43),
    ("EILSEQ", 84),
    ("EINPROGRESS", EINPROGRESS_CODE),
    ("EINTR", 4),
    ("EINVAL", 22),
    ("EIO", 5),
    ("EISCONN", 106),
    ("EISDIR", 21),
    ("EISNAM", 120),
    ("EKEYEXPIRED", 127),
    ("EKEYREJECTED", 129),
    ("EKEYREVOKED", 128),
    ("EL2HLT", 51),
    ("EL2NSYNC", 45),
    ("EL3HLT", 46),
    ("EL3RST", 47),
    ("ELIBACC", 79),
    ("ELIBBAD", 80),
    ("ELIBEXEC", 83),
    ("ELIBMAX", 82),
    ("ELIBSCN", 81),
    ("ELNRNG", 48),
    ("ELOOP", 40),
    ("EMEDIUMTYPE", 124),
    ("EMFILE", 24),
    ("EMLINK", 31),
    ("EMSGSIZE", 90),
    ("EMULTIHOP", 72),
    ("ENAMETOOLONG", 36),
    ("ENAVAIL", 119),
    ("ENETDOWN", 100),
    ("ENETRESET", 102),
    ("ENETUNREACH", 101),
    ("ENFILE", 23),
    ("ENOANO", 55),
    ("ENOBUFS", 105),
    ("ENOCSI", 50),
    ("ENODATA", 61),
    ("ENODEV", 19),
    ("ENOENT", 2),
    ("ENOEXEC", 8),
    ("ENOKEY", 126),
    ("ENOLCK", 37),
    ("ENOLINK", 67),
    ("ENOMEDIUM", 123),
    ("ENOMEM", 12),
    ("ENOMSG", 42),
    ("ENONET", 64),
    ("ENOPKG", 65),
    ("ENOPROTOOPT", 92),
    ("ENOSPC", 28),
    ("ENOSR", 63),
    ("ENOSTR", 60),
    ("ENOSYS", 38),
    ("ENOTBLK", 15),
    ("ENOTCONN", 107),
    ("ENOTDIR", 20),
    ("ENOTEMPTY", 39),
    ("ENOTNAM", 118),
    ("ENOTRECOVERABLE", 131),
    ("ENOTSOCK", 88),
    ("ENOTSUP", 95),
    ("ENOTTY", 25),
    ("ENOTUNIQ", 76),
    ("ENXIO", 6),
    ("EOPNOTSUPP", 95),
    ("EOVERFLOW", 75),
    ("EOWNERDEAD", 130),
    ("EPERM", 1),
    ("EPFNOSUPPORT", 96),
    ("EPIPE", 32),
    ("EPROTO", 71),
    ("EPROTONOSUPPORT", 93),
    ("EPROTOTYPE", 91),
    ("ERANGE", 34),
    ("EREMCHG", 78),
    ("EREMOTE", 66),
    ("EREMOTEIO", 121),
    ("ERESTART", 85),
    ("ERFKILL", 132),
    ("EROFS", 30),
    ("ESHUTDOWN", 108),
    ("ESOCKTNOSUPPORT", 94),
    ("ESPIPE", 29),
    ("ESRCH", 3),
    ("ESRMNT", 69),
    ("ESTALE", 116),
    ("ESTRPIPE", 86),
    ("ETIME", 62),
    ("ETIMEDOUT", 110),
    ("ETOOMANYREFS", 109),
    ("ETXTBSY", 26),
    ("EUCLEAN", 117),
    ("EUNATCH", 49),
    ("EUSERS", 87),
    ("EWOULDBLOCK", 11),
    ("EXDEV", 18),
    ("EXFULL", 54),
];

/// `module 'errno' has no attribute '<name>'`.
fn attribute_error(name: &str) -> i64 {
    exc::raise_with_message(
        ATTRIBUTE_ERROR,
        &format!("module 'errno' has no attribute '{name}'"),
    )
}

/// Tagged integer for a table value.
fn int_value(raw: i32) -> i64 {
    value::encode_int(i64::from(raw)).unwrap_or(NONE)
}

fn constant(name: &str) -> Option<i32> {
    TABLE
        .iter()
        .find(|(existing, _)| *existing == name)
        .map(|(_, raw)| *raw)
}

/// Tagged value of a table constant, for module-attribute wiring.
pub(crate) fn constant_value(name: &str) -> Option<i64> {
    constant(name).map(int_value)
}

/// The name `errno.errorcode` reports for each value shared by several
/// constants.
///
/// CPython's `_errno` inserts every name into `errorcode` in the order of
/// `Modules/errnomodule.c`, so a later alias replaces an earlier one. On Linux
/// the only shared values are 11 (`EWOULDBLOCK` then `EAGAIN`), 35 (`EDEADLK`
/// then `EDEADLOCK`) and 95 (`EOPNOTSUPP` then `ENOTSUP`); the resulting
/// winners are the entries below. This table is alphabetical, so the
/// preference has to be stated explicitly.
const ERRORCODE_ALIAS: &[(i32, &str)] = &[(11, "EAGAIN"), (35, "EDEADLOCK"), (95, "ENOTSUP")];

/// The `errorcode` spelling for a table row: the alias preferred by CPython
/// when several names share a value, otherwise the row's own name.
fn errorcode_name(name: &'static str, raw: i32) -> Option<&'static str> {
    match ERRORCODE_ALIAS.iter().find(|(value, _)| *value == raw) {
        Some((_, preferred)) if *preferred != name => None,
        _ => Some(name),
    }
}

/// `errno.errorcode`: value -> name with that value.
///
/// The dict is filled incrementally: it is the only owner of the strings
/// inserted earlier, so every allocation after the first must see it.
fn errorcode() -> i64 {
    let dict = value::dict_new(Vec::new());
    let mut seen = HashSet::new();
    for &(name, raw) in TABLE {
        let Some(name) = errorcode_name(name, raw) else {
            continue;
        };
        if seen.insert(raw) {
            container::dict_set(dict, int_value(raw), value::str_from_bytes(name.as_bytes()));
        }
    }
    dict
}

/// `errno.__dict__`: every constant plus `errorcode`, in table order.
fn module_dict() -> i64 {
    let dict = value::dict_new(Vec::new());
    for &(name, raw) in TABLE {
        container::dict_set(dict, value::str_from_bytes(name.as_bytes()), int_value(raw));
    }
    let codes = errorcode();
    container::dict_set(dict, value::str_from_bytes(b"errorcode"), codes);
    dict
}

/// Resolves `errno.<name>` (also the `getattr(errno, name)` path).
pub(crate) fn lookup(name: &str) -> i64 {
    match name {
        "errorcode" => errorcode(),
        "__dict__" => module_dict(),
        _ => match constant(name) {
            Some(raw) => int_value(raw),
            None => attribute_error(name),
        },
    }
}

/// Materialises `errno.<name>` for the shared dispatcher: constants resolve
/// directly, everything else goes through [`lookup`], which raises
/// `AttributeError` for unknown names.
fn attribute(name: &str) -> Option<i64> {
    if let Some(value) = constant_value(name) {
        return Some(value);
    }
    Some(lookup(name))
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    getattr: Some(attribute),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;
