//! `pwd`: the Unix user account database.
//!
//! `getpwnam`, `getpwuid` and `getpwall` read the real password database
//! through libc. The returned entries are `struct_passwd` struct sequence
//! records carrying CPython's fields (`pw_name`, `pw_passwd`, `pw_uid`,
//! `pw_gid`, `pw_gecos`, `pw_dir`, `pw_shell`) as named attributes and the
//! same values as the record's tuple payload, so `len()`, indexing, iteration
//! and tuple equality all work. `struct_passwd(sequence)` builds one from a
//! 7-item sequence exactly like CPython's struct sequence constructor.
//!
//! `getpwnam`/`getpwuid` go through the reentrant `*_r` entry points so a
//! concurrent lookup on another runtime thread cannot overwrite the entry
//! being converted. `getpwall` enumerates the non-reentrant iterator under
//! process-wide lock and copies every entry immediately.
//!
//! Errors follow CPython: a missing account or an out-of-range uid is a
//! `KeyError`, a wrong argument type a `TypeError` and a lookup failure an
//! `OSError`. No user input can panic.

use super::ModuleDef;

use std::ffi::CStr;
use std::sync::{Mutex, MutexGuard};

use crate::exc::{self, ATTRIBUTE_ERROR, KEY_ERROR, OS_ERROR, TYPE_ERROR, VALUE_ERROR};
use crate::heap;
use crate::value;

/// Field names of `pwd.struct_passwd`, in sequence order.
const PASSWD_FIELDS: [&str; 7] = [
    "pw_name",
    "pw_passwd",
    "pw_uid",
    "pw_gid",
    "pw_gecos",
    "pw_dir",
    "pw_shell",
];

/// Initial `struct passwd` scratch buffer. The `*_r` calls report `ERANGE`
/// when it is too small; the lookup then grows it up to [`MAX_BUFFER`].
const INITIAL_BUFFER: usize = 1024;

/// Largest passwd/group scratch buffer a lookup will allocate.
const MAX_BUFFER: usize = 1 << 20;

/// Serialises `getpwent` enumeration, which walks process-global static state.
static ENUM_LOCK: Mutex<()> = Mutex::new(());

fn enum_lock() -> MutexGuard<'static, ()> {
    ENUM_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn type_error(message: &str) -> i64 {
    exc::raise_with_message(TYPE_ERROR, message)
}

/// Encodes an integer, keeping the value exact even past the tagged range.
fn int_value(number: i64) -> i64 {
    value::encode_int(number).unwrap_or_else(|| value::bigint_new(number.into()))
}

/// Copies a NUL-terminated C string into a Python `str`.
///
/// A null field (possible on some systems for accounts without a shell or
/// directory) becomes the empty string; undecodable bytes are replaced
/// instead of raising.
fn cstr_value(pointer: *const libc::c_char) -> i64 {
    if pointer.is_null() {
        return value::str_alloc(String::new());
    }
    // SAFETY: the field is either null (checked above) or a valid
    // NUL-terminated string owned by the passwd entry, read immediately.
    let bytes = unsafe { CStr::from_ptr(pointer) }.to_bytes();
    value::str_from_bytes(bytes)
}

/// Stores one structseq field on a record instance, keeping the value alive
/// across the mutation so a collection cannot free it.
fn set_field(record: i64, name: &str, field_value: i64) {
    let roots = heap::root_values(&[field_value]);
    value::instance_setattr(record, name.to_string(), field_value);
    heap::release_roots(roots);
}

/// The cached `struct_passwd` class.
///
/// A structseq record is an instance of this class whose *container payload*
/// is the tuple of fields: `len()` and indexing therefore read the payload
/// while the named attributes read the instance attributes, exactly like
/// CPython's struct sequence type. The class is cached so `type(entry)` keeps
/// its identity across lookups.
fn record_class() -> i64 {
    const KEY: &str = "pwd.struct_passwd.class";
    if let Some(class) = crate::core::globals::registry_get(KEY) {
        return class;
    }
    let class = value::class_new("struct_passwd".to_string(), value::NONE, Vec::new());
    crate::core::globals::registry_set(KEY, class);
    class
}

/// Builds a `struct_passwd` record from its seven field values.
fn passwd_record(fields: Vec<i64>) -> i64 {
    let class = record_class();
    let roots = heap::root_values(&fields);
    let payload = value::tuple_new(fields.clone());
    let payload_roots = heap::root_values(&[payload]);
    let record = value::instance_new(class);
    let record_roots = heap::root_values(&[record]);
    for (name, item) in PASSWD_FIELDS.iter().zip(fields.iter()) {
        set_field(record, name, *item);
    }
    value::instance_set_container_payload(record, payload);
    heap::release_roots(record_roots);
    heap::release_roots(payload_roots);
    heap::release_roots(roots);
    record
}

/// Pushes `item` onto a rooted list, keeping it alive across the mutation.
fn push_item(list: i64, item: i64) {
    let roots = heap::root_values(&[item]);
    if let Some(mut items) = value::list_items_mut(list) {
        items.push(item);
    }
    heap::write_barrier_edge(list, item);
    heap::release_roots(roots);
}

/// Converts a raw `struct passwd` into a `struct_passwd` structseq record.
fn passwd_namespace(entry: &libc::passwd) -> i64 {
    passwd_record(vec![
        cstr_value(entry.pw_name),
        cstr_value(entry.pw_passwd),
        int_value(i64::from(entry.pw_uid)),
        int_value(i64::from(entry.pw_gid)),
        cstr_value(entry.pw_gecos),
        cstr_value(entry.pw_dir),
        cstr_value(entry.pw_shell),
    ])
}

/// Calls a reentrant passwd lookup, retrying with a larger buffer on
/// `ERANGE`.
///
/// `Ok(Some(entry))` is a match, `Ok(None)` a missing account and `Err(errno)`
/// a lookup failure.
fn lookup_passwd(
    mut lookup: impl FnMut(
        *mut libc::passwd,
        *mut libc::c_char,
        usize,
        *mut *mut libc::passwd,
    ) -> libc::c_int,
) -> Result<Option<i64>, i32> {
    let mut size = INITIAL_BUFFER;
    loop {
        let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
        let mut buffer = vec![0 as libc::c_char; size];
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        let code = lookup(&mut entry, buffer.as_mut_ptr(), buffer.len(), &mut result);
        if code == libc::ERANGE && size < MAX_BUFFER {
            size = (size * 4).min(MAX_BUFFER);
            continue;
        }
        if code != 0 {
            return Err(code);
        }
        if result.is_null() {
            return Ok(None);
        }
        return Ok(Some(passwd_namespace(&entry)));
    }
}

/// Raises `OSError` for an errno returned by a reentrant lookup.
fn raise_errno(function: &str, code: i32) -> i64 {
    let error = std::io::Error::from_raw_os_error(code);
    let text = error.to_string();
    let detail = text.split(" (os error").next().unwrap_or(text.as_str());
    exc::raise_with_message(OS_ERROR, &format!("{function}: [Errno {code}] {detail}"))
}

/// Raises CPython's `KeyError` for a missing account, rendering the argument
/// the way `str(KeyError(...))` does.
fn raise_missing(message: String) -> i64 {
    exc::raise_with_message(KEY_ERROR, &value::repr(value::str_alloc(message)))
}

/// `pwd.getpwnam(name)`: the account called `name`.
fn getpwnam(args: &[i64]) -> i64 {
    if args.len() > 1 {
        return type_error(&format!(
            "getpwnam() takes exactly 1 argument ({} given)",
            args.len()
        ));
    }
    let Some(&name_value) = args.first() else {
        return type_error("getpwnam() missing required argument 'name' (pos 1)");
    };
    let Some(name) = value::as_str(name_value) else {
        return type_error(&format!(
            "getpwnam() argument must be str, not {}",
            value::type_name(name_value)
        ));
    };
    // The name is encoded with the filesystem encoding before the libc call,
    // so a lone surrogate cannot be represented and CPython raises
    // `UnicodeEncodeError` rather than looking up a mangled name.
    if value::as_str_codes(name_value)
        .is_some_and(|codes| codes.iter().any(|code| (0xD800..=0xDFFF).contains(code)))
    {
        return exc::raise_with_message(
            exc::UNICODE_ENCODE_ERROR,
            "surrogates not allowed",
        );
    }
    let name = match std::ffi::CString::new(name) {
        Ok(name) => name,
        Err(_) => return exc::raise_with_message(VALUE_ERROR, "embedded null character"),
    };
    let result = lookup_passwd(|entry, buffer, len, result| unsafe {
        libc::getpwnam_r(name.as_ptr(), entry, buffer, len, result)
    });
    match result {
        Ok(Some(entry)) => entry,
        Ok(None) => raise_missing(format!(
            "getpwnam(): name not found: {}",
            value::repr(name_value)
        )),
        Err(code) => raise_errno("getpwnam", code),
    }
}

/// `pwd.getpwuid(uid)`: the account with numeric uid `uid`.
fn getpwuid(args: &[i64]) -> i64 {
    if args.len() > 1 {
        return type_error(&format!(
            "getpwuid() takes exactly 1 argument ({} given)",
            args.len()
        ));
    }
    let Some(&uid_value) = args.first() else {
        return type_error("getpwuid() missing required argument 'uid' (pos 1)");
    };
    let Some(uid) = value::as_integer(uid_value) else {
        // A promoted BigInt is still an `int`; CPython reports it as an
        // account that cannot exist (`KeyError`), not a type error.
        if value::is_bigint(uid_value) {
            return raise_missing(format!(
                "getpwuid(): uid not found: {}",
                value::to_string(uid_value)
            ));
        }
        return type_error(&format!(
            "getpwuid() argument must be int, not {}",
            value::type_name(uid_value)
        ));
    };
    // CPython 3.14 treats an integer outside `uid_t` as a lookup that cannot
    // match any account, reporting `KeyError` just like a missing uid.
    let uid = match libc::uid_t::try_from(uid) {
        Ok(uid) => uid,
        Err(_) => return raise_missing(format!("getpwuid(): uid not found: {uid}")),
    };
    let result = lookup_passwd(|entry, buffer, len, result| unsafe {
        libc::getpwuid_r(uid, entry, buffer, len, result)
    });
    match result {
        Ok(Some(entry)) => entry,
        Ok(None) => raise_missing(format!("getpwuid(): uid not found: {uid}")),
        Err(code) => raise_errno("getpwuid", code),
    }
}

/// `pwd.getpwall()`: every account in database order.
fn getpwall(args: &[i64]) -> i64 {
    if !args.is_empty() {
        return type_error(&format!(
            "getpwall() takes no arguments ({} given)",
            args.len()
        ));
    }
    let _guard = enum_lock();
    let list = value::list_new(Vec::new());
    let roots = heap::root_values(&[list]);
    // SAFETY: `setpwent`/`getpwent`/`endpwent` walk libc's static enumeration
    // state; `ENUM_LOCK` keeps concurrent runtime calls from interleaving and
    // every entry is copied before the next call.
    unsafe {
        libc::setpwent();
        loop {
            let entry = libc::getpwent();
            if entry.is_null() {
                break;
            }
            let item = passwd_namespace(&*entry);
            push_item(list, item);
        }
        libc::endpwent();
    }
    heap::release_roots(roots);
    list
}

/// `pwd.struct_passwd(sequence)`: builds the 7-field record explicitly.
fn struct_passwd(args: &[i64]) -> i64 {
    if args.len() > 1 {
        return type_error(&format!(
            "struct_passwd() takes exactly 1 argument ({} given)",
            args.len()
        ));
    }
    let Some(&sequence) = args.first() else {
        return type_error("struct_passwd() missing required argument 'sequence' (pos 1)");
    };
    let items: Vec<i64> = if let Some(items) = value::as_tuple(sequence) {
        items.to_vec()
    } else if let Some(items) = value::as_list(sequence) {
        items.to_vec()
    } else {
        return type_error(&format!(
            "struct_passwd() argument must be a sequence, not {}",
            value::type_name(sequence)
        ));
    };
    if items.len() != PASSWD_FIELDS.len() {
        return type_error(&format!(
            "struct_passwd() takes a 7-sequence ({}-sequence given)",
            items.len()
        ));
    }
    passwd_record(items)
}

pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    match function {
        "struct_passwd" => struct_passwd(args),
        "getpwnam" => getpwnam(args),
        "getpwuid" => getpwuid(args),
        "getpwall" => getpwall(args),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'pwd' has no attribute '{function}'"),
        ),
    }
}

/// `pwd` defines no module-level integer constants; `struct_passwd` is the
/// only module attribute that is not a function.
pub(crate) fn constant(_name: &str) -> Option<i64> {
    None
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(call),
    constant: Some(constant),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;
