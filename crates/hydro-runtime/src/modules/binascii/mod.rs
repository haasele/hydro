//! `binascii`: conversions between binary data and ASCII encodings.
//!
//! The encodings follow CPython (3.14) `binascii`/`Modules/binascii.c`:
//! `hexlify` inserts an optional separator with right-anchored grouping for a
//! positive `bytes_per_sep` and left-anchored grouping for a negative value,
//! `unhexlify` rejects odd-length and non-hex input, and `a2b_base64` follows
//! the `strict_mode` state machine of the C module (including its padding
//! rules). `a2b_uu`/`b2a_uu` implement the same one-line uuencode format as
//! `binascii_a2b_uu_impl`/`binascii_b2a_uu_impl`, including the 45-byte line
//! limit and the historical backtick-for-zero switch. The legacy `adler32`
//! checksum, dropped from CPython 3.14, is kept
//! because `zlib.adler32` remains part of the compatibility target. The
//! module-level base64 helpers are shared with the `base64` module.
//!
//! All functions accept `bytes` only and no input can panic; every failure
//! reports a pending `ValueError`/`TypeError` and returns `None`.

use std::borrow::Cow;

use super::ModuleDef;
use super::*;
mod specs;
use specs::function_spec;

use crate::core::globals;
use crate::exc::{self, ATTRIBUTE_ERROR, EXCEPTION, TYPE_ERROR, VALUE_ERROR};
use crate::heap;
use crate::value::{self, NONE};

/// Lowercase hex digits used by `hexlify`/`b2a_hex`.
const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

/// The RFC 4648 standard base64 alphabet.
const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

const BASE64_PAD: u8 = b'=';

/// Base64 digit lookup table: values 0-63 are digits, `0xFE` is `=` padding
/// and `0xFF` marks any non-alphabet byte.
const fn base64_decode_table() -> [u8; 256] {
    let mut table = [0xFFu8; 256];
    let mut index = 0;
    while index < BASE64_ALPHABET.len() {
        table[BASE64_ALPHABET[index] as usize] = index as u8;
        index += 1;
    }
    table[BASE64_PAD as usize] = 0xFE;
    table
}

static BASE64_DECODE_TABLE: [u8; 256] = base64_decode_table();

/// Table for the reflected IEEE 802.3 polynomial used by `crc32`.
const fn crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut n = 0;
    while n < 256 {
        let mut crc = n as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 == 1 {
                0xEDB8_8320 ^ (crc >> 1)
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[n] = crc;
        n += 1;
    }
    table
}

static CRC32_TABLE: [u32; 256] = crc32_table();

/// Reads a positional or keyword slot. Omitted optional slots arrive as
/// `None` (the frontend fills keyword gaps with `None`).
pub(crate) fn argument(args: &[i64], index: usize) -> i64 {
    args.get(index).copied().unwrap_or(NONE)
}

pub(crate) fn type_error(message: &str) -> i64 {
    exc::raise_with_message(TYPE_ERROR, message)
}

/// `binascii.Error`: the conversion-failure class.
///
/// CPython raises `binascii.Error` (a `ValueError` subclass) from every
/// conversion helper, and the stdlib catches it as `binascii.Error`; the
/// class is cached so `binascii.Error is _binascii.Error` and repeated reads
/// share identity.
pub(crate) fn error_class() -> i64 {
    if let Some(class) = globals::registry_get("binascii.Error") {
        return class;
    }
    let base = exc::exception_class(VALUE_ERROR);
    let class = value::class_new("Error".to_string(), base, Vec::new());
    globals::registry_set("binascii.Error", class);
    class
}

/// `binascii.Incomplete`: the class for truncated input (a `Exception`
/// subclass, *not* a `ValueError`, exactly like `Modules/binascii.c`).
pub(crate) fn incomplete_class() -> i64 {
    if let Some(class) = globals::registry_get("binascii.Incomplete") {
        return class;
    }
    let class = value::class_new(
        "Incomplete".to_string(),
        exc::exception_class(EXCEPTION),
        Vec::new(),
    );
    globals::registry_set("binascii.Incomplete", class);
    class
}

/// Class-valued module attributes for attribute wiring.
///
/// `binascii.Error`/`binascii.Incomplete` and their `_binascii` spellings are
/// the same classes, exactly as in CPython (the accelerator module re-exports
/// the pure-Python module's names).
pub(crate) fn class_value(module: &str, name: &str) -> Option<i64> {
    if matches!(module, "binascii" | "_binascii") && name == "Error" {
        return Some(error_class());
    }
    if matches!(module, "binascii" | "_binascii") && name == "Incomplete" {
        return Some(incomplete_class());
    }
    None
}

/// Raises `binascii.Error(message)`.
///
/// The instance keeps the Python class identity, so `except binascii.Error`
/// (and the native `ValueError` ancestry) both catch the failure, while the
/// pending tag still reports `VALUE_ERROR` for the runtime's own checks.
fn value_error(message: &str) -> i64 {
    let class = error_class();
    let argument = value::str_alloc(message.to_string());
    let roots = heap::root_values(std::slice::from_ref(&argument));
    let instance = crate::builtins::call(class, 1, &argument as *const i64);
    heap::release_roots(roots);
    if exc::pending() {
        return instance;
    }
    exc::raise_value(instance)
}

/// Reads a bytes-like argument (`PyBUF_SIMPLE` semantics): `bytes`,
/// `bytearray`, a C-contiguous `memoryview` or an `array.array`. Strings are
/// rejected with the `TypeError` `b2a_*` functions raise.
///
/// Plain immutable `bytes` are borrowed; mutable or wrapped buffers are
/// materialised into an owned copy.
pub(crate) fn bytes_argument(value_arg: i64, name: &str) -> Result<Cow<'static, [u8]>, i64> {
    match buffer_argument(value_arg) {
        Some(Ok(bytes)) => Ok(bytes),
        Some(Err(error)) => Err(error),
        None => Err(type_error(&format!(
            "argument '{name}' must be a bytes-like object, not '{}'",
            value::type_name(value_arg)
        ))),
    }
}

/// `a2b_*` arguments also accept an ASCII `str` (CPython decodes it as
/// ASCII), reporting `UnicodeEncodeError` for non-ASCII text.
pub(crate) fn data_argument(value_arg: i64, name: &str) -> Result<Cow<'static, [u8]>, i64> {
    if let Some(text) = value::as_str(value_arg) {
        if text.is_ascii() {
            return Ok(Cow::Owned(text.as_bytes().to_vec()));
        }
        return Err(exc::raise_with_message(
            exc::UNICODE_ENCODE_ERROR,
            "'ascii' codec can't encode character: ordinal not in range(128)",
        ));
    }
    bytes_argument(value_arg, name)
}

/// Reads a bytes-like value; `None` means "not a buffer at all".
fn buffer_argument(value_arg: i64) -> Option<Result<Cow<'static, [u8]>, i64>> {
    if let Some(bytes) = value::plain_bytes(value_arg) {
        return Some(Ok(Cow::Borrowed(bytes)));
    }
    if let Some(bytes) = value::as_bytes(value_arg) {
        return Some(Ok(Cow::Owned(bytes.to_vec())));
    }
    if let Some(view) = value::as_memoryview(value_arg) {
        if view.released {
            return Some(Err(exc::raise_with_message(
                VALUE_ERROR,
                value::MEMORYVIEW_RELEASED,
            )));
        }
        if view.stride != 1 && view.len() > 1 {
            return Some(Err(exc::raise_with_message(
                exc::BUFFER_ERROR,
                "memoryview: underlying buffer is not C-contiguous",
            )));
        }
        return Some(match value::memoryview_bytes(view) {
            Ok(bytes) => Ok(Cow::Owned(bytes)),
            Err(message) => Err(exc::raise_with_message(VALUE_ERROR, message)),
        });
    }
    crate::modules::array_mod::buffer_snapshot(value_arg).map(|bytes| Ok(Cow::Owned(bytes)))
}

/// Interprets a boolean flag slot: `None` selects the documented default.
pub(crate) fn flag_argument(value_arg: i64, default: bool) -> bool {
    if value_arg == NONE {
        default
    } else {
        value::truthy(value_arg)
    }
}

/// Integer slot; `None` selects `default`.
fn int_argument(value_arg: i64, name: &str, default: i64) -> Result<i64, i64> {
    if value_arg == NONE {
        return Ok(default);
    }
    value::as_integer(value_arg).ok_or_else(|| {
        type_error(&format!(
            "argument '{name}' must be an integer, not '{}'",
            value::type_name(value_arg)
        ))
    })
}

/// Lowercase hex encoding without separators.
pub(crate) fn hex_encode(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() * 2);
    for &byte in data {
        out.push(HEX_DIGITS[(byte >> 4) as usize]);
        out.push(HEX_DIGITS[(byte & 0x0f) as usize]);
    }
    out
}

/// Hex encoding with `sep` inserted every `group` input bytes. Positive
/// groups are counted from the right (the first group may be short), negative
/// groups from the left, matching `_Py_strhex_bytes_with_sep`.
fn hex_encode_with_sep(data: &[u8], separator: Option<u8>, group: i64) -> Vec<u8> {
    let Some(separator) = separator else {
        return hex_encode(data);
    };
    if group == 0 {
        return hex_encode(data);
    }
    let mut out = Vec::with_capacity(data.len() * 2 + data.len() / 2);
    let len = data.len();
    for (index, &byte) in data.iter().enumerate() {
        out.push(HEX_DIGITS[(byte >> 4) as usize]);
        out.push(HEX_DIGITS[(byte & 0x0f) as usize]);
        if index + 1 == len {
            break;
        }
        let boundary = if group > 0 {
            // Right-anchored: the separator sits before each full group
            // counted from the end.
            let remaining = (len - 1 - index) as u64;
            remaining.is_multiple_of(group as u64)
        } else {
            // Left-anchored: every `-group` bytes.
            (index as u64 + 1).is_multiple_of(group.unsigned_abs())
        };
        if boundary {
            out.push(separator);
        }
    }
    out
}

/// Decodes hex digits (either case). Odd lengths are rejected before any
/// character is inspected, as in CPython.
pub(crate) fn hex_decode(data: &[u8]) -> Result<Vec<u8>, &'static str> {
    if !data.len().is_multiple_of(2) {
        return Err("Odd-length string");
    }
    let mut out = Vec::with_capacity(data.len() / 2);
    for pair in data.as_chunks::<2>().0 {
        let high = hex_digit(pair[0]).ok_or("Non-hexadecimal digit found")?;
        let low = hex_digit(pair[1]).ok_or("Non-hexadecimal digit found")?;
        out.push((high << 4) | low);
    }
    Ok(out)
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Standard base64 encoding with `=` padding and no newline.
pub(crate) fn base64_encode(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len().div_ceil(3) * 4);
    let (chunks, remainder) = data.as_chunks::<3>();
    for chunk in chunks {
        let triple =
            (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]);
        out.extend_from_slice(&[
            BASE64_ALPHABET[((triple >> 18) & 0x3f) as usize],
            BASE64_ALPHABET[((triple >> 12) & 0x3f) as usize],
            BASE64_ALPHABET[((triple >> 6) & 0x3f) as usize],
            BASE64_ALPHABET[(triple & 0x3f) as usize],
        ]);
    }
    match remainder {
        [] => {}
        [first] => {
            let first = *first;
            out.extend_from_slice(&[
                BASE64_ALPHABET[(first >> 2) as usize],
                BASE64_ALPHABET[((first & 0x03) << 4) as usize],
                BASE64_PAD,
                BASE64_PAD,
            ]);
        }
        [first, second] => {
            let first = *first;
            let second = *second;
            out.extend_from_slice(&[
                BASE64_ALPHABET[(first >> 2) as usize],
                BASE64_ALPHABET[(((first & 0x03) << 4) | (second >> 4)) as usize],
                BASE64_ALPHABET[((second & 0x0f) << 2) as usize],
                BASE64_PAD,
            ]);
        }
        _ => unreachable!(),
    }
    out
}

/// Builds a decode table for an optional alternative alphabet (decoding-side
/// translation semantics: `altchars[0]` decodes as `+`, `altchars[1]` as `/`).
fn base64_decode_table_for(altchars: Option<[u8; 2]>) -> [u8; 256] {
    let mut table = BASE64_DECODE_TABLE;
    if let Some([first, second]) = altchars {
        table[first as usize] = 62;
        if second != first {
            table[second as usize] = 63;
        }
    }
    table
}

/// Decodes standard base64. In `strict` mode only alphabet characters and
/// well-formed padding are accepted; otherwise non-alphabet bytes (including
/// whitespace) are ignored and excess padding is tolerated. Both modes
/// enforce CPython's padding rules, so an unpadded quantum is an error.
pub(crate) fn base64_decode(data: &[u8], strict: bool) -> Result<Vec<u8>, String> {
    base64_decode_with_altchars(data, strict, None, 0)
}

/// Table-driven Base64 decoder with an optional alternative alphabet and
/// virtual trailing `=` padding (`trailing_pads` behaves as if that many `=`
/// bytes had been appended to `data`).
pub(crate) fn base64_decode_with_altchars(
    data: &[u8],
    strict: bool,
    altchars: Option<[u8; 2]>,
    trailing_pads: usize,
) -> Result<Vec<u8>, String> {
    let table = base64_decode_table_for(altchars);
    let total = data.len() + trailing_pads;
    let mut out = Vec::with_capacity(total.div_ceil(4) * 3);
    let mut quad_pos = 0usize;
    let mut leftchar = 0u8;
    let mut pads = 0usize;
    let mut index = 0usize;
    loop {
        // Fast path: full aligned quads of alphabet characters. All four table
        // entries are < 0x80 exactly when every byte is a valid base64 digit.
        if quad_pos == 0 && pads == 0 {
            while index + 4 <= data.len() {
                let d0 = table[data[index] as usize];
                let d1 = table[data[index + 1] as usize];
                let d2 = table[data[index + 2] as usize];
                let d3 = table[data[index + 3] as usize];
                if (d0 | d1 | d2 | d3) >= 0x80 {
                    break;
                }
                out.extend_from_slice(&[
                    (d0 << 2) | (d1 >> 4),
                    ((d1 & 0x0f) << 4) | (d2 >> 2),
                    ((d2 & 0x03) << 6) | d3,
                ]);
                index += 4;
            }
        }
        if index >= total {
            break;
        }
        let byte = if index < data.len() {
            data[index]
        } else {
            BASE64_PAD
        };
        let value = table[byte as usize];
        if value == 0xFE {
            pads += 1;
            if quad_pos >= 2 && quad_pos + pads <= 4 {
                // Valid padding within the current quantum.
            } else if !strict {
                // Lenient mode tolerates excess padding.
            } else if quad_pos == 1 {
                break;
            } else {
                return Err(if quad_pos == 0 && index == 0 {
                    "Leading padding not allowed".to_string()
                } else {
                    "Excess padding not allowed".to_string()
                });
            }
        } else if value < 64 {
            if pads > 0 && strict {
                return Err(if quad_pos + pads == 4 {
                    "Excess data after padding".to_string()
                } else {
                    "Discontinuous padding not allowed".to_string()
                });
            }
            pads = 0;
            match quad_pos {
                0 => {
                    quad_pos = 1;
                    leftchar = value;
                }
                1 => {
                    quad_pos = 2;
                    out.push((leftchar << 2) | (value >> 4));
                    leftchar = value & 0x0f;
                }
                2 => {
                    quad_pos = 3;
                    out.push((leftchar << 4) | (value >> 2));
                    leftchar = value & 0x03;
                }
                _ => {
                    quad_pos = 0;
                    out.push((leftchar << 6) | value);
                    leftchar = 0;
                }
            }
        } else if strict {
            return Err("Only base64 data is allowed".to_string());
        }
        index += 1;
    }
    if quad_pos == 1 {
        let count = out.len() / 3 * 4 + 1;
        return Err(format!(
            "Invalid base64-encoded string: number of data characters ({count}) cannot be 1 \
             more than a multiple of 4"
        ));
    }
    if quad_pos != 0 && quad_pos + pads < 4 {
        return Err("Incorrect padding".to_string());
    }
    Ok(out)
}

/// A single-byte separator: `bytes` or a one-character `str`.
fn separator(value_arg: i64) -> Result<Option<u8>, i64> {
    if value_arg == NONE {
        return Ok(None);
    }
    if let Some(bytes) = value::as_bytes(value_arg) {
        return match bytes {
            [single] => Ok(Some(*single)),
            _ => Err(value_error("sep must be length 1.")),
        };
    }
    if let Some(text) = value::as_str(value_arg) {
        let bytes = text.as_bytes();
        return match bytes {
            [single] => Ok(Some(*single)),
            _ => Err(value_error("sep must be length 1.")),
        };
    }
    Err(type_error(&format!(
        "object of type '{}' has no len()",
        value::type_name(value_arg)
    )))
}

fn int_result(raw: i64) -> i64 {
    value::encode_int(raw).unwrap_or(NONE)
}

/// `hexlify(data, sep=None, bytes_per_sep=1)`; `b2a_hex` is an alias.
fn hexlify(args: &[i64]) -> i64 {
    let data = match bytes_argument(argument(args, 0), "data") {
        Ok(data) => data,
        Err(error) => return error,
    };
    let separator = match separator(argument(args, 1)) {
        Ok(separator) => separator,
        Err(error) => return error,
    };
    let group = match int_argument(argument(args, 2), "bytes_per_sep", 1) {
        Ok(group) => group,
        Err(error) => return error,
    };
    // No separator means no grouping, whatever `bytes_per_sep` says.
    let encoded = hex_encode_with_sep(
        &data,
        separator,
        if separator.is_some() { group } else { 0 },
    );
    value::bytes_new(encoded)
}

/// `unhexlify(hexstr)`; `a2b_hex` is an alias.
fn unhexlify(args: &[i64]) -> i64 {
    let data = match data_argument(argument(args, 0), "hexstr") {
        Ok(data) => data,
        Err(error) => return error,
    };
    match hex_decode(&data) {
        Ok(decoded) => value::bytes_new(decoded),
        Err(message) => value_error(message),
    }
}

/// `b2a_base64(data, newline=True)`.
fn b2a_base64(args: &[i64]) -> i64 {
    let data = match bytes_argument(argument(args, 0), "data") {
        Ok(data) => data,
        Err(error) => return error,
    };
    let newline = flag_argument(argument(args, 1), true);
    let mut encoded = base64_encode(data.as_ref());
    if newline {
        encoded.push(b'\n');
    }
    value::bytes_new(encoded)
}

/// `a2b_base64(data, strict_mode=False)`.
fn a2b_base64(args: &[i64]) -> i64 {
    let data = match data_argument(argument(args, 0), "data") {
        Ok(data) => data,
        Err(error) => return error,
    };
    let strict = flag_argument(argument(args, 1), false);
    match base64_decode(data.as_ref(), strict) {
        Ok(decoded) => value::bytes_new(decoded),
        Err(message) => value_error(&message),
    }
}

/// `a2b_uu(data)`: decodes one line of uuencoded data.
///
/// The first byte carries the number of binary bytes on the line (`(byte -
/// ' ') & 0o77`); the remaining groups of four characters encode three bytes
/// each. `\n`, `\r` and the end of the buffer act as padding, and a backtick
/// may stand in for a space, matching `binascii_a2b_uu_impl` in
/// `Modules/binascii.c`. Any other character is an error, as is non-padding
/// text left over after the declared byte count.
fn a2b_uu(args: &[i64]) -> i64 {
    let data = match data_argument(argument(args, 0), "data") {
        Ok(data) => data,
        Err(error) => return error,
    };
    let Some(&first) = data.first() else {
        return value_error("Missing length byte");
    };
    let mut bin_len = (first.wrapping_sub(b' ') & 0o77) as usize;
    let mut decoded = Vec::with_capacity(bin_len);
    let mut leftchar: u32 = 0;
    let mut leftbits: u32 = 0;
    // The C loop consumes one input byte per iteration and keeps counting
    // `ascii_len` below zero; those iterations feed zero padding bits.
    let mut remaining = data.len() as i64 - 1;
    let mut position = 1usize;
    while bin_len > 0 {
        let this_ch = if remaining > 0 { data[position] } else { 0 };
        let this_ch = if this_ch == b'\n' || this_ch == b'\r' || remaining <= 0 {
            0
        } else {
            // `64` rather than `63`: some encoders emit '`' for zero.
            if !(b' '..=b' ' + 64).contains(&this_ch) {
                return value_error("Illegal char");
            }
            (this_ch - b' ') & 0o77
        };
        leftchar = (leftchar << 6) | u32::from(this_ch);
        leftbits += 6;
        if leftbits >= 8 {
            leftbits -= 8;
            decoded.push(((leftchar >> leftbits) & 0xff) as u8);
            leftchar &= (1u32 << leftbits) - 1;
            bin_len -= 1;
        }
        remaining -= 1;
        position += 1;
    }
    // Anything after the declared bytes must be whitespace or '`' padding.
    while remaining > 0 {
        let this_ch = data[position];
        position += 1;
        remaining -= 1;
        if this_ch != b' ' && this_ch != b' ' + 64 && this_ch != b'\n' && this_ch != b'\r' {
            return value_error("Trailing garbage");
        }
    }
    value::bytes_new(decoded)
}

/// `b2a_uu(data, *, backtick=False)`: encodes at most 45 bytes as one
/// uuencoded line (including the trailing newline).
///
/// `backtick` is CPython's compatibility switch: a zero six-bit group and the
/// empty line's length byte are written as '`' instead of space, for the
/// encoders that historically used it.
fn b2a_uu(args: &[i64]) -> i64 {
    let data = match bytes_argument(argument(args, 0), "data") {
        Ok(data) => data,
        Err(error) => return error,
    };
    if data.len() > 45 {
        return value_error("At most 45 bytes at once");
    }
    let backtick = flag_argument(argument(args, 1), false);
    let mut encoded = Vec::with_capacity(2 + data.len().div_ceil(3) * 4);
    if backtick && data.is_empty() {
        encoded.push(b'`');
    } else {
        encoded.push(b' ' + data.len() as u8);
    }
    let mut leftchar: u32 = 0;
    let mut leftbits: u32 = 0;
    let mut bin_len = data.len() as i64;
    let mut position = 0usize;
    while bin_len > 0 || leftbits != 0 {
        if bin_len > 0 {
            leftchar = (leftchar << 8) | u32::from(data[position]);
            position += 1;
        } else {
            leftchar <<= 8;
        }
        leftbits += 8;
        while leftbits >= 6 {
            let this_ch = ((leftchar >> (leftbits - 6)) & 0x3f) as u8;
            leftbits -= 6;
            if backtick && this_ch == 0 {
                encoded.push(b'`');
            } else {
                encoded.push(this_ch + b' ');
            }
        }
        bin_len -= 1;
    }
    encoded.push(b'\n');
    value::bytes_new(encoded)
}

/// `crc_hqx(data, value)`: the CRC-CCITT (XMODEM) checksum.
fn crc_hqx(args: &[i64]) -> i64 {
    let data = match bytes_argument(argument(args, 0), "data") {
        Ok(data) => data,
        Err(error) => return error,
    };
    let initial = match int_argument(argument(args, 1), "value", 0) {
        Ok(initial) => initial as u64 & 0xFFFF,
        Err(error) => return error,
    };
    let mut crc = initial as u16;
    for &byte in data.iter() {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    int_result(i64::from(crc))
}

/// Uppercase hex pair of one byte.
fn hex2_upper(byte: u8) -> [u8; 2] {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    [DIGITS[(byte >> 4) as usize], DIGITS[(byte & 0x0f) as usize]]
}

/// Maximum encoded line length used by `b2a_qp`.
const MAXLINESIZE: usize = 76;

/// `b2a_qp(data, quotetabs=False, istext=True, header=False)`, a direct port
/// of `binascii_b2a_qp_impl`.
fn qp_encode(data: &[u8], quotetabs: bool, istext: bool, header: bool) -> Vec<u8> {
    let crlf = data
        .iter()
        .position(|&byte| byte == b'\n')
        .is_some_and(|index| index > 0 && data[index - 1] == b'\r');
    let mut out: Vec<u8> = Vec::with_capacity(data.len());
    let mut linelen = 0usize;
    let mut index = 0usize;
    let len = data.len();
    while index < len {
        let byte = data[index];
        let quote = byte > 126
            || byte == b'='
            || (header && byte == b'_')
            || (byte == b'.'
                && linelen == 0
                && (index + 1 == len || matches!(data[index + 1], b'\n' | b'\r' | 0)))
            || (!istext && matches!(byte, b'\r' | b'\n'))
            || (matches!(byte, b'\t' | b' ') && index + 1 == len)
            || (byte < 33
                && !matches!(byte, b'\r' | b'\n')
                && (quotetabs || !matches!(byte, b'\t' | b' ')));
        if quote {
            if linelen + 3 >= MAXLINESIZE {
                out.push(b'=');
                if crlf {
                    out.push(b'\r');
                }
                out.push(b'\n');
                linelen = 0;
            }
            out.push(b'=');
            out.extend_from_slice(&hex2_upper(byte));
            index += 1;
            linelen += 3;
        } else if istext
            && (byte == b'\n' || (index + 1 < len && byte == b'\r' && data[index + 1] == b'\n'))
        {
            linelen = 0;
            if let Some(&last) = out.last() {
                if matches!(last, b' ' | b'\t') {
                    out.pop();
                    out.push(b'=');
                    out.extend_from_slice(&hex2_upper(last));
                }
            }
            if crlf {
                out.push(b'\r');
            }
            out.push(b'\n');
            index += if byte == b'\r' { 2 } else { 1 };
        } else {
            if index + 1 != len && data[index + 1] != b'\n' && linelen + 1 >= MAXLINESIZE {
                out.push(b'=');
                if crlf {
                    out.push(b'\r');
                }
                out.push(b'\n');
                linelen = 0;
            }
            out.push(if header && byte == b' ' { b'_' } else { byte });
            index += 1;
            linelen += 1;
        }
    }
    out
}

/// `a2b_qp(data, header=False)`, a direct port of
/// `binascii_a2b_qp_impl`.
fn qp_decode(data: &[u8], header: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut index = 0usize;
    let len = data.len();
    while index < len {
        if data[index] == b'=' {
            index += 1;
            if index >= len {
                break;
            }
            // Soft line breaks.
            if matches!(data[index], b'\n' | b'\r') {
                if data[index] != b'\n' {
                    while index < len && data[index] != b'\n' {
                        index += 1;
                    }
                }
                if index < len {
                    index += 1;
                }
            } else if data[index] == b'=' {
                out.push(b'=');
                index += 1;
            } else if index + 1 < len
                && hex_digit(data[index]).is_some()
                && hex_digit(data[index + 1]).is_some()
            {
                let high = hex_digit(data[index]).unwrap_or(0);
                index += 1;
                let low = hex_digit(data[index]).unwrap_or(0);
                index += 1;
                out.push((high << 4) | low);
            } else {
                out.push(b'=');
            }
        } else if header && data[index] == b'_' {
            out.push(b' ');
            index += 1;
        } else {
            out.push(data[index]);
            index += 1;
        }
    }
    out
}

/// `b2a_qp(data, *, quotetabs=False, istext=True, header=False)`.
fn b2a_qp(args: &[i64]) -> i64 {
    let data = match bytes_argument(argument(args, 0), "data") {
        Ok(data) => data,
        Err(error) => return error,
    };
    let quotetabs = flag_argument(argument(args, 1), false);
    let istext = flag_argument(argument(args, 2), true);
    let header = flag_argument(argument(args, 3), false);
    value::bytes_new(qp_encode(&data, quotetabs, istext, header))
}

/// `a2b_qp(data, *, header=False)`.
fn a2b_qp(args: &[i64]) -> i64 {
    let data = match data_argument(argument(args, 0), "data") {
        Ok(data) => data,
        Err(error) => return error,
    };
    let header = flag_argument(argument(args, 1), false);
    value::bytes_new(qp_decode(&data, header))
}

/// `crc32(data, value=0)`: the initial CRC is the previous result.
fn crc32(args: &[i64]) -> i64 {
    let data = match bytes_argument(argument(args, 0), "data") {
        Ok(data) => data,
        Err(error) => return error,
    };
    let initial = match int_argument(argument(args, 1), "value", 0) {
        Ok(initial) => initial,
        Err(error) => return error,
    };
    let mut crc = (initial as u64 & 0xFFFF_FFFF) as u32 ^ 0xFFFF_FFFF;
    for &byte in data.iter() {
        let index = ((crc ^ u32::from(byte)) & 0xFF) as usize;
        crc = CRC32_TABLE[index] ^ (crc >> 8);
    }
    int_result(i64::from(crc ^ 0xFFFF_FFFF))
}

/// `adler32(data, value=1)`: `value` is a previous Adler-32 checksum.
fn adler32(args: &[i64]) -> i64 {
    const MODULUS: u32 = 65521;
    let data = match bytes_argument(argument(args, 0), "data") {
        Ok(data) => data,
        Err(error) => return error,
    };
    let initial = match int_argument(argument(args, 1), "value", 1) {
        Ok(initial) => initial as u64 & 0xFFFF_FFFF,
        Err(error) => return error,
    };
    let mut low = (initial & 0xFFFF) as u32;
    let mut high = ((initial >> 16) & 0xFFFF) as u32;
    for &byte in data.iter() {
        low = (low + u32::from(byte)) % MODULUS;
        high = (high + low) % MODULUS;
    }
    int_result(i64::from((high << 16) | low))
}

/// Dispatches `module.function(...)` calls for `binascii`.
pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    match function {
        "hexlify" | "b2a_hex" => hexlify(args),
        "unhexlify" | "a2b_hex" => unhexlify(args),
        "b2a_base64" => b2a_base64(args),
        "a2b_base64" => a2b_base64(args),
        // The compiler folds fixed-parameter keywords into positional slots
        // (`b2a_uu(data, backtick=True)` arrives as two slots), so slot 2 is
        // the `backtick` flag; `call_kw` also accepts the literal keyword
        // spelling. `backtick` is keyword-only in CPython, but slot folding
        // makes the two call shapes indistinguishable here.
        "b2a_uu" => b2a_uu(args),
        "a2b_uu" => a2b_uu(args),
        "crc32" => crc32(args),
        "crc_hqx" => crc_hqx(args),
        "b2a_qp" => b2a_qp(args),
        "a2b_qp" => a2b_qp(args),
        "adler32" => adler32(args),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'binascii' has no attribute '{function}'"),
        ),
    }
}

/// Declared parameter names used to bind keyword arguments into slots.
fn parameter_names(function: &str) -> &'static [&'static str] {
    match function {
        "hexlify" | "b2a_hex" => &["data", "sep", "bytes_per_sep"],
        "unhexlify" | "a2b_hex" => &["hexstr"],
        "b2a_base64" => &["data", "newline"],
        "a2b_base64" => &["data", "strict_mode"],
        "a2b_uu" => &["data"],
        "b2a_uu" => &["data", "backtick"],
        "crc32" | "crc_hqx" => &["data", "value"],
        "b2a_qp" => &["data", "quotetabs", "istext", "header"],
        "a2b_qp" => &["data", "header"],
        _ => &[],
    }
}

/// Keyword-aware dispatch for `binascii`.
///
/// The generic binder already moved declared parameters into their slots; a
/// name left over is bound here by position so every documented keyword
/// spelling works.
pub(crate) fn call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let names = parameter_names(function);
    let mut bound = args.to_vec();
    for (name, item) in keywords {
        let Some(position) = names.iter().position(|candidate| *candidate == name) else {
            return type_error(&format!(
                "binascii.{function}() got an unexpected keyword argument '{name}'"
            ));
        };
        while bound.len() <= position {
            bound.push(NONE);
        }
        if bound[position] != NONE {
            return type_error(&format!(
                "{function}() got multiple values for argument '{name}'"
            ));
        }
        bound[position] = *item;
    }
    call(function, &bound)
}

/// Materialises the module-level constants served by `constant_value`:
/// `binascii.Error` is the only constant; `Incomplete` and the function
/// values are attributes, not constants.
fn constant(name: &str) -> Option<i64> {
    match name {
        "Error" => Some(error_class()),
        _ => None,
    }
}

/// Materialises the runtime-only attribute values the central spec cannot
/// express: the exception classes (`Error`, `Incomplete`) and the legacy
/// `a2b_uu`/`b2a_uu` function objects with their historical arities.
fn attribute(name: &str) -> Option<i64> {
    match name {
        "Error" => Some(error_class()),
        "a2b_uu" => Some(value::native_function_new("binascii", "a2b_uu", 1)),
        "b2a_uu" => Some(value::native_function_new("binascii", "b2a_uu", 2)),
        _ => class_value("binascii", name),
    }
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(call),
    call_kw: Some(call_kw),
    constant: Some(constant),
    getattr: Some(attribute),
    function_spec: Some(function_spec),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;

