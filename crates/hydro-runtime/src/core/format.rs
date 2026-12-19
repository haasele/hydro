//! Python-compatible value formatting.
//!
//! Four entry points share one implementation of Python's format
//! mini-language:
//!
//! - [`format_value`] renders one interpolation field (used by f-strings
//!   through `hydro_format_value`),
//! - [`call_format`] implements `str.format`,
//! - [`percent_format`] implements `%` formatting for `str % args`,
//! - [`bytes_percent_format`] implements `%` formatting for `bytes % args`.
//!
//! The mini-language parser is deliberately small but CPython-compatible for
//! the common cases: `[[fill]align][sign][#][0][width][,][.precision][type]`
//! with the types `s b c d o x X e E f F g G %`.
//!
//! `%` formatting accepts a tuple of positional arguments, a single object,
//! or a mapping operand whose `%(key)` fields are looked up with `[]`.
//!
//! No user input can panic here: every malformed spec becomes a
//! [`FormatError`] carrying the exception tag (`ValueError` for invalid
//! specs, `TypeError` for wrong operand types).

use std::borrow::Cow;
use std::cell::RefCell;
use std::fmt::Write as _;

use crate::exc;
use crate::value;

/// A formatting failure with the exception tag the caller must raise.
#[derive(Clone, Debug)]
pub(crate) struct FormatError {
    pub(crate) tag: u32,
    pub(crate) message: String,
}

impl FormatError {
    fn key_error(message: impl Into<String>) -> FormatError {
        FormatError {
            tag: crate::exc::KEY_ERROR,
            message: message.into(),
        }
    }

    fn value_error(message: impl Into<String>) -> FormatError {
        FormatError {
            tag: crate::exc::VALUE_ERROR,
            message: message.into(),
        }
    }

    fn type_error(message: impl Into<String>) -> FormatError {
        FormatError {
            tag: crate::exc::TYPE_ERROR,
            message: message.into(),
        }
    }

    fn index_error(message: impl Into<String>) -> FormatError {
        FormatError {
            tag: crate::exc::INDEX_ERROR,
            message: message.into(),
        }
    }

    fn overflow_error(message: impl Into<String>) -> FormatError {
        FormatError {
            tag: crate::exc::OVERFLOW_ERROR,
            message: message.into(),
        }
    }
}

/// Conversion flags of an f-string / `str.format` field.
const CONVERSION_NONE: u8 = 0;
const CONVERSION_STR: u8 = 1;
const CONVERSION_REPR: u8 = 2;
const CONVERSION_ASCII: u8 = 3;

// Spec parsing

/// Thousands separator selected by the spec (`','` or `'_'`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Grouping {
    #[default]
    None,
    Comma,
    Underscore,
}

impl Grouping {
    fn separator(self) -> Option<char> {
        match self {
            Grouping::None => None,
            Grouping::Comma => Some(','),
            Grouping::Underscore => Some('_'),
        }
    }
}

/// Parsed `format_spec` mini-language.
#[derive(Clone, Debug, Default)]
struct Spec {
    fill: char,
    align: Option<char>,
    sign: Option<char>,
    alternate: bool,
    zero: bool,
    width: Option<usize>,
    grouping: Grouping,
    precision: Option<usize>,
    ty: Option<char>,
}

impl Spec {
    fn is_empty(&self) -> bool {
        self.align.is_none()
            && self.sign.is_none()
            && !self.alternate
            && !self.zero
            && self.width.is_none()
            && self.grouping == Grouping::None
            && self.precision.is_none()
            && self.ty.is_none()
    }

    /// Whether this numeric field is zero-filled, i.e. resolves to a `'0'` fill
    /// character with `'='` alignment. The `0` flag supplies both when no
    /// alignment is given; an explicit `=` alignment only counts when the fill
    /// character is also `'0'` (`=10,d` pads with spaces, `0=10,d` with zeros).
    fn zero_fill_equals(&self) -> bool {
        match self.align {
            Some(align) => align == '=' && self.fill == '0',
            None => self.zero,
        }
    }
}

fn parse_spec(text: &str) -> Result<Spec, FormatError> {
    let chars: Vec<char> = text.chars().collect();
    let mut spec = Spec {
        fill: ' ',
        ..Spec::default()
    };
    let mut i = 0;

    let is_align = |c: char| matches!(c, '<' | '>' | '^' | '=');

    if chars.len() >= 2 && is_align(chars[1]) {
        spec.fill = chars[0];
        spec.align = Some(chars[1]);
        i = 2;
    } else if !chars.is_empty() && is_align(chars[0]) {
        spec.align = Some(chars[0]);
        i = 1;
    }

    if i < chars.len() && matches!(chars[i], '+' | '-' | ' ') {
        spec.sign = Some(chars[i]);
        i += 1;
    }
    if chars.get(i) == Some(&'#') {
        spec.alternate = true;
        i += 1;
    }
    if chars.get(i) == Some(&'0') {
        spec.zero = true;
        i += 1;
    }

    let width_start = i;
    while chars.get(i).is_some_and(|c| c.is_ascii_digit()) {
        i += 1;
    }
    if i > width_start {
        let digits: String = chars[width_start..i].iter().collect();
        spec.width = digits.parse().ok();
    }

    if chars.get(i) == Some(&',') {
        spec.grouping = Grouping::Comma;
        i += 1;
    }
    if chars.get(i) == Some(&'_') {
        if spec.grouping != Grouping::None {
            return Err(FormatError::value_error("Cannot specify both ',' and '_'."));
        }
        spec.grouping = Grouping::Underscore;
        i += 1;
    }
    if chars.get(i) == Some(&',') && spec.grouping == Grouping::Underscore {
        return Err(FormatError::value_error("Cannot specify both ',' and '_'."));
    }

    if chars.get(i) == Some(&'.') {
        i += 1;
        let precision_start = i;
        while chars.get(i).is_some_and(|c| c.is_ascii_digit()) {
            i += 1;
        }
        if i == precision_start {
            // `._f` means "default precision" with the grouping option; a
            // precision dot not followed by digits or a grouping option is
            // CPython's "Format specifier missing precision".
            if !matches!(chars.get(i), Some(',' | '_')) {
                return Err(FormatError::value_error(
                    "Format specifier missing precision",
                ));
            }
        } else {
            let digits: String = chars[precision_start..i].iter().collect();
            let precision: usize = digits.parse().unwrap_or(usize::MAX);
            if precision > i32::MAX as usize {
                // CPython validates the format-spec precision as a C int.
                return Err(FormatError::value_error("precision too big"));
            }
            spec.precision = Some(precision);
        }
    }

    // The grouping option may appear before or after the precision (CPython
    // accepts `_.2f` and `.2_f`). Repeating the *same* option is allowed;
    // mixing `,` and `_` is an error.
    while let Some(&grouping) = chars.get(i) {
        let choice = match grouping {
            ',' => Grouping::Comma,
            '_' => Grouping::Underscore,
            _ => break,
        };
        if spec.grouping == Grouping::None {
            spec.grouping = choice;
        } else if spec.grouping != choice {
            return Err(FormatError::value_error("Cannot specify both ',' and '_'."));
        }
        i += 1;
    }

    if i < chars.len() {
        spec.ty = Some(chars[i]);
        i += 1;
        if i != chars.len() {
            return Err(FormatError::value_error(format!(
                "Invalid format specifier '{text}'"
            )));
        }
    }

    Ok(spec)
}

fn unknown_code(ty: char, type_name: &str) -> FormatError {
    FormatError::value_error(format!(
        "Unknown format code '{ty}' for object of type '{type_name}'"
    ))
}

// Public entry points

/// Largest precision the direct float formatter renders; beyond this the
/// fixed-decimal path formats the exact expansion and appends zeros.
const EXACT_FRACTION_DIGITS: usize = 1100;

/// Decimal pairs `00`..`99`, used to emit two digits per division.
const DIGIT_PAIRS: &[u8; 200] = b"00010203040506070809101112131415161718192021222324252627282930313233343536373839404142434445464748495051525354555657585960616263646566676869707172737475767778798081828384858687888990919293949596979899";

/// Largest precision the exact integer fixed-decimal float renderer accepts.
const FLOAT_FIXED_MAX_PRECISION: usize = 18;

/// Stack buffer for the exact fixed-decimal float renderer: a `u128` scaled
/// value needs at most 39 digits plus an optional sign and decimal point.
const FLOAT_FIXED_BUF: usize = 48;

/// Powers of ten up to [`FLOAT_FIXED_MAX_PRECISION`], exact in `u128`.
const POW10_U128: [u128; FLOAT_FIXED_MAX_PRECISION + 1] = {
    let mut table = [1u128; FLOAT_FIXED_MAX_PRECISION + 1];
    let mut i = 1;
    while i <= FLOAT_FIXED_MAX_PRECISION {
        table[i] = table[i - 1] * 10;
        i += 1;
    }
    table
};

/// Writes `value` in decimal into `buf`, returning the start offset of the
/// filled tail.
#[inline]
fn write_decimal(value: i64, buf: &mut [u8; 20]) -> usize {
    let negative = value < 0;
    let mut magnitude = value.unsigned_abs();
    let mut start = buf.len();
    while magnitude >= 100 {
        let pair = (magnitude % 100) as usize;
        magnitude /= 100;
        start -= 2;
        buf[start] = DIGIT_PAIRS[pair * 2];
        buf[start + 1] = DIGIT_PAIRS[pair * 2 + 1];
    }
    if magnitude >= 10 {
        let pair = magnitude as usize;
        start -= 2;
        buf[start] = DIGIT_PAIRS[pair * 2];
        buf[start + 1] = DIGIT_PAIRS[pair * 2 + 1];
    } else {
        start -= 1;
        buf[start] = b'0' + magnitude as u8;
    }
    if negative {
        start -= 1;
        buf[start] = b'-';
    }
    start
}

/// Renders an `int` in decimal with one `String` allocation.
fn int_decimal(value: i64) -> String {
    let mut buf = [0u8; 20];
    let start = write_decimal(value, &mut buf);
    // SAFETY: the filled tail contains only ASCII digits and an optional `-`.
    unsafe { std::str::from_utf8_unchecked(&buf[start..]) }.to_owned()
}

/// Renders an `int` in decimal as a fresh Hydro string without a heap `String`
/// buffer or metadata rescan.
#[inline]
pub(crate) fn int_value(value: i64) -> i64 {
    let mut buf = [0u8; 20];
    let start = write_decimal(value, &mut buf);
    value::str_alloc_ascii_bytes(&buf[start..])
}

/// Attaches CPython 3.14's object type to a malformed trailing format spec.
fn with_object_type(mut error: FormatError, type_name: &str) -> FormatError {
    if error.message.starts_with("Invalid format specifier '") {
        error.message.push_str(" for object of type '");
        error.message.push_str(type_name);
        error.message.push('\'');
    }
    error
}

/// Borrows a pre-parsed spec, or parses `spec_text` at the point where the
/// uncached formatter would.
fn resolve_spec<'a>(
    parsed: Option<&'a Spec>,
    spec_text: &str,
    type_name: &str,
) -> Result<Cow<'a, Spec>, FormatError> {
    match parsed {
        Some(spec) => Ok(Cow::Borrowed(spec)),
        None => Ok(Cow::Owned(
            parse_spec(spec_text).map_err(|error| with_object_type(error, type_name))?,
        )),
    }
}

/// Formats one value for an f-string field.
///
/// `conversion` is `0` (none), `1` (`!s`), `2` (`!r`) or `3` (`!a`); the
/// conversion is applied before the format spec, like CPython.
pub(crate) fn format_value(
    value: i64,
    spec_text: &str,
    conversion: u8,
) -> Result<String, FormatError> {
    format_value_parsed(value, spec_text, conversion, None)
}

/// Shared formatter implementation with an optionally pre-parsed spec.
fn format_value_parsed(
    value: i64,
    spec_text: &str,
    conversion: u8,
    parsed: Option<&Spec>,
) -> Result<String, FormatError> {
    // Empty-spec plain `int` fields are the hot f-string case; skip the
    // instance/spec machinery entirely.
    if conversion == CONVERSION_NONE && spec_text.is_empty() && value::is_int(value) {
        return Ok(int_decimal(value >> 3));
    }
    match conversion {
        CONVERSION_NONE => format_native(value, spec_text, parsed),
        CONVERSION_STR => {
            let text = value::to_string(value);
            let spec = resolve_spec(parsed, spec_text, "str")?;
            format_text(&text, spec.as_ref())
        }
        CONVERSION_REPR => {
            let text = value::repr(value);
            let spec = resolve_spec(parsed, spec_text, "str")?;
            format_text(&text, spec.as_ref())
        }
        CONVERSION_ASCII => {
            let text = ascii_repr(&value::repr(value));
            let spec = resolve_spec(parsed, spec_text, "str")?;
            format_text(&text, spec.as_ref())
        }
        _ => Err(FormatError::value_error("invalid conversion specifier")),
    }
}

// Parsed static format specs kept per thread, keyed by the ABI's
// `(spec pointer, byte length)`. The raw text sits beside the parsed form
// and is compared on every hit, so a recycled buffer address never serves a
// stale parse. A small linear Vec avoids hashing the hot call sites (there
// are only a handful per program).
struct SpecCacheEntry {
    key: (usize, usize),
    text: String,
    spec: Spec,
}

thread_local! {
    static SPEC_CACHE: RefCell<Vec<SpecCacheEntry>> = const { RefCell::new(Vec::new()) };
}

/// Upper bound on cached call sites; clearing bounds memory if arbitrary ABI
/// pointers reach the cache.
const SPEC_CACHE_LIMIT: usize = 1024;

fn cached_spec(key: (usize, usize), text: &str) -> Option<Spec> {
    SPEC_CACHE.with(|cache| {
        let cache = cache.borrow();
        let entry = cache.iter().find(|entry| entry.key == key)?;
        (entry.text == text).then(|| entry.spec.clone())
    })
}

fn store_spec(key: (usize, usize), text: &str, spec: &Spec) {
    SPEC_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(entry) = cache.iter_mut().find(|entry| entry.key == key) {
            if entry.text != text {
                entry.text.clear();
                entry.text.push_str(text);
            }
            entry.spec = spec.clone();
            return;
        }
        if cache.len() >= SPEC_CACHE_LIMIT {
            cache.clear();
        }
        cache.push(SpecCacheEntry {
            key,
            text: text.to_string(),
            spec: spec.clone(),
        });
    });
}

enum FastAppend {
    Return(i64),
    Fallback,
}

fn direct_append(builder: i64, write: impl FnOnce(&mut String)) -> FastAppend {
    match value::str_builder_append_in_place(builder, write) {
        Some(true) => FastAppend::Return(builder),
        Some(false) => FastAppend::Fallback,
        None => FastAppend::Return(value::invalid_str_builder()),
    }
}

fn push_ascii(out: &mut String, bytes: &[u8]) {
    // SAFETY: every caller passes ASCII bytes assembled in this module.
    out.push_str(unsafe { std::str::from_utf8_unchecked(bytes) });
}

fn push_fill(out: &mut String, fill: char, count: usize) {
    debug_assert!(fill.is_ascii());
    if count == 0 {
        return;
    }
    let byte = fill as u8;
    let chunk = [byte; 64];
    let mut remaining = count;
    while remaining >= chunk.len() {
        push_ascii(out, &chunk);
        remaining -= chunk.len();
    }
    if remaining > 0 {
        push_ascii(out, &chunk[..remaining]);
    }
}

fn int_spec_is_direct(spec: &Spec) -> bool {
    if spec.precision.is_some()
        || spec.grouping != Grouping::None
        || !spec.fill.is_ascii()
        || spec.width.is_some_and(|width| width > 4096)
    {
        return false;
    }
    matches!(spec.ty, None | Some('d' | 'b' | 'o' | 'x' | 'X'))
}

/// Renders an immediate `int` directly into the builder buffer, matching
/// [`format_int`] for the simple presentation shapes.
fn write_int_direct(out: &mut String, number: i64, spec: &Spec) {
    let ty = spec.ty.unwrap_or('d');
    let negative = number < 0;
    let magnitude = number.unsigned_abs();

    let mut prefix = [0u8; 4];
    let mut prefix_len = 0;
    if negative {
        prefix[prefix_len] = b'-';
        prefix_len += 1;
    } else {
        match spec.sign {
            Some('+') => {
                prefix[prefix_len] = b'+';
                prefix_len += 1;
            }
            Some(' ') => {
                prefix[prefix_len] = b' ';
                prefix_len += 1;
            }
            _ => {}
        }
    }
    if spec.alternate {
        let base = match ty {
            'b' => Some("0b"),
            'o' => Some("0o"),
            'x' => Some("0x"),
            'X' => Some("0X"),
            _ => None,
        };
        if let Some(base) = base {
            let bytes = base.as_bytes();
            prefix[prefix_len] = bytes[0];
            prefix[prefix_len + 1] = bytes[1];
            prefix_len += 2;
        }
    }

    let mut digits = [0u8; 64];
    let mut digit_start = digits.len();
    let upper = ty == 'X';
    let mut remaining = magnitude;
    if remaining == 0 {
        digit_start -= 1;
        digits[digit_start] = b'0';
    } else {
        let store = |digit: u8, digits: &mut [u8; 64], start: &mut usize| {
            *start -= 1;
            digits[*start] = if digit < 10 {
                b'0' + digit
            } else if upper {
                b'A' + (digit - 10)
            } else {
                b'a' + (digit - 10)
            };
        };
        match ty {
            'b' => {
                while remaining != 0 {
                    let digit = (remaining & 1) as u8;
                    remaining >>= 1;
                    store(digit, &mut digits, &mut digit_start);
                }
            }
            'o' => {
                while remaining != 0 {
                    let digit = (remaining & 7) as u8;
                    remaining >>= 3;
                    store(digit, &mut digits, &mut digit_start);
                }
            }
            'x' | 'X' => {
                while remaining != 0 {
                    let digit = (remaining & 15) as u8;
                    remaining >>= 4;
                    store(digit, &mut digits, &mut digit_start);
                }
            }
            _ => {
                while remaining != 0 {
                    let digit = (remaining % 10) as u8;
                    remaining /= 10;
                    store(digit, &mut digits, &mut digit_start);
                }
            }
        }
    }
    let body = &digits[digit_start..];
    let prefix = &prefix[..prefix_len];
    let total = prefix.len() + body.len();
    let width = spec.width.unwrap_or(0);
    if width <= total {
        push_ascii(out, prefix);
        push_ascii(out, body);
        return;
    }
    let padding = width - total;
    let mut align = spec.align.unwrap_or('>');
    let mut fill = spec.fill;
    if spec.zero && spec.align.is_none() {
        fill = '0';
        align = '=';
    }
    match align {
        '<' => {
            push_ascii(out, prefix);
            push_ascii(out, body);
            push_fill(out, fill, padding);
        }
        '>' => {
            push_fill(out, fill, padding);
            push_ascii(out, prefix);
            push_ascii(out, body);
        }
        '^' => {
            let left = padding / 2;
            push_fill(out, fill, left);
            push_ascii(out, prefix);
            push_ascii(out, body);
            push_fill(out, fill, padding - left);
        }
        _ => {
            push_ascii(out, prefix);
            push_fill(out, fill, padding);
            push_ascii(out, body);
        }
    }
}

fn float_spec_is_direct(spec: &Spec) -> bool {
    if spec.grouping != Grouping::None
        || spec.zero
        || spec.width.is_some()
        || spec.align.is_some()
        || spec.sign.is_some()
        || spec.alternate
    {
        return false;
    }
    match spec.ty {
        Some('f' | 'F') => spec
            .precision
            .is_none_or(|precision| precision <= EXACT_FRACTION_DIGITS),
        None => spec.precision.is_none(),
        _ => false,
    }
}

/// Exact integer scaled value of `magnitude * 10^precision`, rounded to
/// nearest with ties to even. Returns `None` when the scaled value does not
/// fit safely in `u128` (or when `precision` is beyond the table).
#[inline]
fn fixed_scaled_u128(magnitude: f64, precision: usize) -> Option<u128> {
    let power = *POW10_U128.get(precision)?;
    let bits = magnitude.to_bits();
    let exp_bits = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1u64 << 52) - 1);
    let (mantissa, exponent) = if exp_bits == 0 {
        (u128::from(fraction), -1074)
    } else {
        (u128::from(fraction | (1u64 << 52)), exp_bits - 1075)
    };
    if mantissa == 0 {
        return Some(0);
    }
    let scaled = mantissa.checked_mul(power)?;
    if exponent >= 0 {
        let shift = exponent as u32;
        if shift >= 128 || scaled > (u128::MAX >> shift) {
            return None;
        }
        return Some(scaled << shift);
    }
    let shift = (-exponent) as u32;
    if shift >= 128 {
        return if shift == 128 && scaled > (1u128 << 127) {
            Some(1)
        } else {
            Some(0)
        };
    }
    let quotient = scaled >> shift;
    let remainder = scaled & ((1u128 << shift) - 1);
    let half = 1u128 << (shift - 1);
    if remainder > half || (remainder == half && quotient & 1 == 1) {
        Some(quotient + 1)
    } else {
        Some(quotient)
    }
}

/// Writes `value / 10^precision` with exactly `precision` fractional digits
/// into the tail of `buf`, returning the filled range.
#[inline]
fn write_fixed_scaled_u64(
    mut value: u64,
    precision: usize,
    negative: bool,
    buf: &mut [u8; FLOAT_FIXED_BUF],
) -> (usize, usize) {
    let mut pos = buf.len();
    if precision > 0 {
        let mut remaining = precision;
        if remaining & 1 == 1 {
            let digit = (value % 10) as u8;
            value /= 10;
            pos -= 1;
            buf[pos] = b'0' + digit;
            remaining -= 1;
        }
        while remaining != 0 {
            let pair = (value % 100) as usize;
            value /= 100;
            pos -= 2;
            buf[pos] = DIGIT_PAIRS[pair * 2];
            buf[pos + 1] = DIGIT_PAIRS[pair * 2 + 1];
            remaining -= 2;
        }
        pos -= 1;
        buf[pos] = b'.';
    }
    while value >= 100 {
        let pair = (value % 100) as usize;
        value /= 100;
        pos -= 2;
        buf[pos] = DIGIT_PAIRS[pair * 2];
        buf[pos + 1] = DIGIT_PAIRS[pair * 2 + 1];
    }
    if value >= 10 {
        let pair = value as usize;
        pos -= 2;
        buf[pos] = DIGIT_PAIRS[pair * 2];
        buf[pos + 1] = DIGIT_PAIRS[pair * 2 + 1];
    } else {
        pos -= 1;
        buf[pos] = b'0' + value as u8;
    }
    if negative {
        pos -= 1;
        buf[pos] = b'-';
    }
    (pos, buf.len())
}

/// `u128` counterpart of [`write_fixed_scaled_u64`] for large rounded values.
fn write_fixed_scaled_u128(
    mut value: u128,
    precision: usize,
    negative: bool,
    buf: &mut [u8; FLOAT_FIXED_BUF],
) -> (usize, usize) {
    let mut pos = buf.len();
    if precision > 0 {
        for _ in 0..precision {
            let digit = (value % 10) as u8;
            value /= 10;
            pos -= 1;
            buf[pos] = b'0' + digit;
        }
        pos -= 1;
        buf[pos] = b'.';
    }
    if value == 0 {
        pos -= 1;
        buf[pos] = b'0';
    } else {
        while value != 0 {
            let digit = (value % 10) as u8;
            value /= 10;
            pos -= 1;
            buf[pos] = b'0' + digit;
        }
    }
    if negative {
        pos -= 1;
        buf[pos] = b'-';
    }
    (pos, buf.len())
}

/// Renders a finite `f64` in fixed-decimal notation into `buf`, returning the
/// filled range, or `None` when the exact scaled value does not fit `u128`.
///
/// The conversion rounds the exact binary value to `precision` fractional
/// digits with round-half-even, matching CPython's `%.*f` / `.Nf` formatting.
#[inline]
fn render_fixed_decimal(
    number: f64,
    precision: usize,
    buf: &mut [u8; FLOAT_FIXED_BUF],
) -> Option<(usize, usize)> {
    if !number.is_finite() || precision > FLOAT_FIXED_MAX_PRECISION {
        return None;
    }
    let negative = number.is_sign_negative();
    let scaled = fixed_scaled_u128(number.abs(), precision)?;
    Some(if let Ok(value) = u64::try_from(scaled) {
        write_fixed_scaled_u64(value, precision, negative, buf)
    } else {
        write_fixed_scaled_u128(scaled, precision, negative, buf)
    })
}

/// Recognizes the simple fixed-float specs `f`, `F`, `.<digits>f`, and
/// `.<digits>F` whose precision fits the exact integer renderer, returning
/// the effective precision (default 6).
#[inline]
fn simple_fixed_float_spec(bytes: &[u8]) -> Option<usize> {
    let (start, explicit) = if bytes.first() == Some(&b'.') {
        (1, true)
    } else {
        (0, false)
    };
    let mut i = start;
    let mut precision = None;
    if explicit {
        let digits_start = i;
        let mut value = 0usize;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            value = value
                .checked_mul(10)?
                .checked_add((bytes[i] - b'0') as usize)?;
            i += 1;
        }
        if i == digits_start || value > FLOAT_FIXED_MAX_PRECISION {
            return None;
        }
        precision = Some(value);
    }
    if i + 1 != bytes.len() || !matches!(bytes[i], b'f' | b'F') {
        return None;
    }
    Some(precision.unwrap_or(6))
}

/// Minimal presentation description for direct integer specs recognized from
/// raw spec bytes: zero-padded width and radix type.
#[derive(Clone, Copy)]
struct SimpleIntSpec {
    width: Option<usize>,
    ty: u8,
}

/// Recognizes the simple integer specs `d`, `b`, `o`, `x`, `X` and their
/// zero-padded fixed-width forms (`0` + digits + optional type) without
/// parsing the full mini-language.
#[inline]
fn simple_int_spec(bytes: &[u8]) -> Option<SimpleIntSpec> {
    let first = *bytes.first()?;
    if bytes.len() == 1 {
        return match first {
            b'd' | b'b' | b'o' | b'x' | b'X' => Some(SimpleIntSpec {
                width: None,
                ty: first,
            }),
            b'0' => Some(SimpleIntSpec {
                width: None,
                ty: b'd',
            }),
            _ => None,
        };
    }
    if first != b'0' {
        return None;
    }
    let mut i = 1;
    let digits_start = i;
    let mut width = 0usize;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        width = width
            .checked_mul(10)?
            .checked_add((bytes[i] - b'0') as usize)?;
        i += 1;
    }
    let width = if i > digits_start { Some(width) } else { None };
    if width.is_some_and(|width| width > 64) {
        return None;
    }
    if i >= bytes.len() {
        return Some(SimpleIntSpec { width, ty: b'd' });
    }
    if i + 1 != bytes.len() {
        return None;
    }
    let ty = match bytes[i] {
        b'd' | b'b' | b'o' | b'x' | b'X' => bytes[i],
        _ => return None,
    };
    Some(SimpleIntSpec { width, ty })
}

/// Renders an immediate `int` for a [`SimpleIntSpec`] into the tail of `buf`,
/// returning the filled range.
#[inline]
fn write_simple_int(buf: &mut [u8; 72], number: i64, spec: SimpleIntSpec) -> (usize, usize) {
    let mut pos = buf.len();
    let mut remaining = number.unsigned_abs();
    if remaining == 0 {
        pos -= 1;
        buf[pos] = b'0';
    } else {
        match spec.ty {
            b'b' => {
                while remaining != 0 {
                    let digit = (remaining & 1) as u8;
                    remaining >>= 1;
                    pos -= 1;
                    buf[pos] = b'0' + digit;
                }
            }
            b'o' => {
                while remaining != 0 {
                    let digit = (remaining & 7) as u8;
                    remaining >>= 3;
                    pos -= 1;
                    buf[pos] = b'0' + digit;
                }
            }
            b'x' => {
                const HEX: &[u8; 16] = b"0123456789abcdef";
                while remaining != 0 {
                    let digit = (remaining & 15) as usize;
                    remaining >>= 4;
                    pos -= 1;
                    buf[pos] = HEX[digit];
                }
            }
            b'X' => {
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                while remaining != 0 {
                    let digit = (remaining & 15) as usize;
                    remaining >>= 4;
                    pos -= 1;
                    buf[pos] = HEX[digit];
                }
            }
            _ => {
                while remaining != 0 {
                    let digit = (remaining % 10) as u8;
                    remaining /= 10;
                    pos -= 1;
                    buf[pos] = b'0' + digit;
                }
            }
        }
    }
    let digits_start = pos;
    let negative = number < 0;
    let prefix_len = usize::from(negative);
    let digit_len = buf.len() - digits_start;
    let body_len = prefix_len + digit_len;
    let total = spec.width.unwrap_or(0).max(body_len);
    let start = buf.len() - total;
    if negative {
        buf[start] = b'-';
    }
    if total > body_len {
        buf[start + prefix_len..digits_start].fill(b'0');
    }
    (start, buf.len())
}

/// Renders a finite plain `float` directly into the builder buffer for the
/// simple fixed-decimal and shortest-repr shapes.
fn write_float_direct(out: &mut String, number: f64, spec: &Spec) {
    let negative = number.is_sign_negative() && !number.is_nan();
    match spec.ty {
        Some('f' | 'F') => {
            let precision = spec.precision.unwrap_or(6);
            let mut buf = [0u8; FLOAT_FIXED_BUF];
            if let Some((start, end)) = render_fixed_decimal(number, precision, &mut buf) {
                push_ascii(out, &buf[start..end]);
                return;
            }
            if negative {
                out.push('-');
            }
            // Same Rust primitive as `fixed_decimal`, so rounding is identical.
            let _ = write!(out, "{:.*}", precision, number.abs());
        }
        _ => {
            if negative {
                out.push('-');
            }
            out.push_str(&value::format_float(number.abs()));
        }
    }
}

/// Decodes and formats one f-string field, appending it to a string builder.
///
/// Semantics and errors are identical to [`format_value`], including user
/// `__format__`/`__str__`/`__repr__` hooks. Common simple shapes (empty spec,
/// fixed-width integer presentations, and `.Nf` fixed floats) are rendered
/// directly from the raw spec bytes; other static specs are parsed once per
/// pointer/thread and only successful parses are cached. Failed parses fall
/// back to the uncached path so hook side effects and error precedence stay at
/// their original points. The builder and value stay rooted across formatting
/// and appending, and no builder lock is held while user code runs. Returns
/// the builder, or `None` with a pending exception when the builder is
/// invalid or formatting fails.
pub(crate) fn format_append(
    builder: i64,
    value: i64,
    spec: *const u8,
    spec_len: usize,
    conversion: u8,
) -> i64 {
    let spec_missing = spec.is_null() || spec_len == 0 || spec_len > isize::MAX as usize;
    if conversion == CONVERSION_NONE {
        if spec_missing {
            if value::is_int(value) {
                let number = value >> 3;
                let mut buf = [0u8; 20];
                let start = write_decimal(number, &mut buf);
                // SAFETY: `write_decimal` fills only ASCII digits and an optional '-'.
                let text = unsafe { std::str::from_utf8_unchecked(&buf[start..]) };
                match value::str_builder_append_str(builder, text) {
                    Some(true) => return builder,
                    Some(false) => {}
                    None => return value::invalid_str_builder(),
                }
            } else if let Some(view) = value::plain_str_view(value) {
                // SAFETY: a plain `str` payload is always valid UTF-8.
                let text = unsafe { std::str::from_utf8_unchecked(view.bytes) };
                match value::str_builder_append_str(builder, text) {
                    Some(true) => return builder,
                    Some(false) => {}
                    None => return value::invalid_str_builder(),
                }
            }
        } else {
            // SAFETY: ABI contract: `spec..spec+spec_len` is readable; length checked above.
            let bytes = unsafe { std::slice::from_raw_parts(spec, spec_len) };
            if value::is_int(value) {
                if let Some(simple) = simple_int_spec(bytes) {
                    let number = value >> 3;
                    let mut buf = [0u8; 72];
                    let (start, end) = write_simple_int(&mut buf, number, simple);
                    // SAFETY: the renderer writes only ASCII digits and an optional '-'.
                    let text = unsafe { std::str::from_utf8_unchecked(&buf[start..end]) };
                    match value::str_builder_append_str(builder, text) {
                        Some(true) => return builder,
                        Some(false) => {}
                        None => return value::invalid_str_builder(),
                    }
                    return format_append_slow(builder, value, spec, spec_len, conversion);
                }
            } else if let Some(number) = value::as_plain_float(value) {
                let precision = if number.is_finite() {
                    simple_fixed_float_spec(bytes)
                } else {
                    None
                };
                if let Some(precision) = precision {
                    let mut buf = [0u8; FLOAT_FIXED_BUF];
                    if let Some((start, end)) = render_fixed_decimal(number, precision, &mut buf) {
                        // SAFETY: the renderer writes only ASCII digits, '.', and '-'.
                        let text = unsafe { std::str::from_utf8_unchecked(&buf[start..end]) };
                        match value::str_builder_append_str(builder, text) {
                            Some(true) => return builder,
                            Some(false) => {}
                            None => return value::invalid_str_builder(),
                        }
                        return format_append_slow(builder, value, spec, spec_len, conversion);
                    }
                }
            }
            if value::is_int(value) || value::as_plain_float(value).is_some() {
                if let Some(result) =
                    append_cached_spec_direct(builder, value, spec, spec_len, bytes)
                {
                    return result;
                }
            }
        }
    }
    format_append_slow(builder, value, spec, spec_len, conversion)
}

/// Tries the cached direct append path for an ASCII spec that was not one of
/// the raw simple shapes. Returns `Some(result)` when the direct path handled
/// the field, or `None` to continue on the slow path.
#[inline(never)]
fn append_cached_spec_direct(
    builder: i64,
    value: i64,
    spec: *const u8,
    spec_len: usize,
    bytes: &[u8],
) -> Option<i64> {
    if !bytes.is_ascii() {
        return None;
    }
    // SAFETY: ASCII is valid UTF-8.
    let spec_text = unsafe { std::str::from_utf8_unchecked(bytes) };
    let key = (spec as usize, spec_len);
    let parsed = match cached_spec(key, spec_text) {
        Some(parsed) => Some(parsed),
        None => match parse_spec(spec_text) {
            Ok(parsed) => {
                store_spec(key, spec_text, &parsed);
                Some(parsed)
            }
            // Malformed specs replay the slow path so error precedence and
            // user-hook behaviour stay identical.
            Err(_) => None,
        },
    };
    let parsed = parsed?;
    if value::is_int(value) {
        if !int_spec_is_direct(&parsed) {
            return None;
        }
        let number = value >> 3;
        match direct_append(builder, |out| write_int_direct(out, number, &parsed)) {
            FastAppend::Return(result) => Some(result),
            FastAppend::Fallback => None,
        }
    } else if let Some(number) = value::as_plain_float(value) {
        if !number.is_finite() || !float_spec_is_direct(&parsed) {
            return None;
        }
        match direct_append(builder, |out| write_float_direct(out, number, &parsed)) {
            FastAppend::Return(result) => Some(result),
            FastAppend::Fallback => None,
        }
    } else {
        None
    }
}

/// Cold path for [`format_append`]: validates/roots, parses or replays the
/// uncached spec path, then appends the rendered text.
#[inline(never)]
fn format_append_slow(
    builder: i64,
    value: i64,
    spec: *const u8,
    spec_len: usize,
    conversion: u8,
) -> i64 {
    if !value::is_str_builder(builder) {
        return value::invalid_str_builder();
    }
    let roots = crate::heap::root_values(&[builder, value]);
    let spec_missing = spec.is_null() || spec_len == 0 || spec_len > isize::MAX as usize;
    let spec_text: Cow<'_, str> = if spec_missing {
        Cow::Borrowed("")
    } else {
        // SAFETY: ABI contract: `spec..spec+spec_len` is readable; length checked above.
        let bytes = unsafe { std::slice::from_raw_parts(spec, spec_len) };
        match std::str::from_utf8(bytes) {
            Ok(text) => Cow::Borrowed(text),
            Err(_) => Cow::Owned(String::from_utf8_lossy(bytes).into_owned()),
        }
    };
    let key = if spec_missing {
        (0usize, 0usize)
    } else {
        (spec as usize, spec_len)
    };
    let result = match cached_spec(key, &spec_text) {
        Some(parsed) => format_value_parsed(value, &spec_text, conversion, Some(&parsed)),
        None => match parse_spec(&spec_text) {
            Ok(parsed) => {
                store_spec(key, &spec_text, &parsed);
                format_value_parsed(value, &spec_text, conversion, Some(&parsed))
            }
            // An invalid spec may be consumed by a user `__format__` hook or
            // rejected only after a conversion hook runs; replay the uncached
            // path so error order and hook side effects are unchanged.
            Err(_) => format_value(value, &spec_text, conversion),
        },
    };
    let outcome = match result {
        Ok(text) => value::str_builder_append_text(builder, text.as_ptr(), text.len()),
        Err(error) => crate::exc::raise_with_message(error.tag, &error.message),
    };
    crate::heap::release_roots(roots);
    outcome
}

/// `"template".format(args...)`.
pub(crate) fn call_format(template: &str, args: &[i64]) -> Result<String, FormatError> {
    format_template(template, args, &[])
}

/// `"template".format(args..., name=value...)`.
pub(crate) fn call_format_kw(
    template: &str,
    args: &[i64],
    named: &[(String, i64)],
) -> Result<String, FormatError> {
    format_template(template, args, named)
}

/// Shared numbering state for one `str.format` call. Nested replacement
/// fields in a format spec consume the same automatic counter as the outer
/// fields, matching CPython's `AutoNumber`.
struct FormatState<'a> {
    args: &'a [i64],
    named: &'a [(String, i64)],
    next_auto: usize,
    used_auto: bool,
    used_manual: bool,
}

/// One trailing accessor of a replacement field: `.attr` or `[item]`.
enum FieldPart {
    Attr(String),
    Item(String),
}

/// A parsed `{name[part].attr:spec!conv}` replacement field.
struct ParsedField {
    name: String,
    parts: Vec<FieldPart>,
    conversion: u8,
    spec: Option<String>,
    /// Index just past the field's closing `}`.
    end: usize,
}

fn format_template(
    template: &str,
    args: &[i64],
    named: &[(String, i64)],
) -> Result<String, FormatError> {
    // User `__format__`/`__getattr__`/`__getitem__` hooks can allocate, so
    // every supplied argument must stay reachable for the whole call.
    let mut roots_source = Vec::with_capacity(args.len() + named.len());
    roots_source.extend_from_slice(args);
    roots_source.extend(named.iter().map(|(_, value)| *value));
    let roots = crate::heap::root_values(&roots_source);
    let mut state = FormatState {
        args,
        named,
        next_auto: 0,
        used_auto: false,
        used_manual: false,
    };
    let result = format_template_inner(template, &mut state, 2);
    crate::heap::release_roots(roots);
    result
}

/// Formats one format string, expanding nested replacement fields inside
/// format specs. `depth` mirrors CPython's two-level recursion budget.
fn format_template_inner(
    template: &str,
    state: &mut FormatState<'_>,
    depth: i32,
) -> Result<String, FormatError> {
    if depth <= 0 {
        return Err(FormatError::value_error("Max string recursion exceeded"));
    }
    let chars: Vec<char> = template.chars().collect();
    let mut out = String::with_capacity(template.len() + 16);
    let mut i = 0;

    while i < chars.len() {
        match chars[i] {
            '{' => {
                if chars.get(i + 1) == Some(&'{') {
                    out.push('{');
                    i += 2;
                    continue;
                }
                let field = parse_field(&chars, i + 1)?;
                i = field.end;
                out.push_str(&render_format_field(field, state, depth)?);
            }
            '}' => {
                if chars.get(i + 1) == Some(&'}') {
                    out.push('}');
                    i += 2;
                } else {
                    return Err(FormatError::value_error(
                        "Single '}' encountered in format string",
                    ));
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    Ok(out)
}

/// Parses the replacement field starting just past its `{`.
fn parse_field(chars: &[char], start: usize) -> Result<ParsedField, FormatError> {
    // The field name runs to its first `:`, `!` or closing `}`; a bracketed
    // item may itself contain any of those characters.
    let name_start = start;
    let mut i = start;
    loop {
        let Some(&character) = chars.get(i) else {
            return Err(FormatError::value_error(
                "Single '{' encountered in format string",
            ));
        };
        match character {
            '{' => return Err(FormatError::value_error("unexpected '{' in field name")),
            '[' => {
                i += 1;
                while chars.get(i) != Some(&']') {
                    if i >= chars.len() {
                        return Err(FormatError::value_error("Missing ']' in format string"));
                    }
                    i += 1;
                }
                i += 1;
            }
            ':' | '!' | '}' => break,
            _ => i += 1,
        }
    }
    let name: String = chars[name_start..i].iter().collect();

    let conversion;
    let spec;
    let end;
    match chars[i] {
        '}' => {
            conversion = CONVERSION_NONE;
            spec = None;
            end = i + 1;
        }
        '!' => {
            let Some(&conversion_char) = chars.get(i + 1) else {
                return Err(FormatError::value_error(
                    "end of string while looking for conversion specifier",
                ));
            };
            conversion = match conversion_char {
                's' => CONVERSION_STR,
                'r' => CONVERSION_REPR,
                'a' => CONVERSION_ASCII,
                other => {
                    return Err(FormatError::value_error(format!(
                        "Unknown conversion specifier {other}"
                    )));
                }
            };
            match chars.get(i + 2) {
                Some('}') => {
                    spec = None;
                    end = i + 3;
                }
                Some(':') => {
                    let (text, next) = scan_spec(chars, i + 3)?;
                    spec = Some(text);
                    end = next;
                }
                Some(_) => {
                    return Err(FormatError::value_error(
                        "expected ':' after conversion specifier",
                    ));
                }
                None => {
                    return Err(FormatError::value_error("unmatched '{' in format spec"));
                }
            }
        }
        ':' => {
            let (text, next) = scan_spec(chars, i + 1)?;
            conversion = CONVERSION_NONE;
            spec = Some(text);
            end = next;
        }
        _ => unreachable!("field name scan stops only at ':', '!' or '}}'"),
    }

    let (name, parts) = parse_field_name(&name)?;
    Ok(ParsedField {
        name,
        parts,
        conversion,
        spec,
        end,
    })
}

/// Scans a format spec up to its balancing `}`, allowing nested fields.
fn scan_spec(chars: &[char], start: usize) -> Result<(String, usize), FormatError> {
    let mut depth = 1usize;
    let mut i = start;
    while i < chars.len() {
        match chars[i] {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    let text: String = chars[start..i].iter().collect();
                    return Ok((text, i + 1));
                }
            }
            _ => {}
        }
        i += 1;
    }
    Err(FormatError::value_error("unmatched '{' in format spec"))
}

/// Splits a field name into its first part and its `.attr`/`[item]` chain.
fn parse_field_name(name: &str) -> Result<(String, Vec<FieldPart>), FormatError> {
    let chars: Vec<char> = name.chars().collect();
    let mut i = 0;
    while i < chars.len() && chars[i] != '.' && chars[i] != '[' {
        i += 1;
    }
    let first: String = chars[..i].iter().collect();
    let mut parts = Vec::new();
    while i < chars.len() {
        match chars[i] {
            '.' => {
                i += 1;
                let start = i;
                while i < chars.len() && chars[i] != '.' && chars[i] != '[' {
                    i += 1;
                }
                if i == start {
                    return Err(FormatError::value_error("Empty attribute in format string"));
                }
                parts.push(FieldPart::Attr(chars[start..i].iter().collect()));
            }
            '[' => {
                i += 1;
                let start = i;
                while i < chars.len() && chars[i] != ']' {
                    i += 1;
                }
                if i >= chars.len() {
                    return Err(FormatError::value_error("Missing ']' in format string"));
                }
                if i == start {
                    return Err(FormatError::value_error("Empty attribute in format string"));
                }
                parts.push(FieldPart::Item(chars[start..i].iter().collect()));
                i += 1;
                if i < chars.len() && chars[i] != '.' && chars[i] != '[' {
                    return Err(FormatError::value_error(
                        "Only '.' or '[' may follow ']' in format field specifier",
                    ));
                }
            }
            _ => {
                return Err(FormatError::value_error("Invalid format field name"));
            }
        }
    }
    Ok((first, parts))
}

/// Resolves the value named by a replacement field, applying auto/manual
/// numbering and then the `[key]`/`.attr` chain.
fn resolve_format_field(
    field: &ParsedField,
    state: &mut FormatState<'_>,
) -> Result<i64, FormatError> {
    let first = field.name.as_str();
    let value = if first.is_empty() {
        if state.used_manual {
            return Err(FormatError::value_error(
                "cannot switch from manual field specification to automatic field numbering",
            ));
        }
        state.used_auto = true;
        let index = state.next_auto;
        state.next_auto += 1;
        match state.args.get(index) {
            Some(value) => *value,
            None => {
                return Err(FormatError::index_error(format!(
                    "Replacement index {index} out of range for positional args tuple"
                )));
            }
        }
    } else if first.chars().all(|c| c.is_ascii_digit()) {
        if state.used_auto {
            return Err(FormatError::value_error(
                "cannot switch from automatic field numbering to manual field specification",
            ));
        }
        state.used_manual = true;
        let index: usize = first.parse().unwrap_or(usize::MAX);
        match state.args.get(index) {
            Some(value) => *value,
            None => {
                return Err(FormatError::index_error(format!(
                    "Replacement index {index} out of range for positional args tuple"
                )));
            }
        }
    } else {
        match state.named.iter().find(|(key, _)| key.as_str() == first) {
            Some((_, value)) => *value,
            None => {
                return Err(FormatError::key_error(format!(
                    "str.format() missing named field '{first}'"
                )));
            }
        }
    };

    let mut current = value;
    for part in &field.parts {
        // Attribute/item lookups may run user code, which may allocate and
        // collect: the receiver and any temporary key must survive.
        let receiver_roots = crate::heap::root_values(&[current]);
        let before = crate::exc::pending_value();
        let result = match part {
            FieldPart::Attr(name) => {
                crate::core::methods::getattr(current, name.as_ptr(), name.len())
            }
            FieldPart::Item(raw) => {
                let key = field_item_key(raw);
                let key_roots = crate::heap::root_values(&[key]);
                let result = crate::container::subscript(current, key);
                crate::heap::release_roots(key_roots);
                result
            }
        };
        crate::heap::release_roots(receiver_roots);
        if let Some(error) = take_pending_error(before) {
            return Err(error);
        }
        current = result;
    }
    Ok(current)
}

/// Converts the text between `[` and `]` into a Python key: an integer when
/// it is all decimal digits, otherwise a string (quotes are not stripped,
/// matching CPython's `str.format`).
fn field_item_key(raw: &str) -> i64 {
    if !raw.is_empty() && raw.chars().all(|c| c.is_ascii_digit()) {
        if let Some(index) = raw.parse::<i64>().ok().and_then(value::encode_int) {
            return index;
        }
        if let Some(number) = value::bigint_from_radix(raw, 10, false) {
            return value::bigint_new(number);
        }
    }
    value::str_alloc(raw.to_string())
}

/// Renders one replacement field: resolve its value, expand a nested format
/// spec, then apply the conversion and spec.
fn render_format_field(
    field: ParsedField,
    state: &mut FormatState<'_>,
    depth: i32,
) -> Result<String, FormatError> {
    let value = resolve_format_field(&field, state)?;
    let roots = crate::heap::root_values(&[value]);
    let spec = match field.spec {
        Some(raw) if raw.contains('{') || raw.contains('}') => {
            format_template_inner(&raw, state, depth - 1)
        }
        Some(raw) => Ok(raw),
        None => Ok(String::new()),
    };
    let result = match spec {
        Ok(spec) => format_value(value, &spec, field.conversion),
        Err(error) => Err(error),
    };
    crate::heap::release_roots(roots);
    result
}

/// Consumes a pending exception raised by a user hook, returning it as a
/// [`FormatError`] and clearing the runtime exception state.
fn take_pending_error(before: i64) -> Option<FormatError> {
    let after = crate::exc::pending_value();
    if after == before {
        return None;
    }
    let error = match value::exception_data(after) {
        Some(data) => FormatError {
            tag: data.tag,
            message: crate::exc::exception_message(data),
        },
        None => FormatError::value_error("invalid format operation"),
    };
    crate::exc::clear();
    Some(error)
}

/// `"template" % rhs`.
pub(crate) fn percent_format(template: &str, rhs: i64) -> Result<String, FormatError> {
    // A tuple supplies positional arguments; every other operand is a single
    // argument. A mapping operand additionally answers `%(key)` lookups.
    let positional = value::as_tuple(rhs);
    let args: Vec<i64> = match positional {
        Some(items) => items.to_vec(),
        None => vec![rhs],
    };
    // CPython's argument cursor: a negative `arglen` marks a non-tuple
    // operand, whose one value is reused from `args[0]`.
    let tuple_len = positional.map(|items| items.len() as isize);
    let arglen = tuple_len.unwrap_or(-1);
    let mut argidx: isize = if tuple_len.is_some() { 0 } else { -2 };
    let mapping = percent_mapping(rhs);

    let chars: Vec<char> = template.chars().collect();
    let mut out = String::with_capacity(template.len() + 16);
    let mut i = 0;

    while i < chars.len() {
        if chars[i] != '%' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        if chars.get(i + 1) == Some(&'%') {
            out.push('%');
            i += 2;
            continue;
        }
        i += 1;

        // `%(key)` takes the conversion's value from the mapping instead of
        // the positional argument cursor.
        let mut named: Option<i64> = None;
        if chars.get(i) == Some(&'(') {
            let Some(mapping) = mapping else {
                return Err(FormatError::type_error("format requires a mapping"));
            };
            i += 1;
            let key_start = i;
            let mut depth = 1usize;
            while i < chars.len() {
                match chars[i] {
                    '(' => depth += 1,
                    ')' => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            if i >= chars.len() {
                return Err(FormatError::value_error("incomplete format key"));
            }
            let key: String = match chars.get(key_start..i) {
                Some(slice) => slice.iter().collect(),
                None => {
                    return Err(FormatError::value_error("incomplete format key"));
                }
            };
            i += 1; // the closing ')'
            named = Some(percent_lookup(mapping, &key)?);
        }

        let mut flags = String::new();
        while chars
            .get(i)
            .is_some_and(|c| matches!(*c, '#' | '0' | '-' | ' ' | '+'))
        {
            flags.push(chars[i]);
            i += 1;
        }
        let width;
        if chars.get(i) == Some(&'*') {
            // `%*s`-style width: the width is taken from the next positional
            // argument; a negative width implies left alignment.
            i += 1;
            let star = percent_star_argument(&mut argidx, arglen, &args)?;
            if star < 0 {
                flags.push('-');
                width = usize::try_from(star.unsigned_abs()).unwrap_or(usize::MAX);
            } else {
                width = usize::try_from(star).unwrap_or(usize::MAX);
            }
        } else {
            let width_start = i;
            while chars.get(i).is_some_and(|c| c.is_ascii_digit()) {
                i += 1;
            }
            width = chars[width_start..i]
                .iter()
                .collect::<String>()
                .parse()
                .unwrap_or(0);
        }

        let mut precision: Option<usize> = None;
        if chars.get(i) == Some(&'.') {
            i += 1;
            if chars.get(i) == Some(&'*') {
                i += 1;
                let star = percent_star_argument(&mut argidx, arglen, &args)?;
                if star >= 0 {
                    if star > i64::from(i32::MAX) {
                        return Err(FormatError::overflow_error(
                            "Python int too large to convert to C int",
                        ));
                    }
                    precision = Some(star as usize);
                }
            } else {
                let precision_start = i;
                while chars.get(i).is_some_and(|c| c.is_ascii_digit()) {
                    i += 1;
                }
                precision = Some(
                    chars[precision_start..i]
                        .iter()
                        .collect::<String>()
                        .parse()
                        .unwrap_or(0),
                );
            }
        }
        while chars.get(i).is_some_and(|c| matches!(*c, 'h' | 'l' | 'L')) {
            i += 1;
        }
        let Some(ty) = chars.get(i).copied() else {
            return Err(FormatError::value_error("incomplete format"));
        };
        i += 1;
        let type_index = i.saturating_sub(1);
        if ty == '%' {
            // A bare `%%` is handled above; a `%` reached through width or
            // precision is only a literal when no key introduced it.
            if named.is_some() {
                return Err(FormatError::value_error(format!(
                    "unsupported format character '%' (0x{:x}) at index {}",
                    '%' as u32, type_index
                )));
            }
            out.push('%');
            continue;
        }

        let arg = if let Some(named) = named {
            // The mapped value is this conversion's argument, and a later
            // positional conversion has nothing left to consume.
            argidx = -1;
            named
        } else if argidx < arglen {
            // CPython reads the item at the cursor's *old* position, then
            // advances; a non-tuple operand reuses its single value.
            let index = argidx;
            argidx += 1;
            if arglen < 0 {
                match args.first() {
                    Some(arg) => *arg,
                    None => {
                        return Err(FormatError::type_error(
                            "not enough arguments for format string",
                        ));
                    }
                }
            } else {
                match usize::try_from(index).ok().and_then(|slot| args.get(slot)) {
                    Some(arg) => *arg,
                    None => {
                        return Err(FormatError::type_error(
                            "not enough arguments for format string",
                        ));
                    }
                }
            }
        } else {
            return Err(FormatError::type_error(
                "not enough arguments for format string",
            ));
        };

        let piece = percent_piece(arg, ty, precision, type_index, &flags)?;
        out.push_str(&percent_pad(&piece, width, &flags)?);
    }

    // A mapping operand answers `%(key)` on demand and is never "converted";
    // every other operand must have been consumed by the template.
    if argidx < arglen && mapping.is_none() {
        return Err(FormatError::type_error(
            "not all arguments converted during string formatting",
        ));
    }
    Ok(out)
}

/// The mapping operand of a `%` format, mirroring CPython's
/// `PyMapping_Check(args) && !PyTuple_Check(args) && !PyUnicode_Check(args)`.
fn percent_mapping(rhs: i64) -> Option<i64> {
    if value::as_tuple(rhs).is_some() || value::as_str(rhs).is_some() {
        return None;
    }
    // A user class participates when it declares `__getitem__`; the native
    // mapping storages (`dict`, `defaultdict`, `dict` subclasses) always do.
    let getitem =
        value::as_instance(rhs).and_then(|state| value::class_lookup(state.class, "__getitem__"));
    if value::mapping_pairs(rhs).is_some()
        || matches!(getitem, Some(value::ClassEntry::Method(_, _)))
        || value::as_list(rhs).is_some()
        || value::as_bytes(rhs).is_some()
        || value::as_memoryview(rhs).is_some()
        || value::as_range(rhs).is_some()
        || value::as_match(rhs).is_some()
    {
        Some(rhs)
    } else {
        None
    }
}

/// One `%(key)` lookup: `mapping[key]` with Python's own error reporting.
fn percent_lookup(mapping: i64, key: &str) -> Result<i64, FormatError> {
    percent_lookup_value(mapping, value::str_alloc(key.to_string()))
}

/// One `%(key)` lookup with an already built key (a `str` for `str`
/// templates, `bytes` for `bytes` templates).
fn percent_lookup_value(mapping: i64, key_value: i64) -> Result<i64, FormatError> {
    // `subscript` may run user code; keep the mapping and the temporary key
    // reachable across any collection it triggers.
    let before = crate::exc::pending_value();
    let roots = crate::heap::root_values(&[mapping, key_value]);
    let item = crate::container::subscript(mapping, key_value);
    crate::heap::release_roots(roots);
    if let Some(error) = take_pending_error(before) {
        return Err(error);
    }
    Ok(item)
}

/// Python's name for a value's type in a formatting error.
///
/// User instances report their class `__qualname__` (CPython's messages use
/// the dotted local-class spelling), builtins their type name.
fn operand_type_name(arg: i64) -> String {
    value::instance_class_value(arg)
        .and_then(value::class_qualname)
        .map(str::to_string)
        .unwrap_or_else(|| value::type_name_of(arg))
}

/// The plain class name CPython's numeric conversions use.
fn operand_class_name(arg: i64) -> String {
    value::instance_class_name(arg)
        .map(str::to_string)
        .unwrap_or_else(|| value::type_name_of(arg))
}

/// Resolves the operand of `%b`/`%s` in a bytes format.
///
/// CPython calls `__bytes__` first (a property lookup that raises propagates),
/// then falls back to the buffer protocol.
fn percent_bytes_operand(arg: i64) -> Result<Vec<u8>, FormatError> {
    if value::as_instance(arg).is_some() || value::as_class(arg).is_some() {
        let getter = crate::core::methods::getattr(arg, b"__bytes__".as_ptr(), "__bytes__".len());
        if exc::pending() {
            if exc::pending_tag() == i64::from(exc::ATTRIBUTE_ERROR) {
                exc::clear();
            } else {
                return Err(pending_format_error());
            }
        } else {
            let result = crate::core::builtins::call(getter, 0, std::ptr::null());
            if exc::pending() {
                return Err(pending_format_error());
            }
            return match value::as_bytes(result) {
                Some(bytes) if value::as_bytearray(result).is_none() => Ok(bytes.to_vec()),
                _ => Err(FormatError::type_error("__bytes__ returned non-bytes")),
            };
        }
    }
    match crate::core::methods::bytes_like_bytes(arg) {
        Ok(Some(bytes)) => Ok(bytes),
        Ok(None) => Err(FormatError::type_error(format!(
            "%b requires a bytes-like object, or an object that implements \
             __bytes__, not '{}'",
            operand_type_name(arg)
        ))),
        Err(_) => Err(pending_format_error()),
    }
}

/// Captures the currently pending Python exception as a [`FormatError`].
fn pending_format_error() -> FormatError {
    let tag = u32::try_from(exc::pending_tag()).unwrap_or(exc::TYPE_ERROR);
    let message = value::to_string(exc::pending_value());
    exc::clear();
    FormatError { tag, message }
}

/// `b"template" % rhs`: CPython's printf-style formatting over bytes.
///
/// The template and the result are bytes. `%b` (and its `%s` alias) insert a
/// bytes-like object, `%a` inserts the ASCII `repr` encoded as UTF-8, `%c`
/// inserts one byte from an int in `range(256)` or a one-byte bytes-like
/// object, and the numeric conversions match [`percent_format`]. Width and
/// precision are byte counts; a `*` consumes an argument like CPython.
pub(crate) fn bytes_percent_format(template: &[u8], rhs: i64) -> Result<Vec<u8>, FormatError> {
    // The operand model matches the `str` path: a tuple supplies positional
    // arguments, every other operand is a single argument, and a mapping
    // answers `%(key)` lookups.
    let positional = value::as_tuple(rhs);
    let args: Vec<i64> = match positional {
        Some(items) => items.to_vec(),
        None => vec![rhs],
    };
    let tuple_len = positional.map(|items| items.len() as isize);
    let arglen = tuple_len.unwrap_or(-1);
    let mut argidx: isize = if tuple_len.is_some() { 0 } else { -2 };
    // CPython's bytes formatting does not treat bytes-like operands as
    // mappings, even though they expose an item protocol elsewhere.
    let mapping = if value::as_bytes(rhs).is_some() {
        None
    } else {
        percent_mapping(rhs)
    };

    let mut out = Vec::with_capacity(template.len() + 16);
    let mut i = 0;

    while i < template.len() {
        if template[i] != b'%' {
            out.push(template[i]);
            i += 1;
            continue;
        }
        if template.get(i + 1) == Some(&b'%') {
            out.push(b'%');
            i += 2;
            continue;
        }
        i += 1;

        // `%(key)` takes the conversion's value from the mapping; keys are
        // bytes for a bytes template.
        let mut named: Option<i64> = None;
        if template.get(i) == Some(&b'(') {
            let Some(mapping) = mapping else {
                return Err(FormatError::type_error("format requires a mapping"));
            };
            i += 1;
            let key_start = i;
            let mut depth = 1usize;
            while i < template.len() {
                match template[i] {
                    b'(' => depth += 1,
                    b')' => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            if i >= template.len() {
                return Err(FormatError::value_error("incomplete format key"));
            }
            let key = value::bytes_from_slice(&template[key_start..i]);
            i += 1; // the closing ')'
            named = Some(percent_lookup_value(mapping, key)?);
        }

        let mut flags = String::new();
        while template
            .get(i)
            .is_some_and(|c| matches!(*c, b'#' | b'0' | b'-' | b' ' | b'+'))
        {
            flags.push(template[i] as char);
            i += 1;
        }

        let mut width = 0usize;
        if template.get(i) == Some(&b'*') {
            i += 1;
            let star = percent_star_argument(&mut argidx, arglen, &args)?;
            if star < 0 {
                flags.push('-');
                width = usize::try_from(star.unsigned_abs()).unwrap_or(usize::MAX);
            } else {
                width = usize::try_from(star).unwrap_or(usize::MAX);
            }
        } else {
            while i < template.len() && template[i].is_ascii_digit() {
                width = width
                    .saturating_mul(10)
                    .saturating_add((template[i] - b'0') as usize);
                i += 1;
            }
        }

        let mut precision: Option<usize> = None;
        if template.get(i) == Some(&b'.') {
            i += 1;
            if template.get(i) == Some(&b'*') {
                i += 1;
                let star = percent_star_argument(&mut argidx, arglen, &args)?;
                if star >= 0 {
                    // CPython converts `*` precision to a C int and rejects
                    // anything larger with OverflowError.
                    if star > i64::from(i32::MAX) {
                        return Err(FormatError::overflow_error(
                            "Python int too large to convert to C int",
                        ));
                    }
                    precision = Some(star as usize);
                }
            } else {
                let mut value = 0usize;
                while i < template.len() && template[i].is_ascii_digit() {
                    value = value
                        .saturating_mul(10)
                        .saturating_add((template[i] - b'0') as usize);
                    i += 1;
                }
                precision = Some(value);
            }
        }
        while template
            .get(i)
            .is_some_and(|c| matches!(*c, b'h' | b'l' | b'L'))
        {
            i += 1;
        }
        let Some(&type_byte) = template.get(i) else {
            return Err(FormatError::value_error("incomplete format"));
        };
        let type_index = i;
        i += 1;
        let ty = type_byte as char;
        if ty == '%' {
            if named.is_some() {
                return Err(FormatError::value_error(format!(
                    "unsupported format character '%' (0x{:x}) at index {type_index}",
                    '%' as u32
                )));
            }
            out.push(b'%');
            continue;
        }

        let arg = if let Some(named) = named {
            // The mapped value is this conversion's argument; a later
            // positional conversion has nothing left to consume.
            argidx = -1;
            named
        } else {
            percent_argument(&mut argidx, arglen, &args)?
        };

        match ty {
            's' | 'b' => {
                let body = percent_bytes_operand(arg)?;
                let body = match precision {
                    Some(precision) => &body[..body.len().min(precision)],
                    None => body.as_slice(),
                };
                out.extend_from_slice(&percent_pad_bytes(body, width, &flags)?);
            }
            'a' => {
                let mut body = ascii_repr(&value::repr(arg)).into_bytes();
                if let Some(precision) = precision {
                    body.truncate(body.len().min(precision));
                }
                out.extend_from_slice(&percent_pad_bytes(&body, width, &flags)?);
            }
            'c' => {
                let body: Vec<u8> = if let Some(number) = value::as_integer(arg) {
                    let byte = u8::try_from(number).map_err(|_| {
                        FormatError::value_error(
                            "%c requires an integer in range(256) or a single byte",
                        )
                    })?;
                    vec![byte]
                } else {
                    match crate::core::methods::bytes_like_bytes(arg) {
                        Ok(Some(bytes)) if bytes.len() == 1 => bytes,
                        _ => {
                            return Err(FormatError::type_error(format!(
                                "%c requires an integer in range(256) or a single byte, not {}",
                                operand_type_name(arg)
                            )))
                        }
                    }
                };
                out.extend_from_slice(&percent_pad_bytes(&body, width, &flags)?);
            }
            'd' | 'i' | 'u' | 'o' | 'x' | 'X' | 'e' | 'E' | 'f' | 'F' | 'g' | 'G' => {
                let piece = percent_piece(arg, ty, precision, type_index, &flags)?;
                out.extend_from_slice(percent_pad(&piece, width, &flags)?.as_bytes());
            }
            other => {
                return Err(FormatError::value_error(format!(
                    "unsupported format character '{other}' (0x{:x}) at index {type_index}",
                    other as u32
                )));
            }
        }
    }

    // A mapping operand answers `%(key)` on demand and is never "converted";
    // every other operand must have been consumed by the template.
    if argidx < arglen && mapping.is_none() {
        return Err(FormatError::type_error(
            "not all arguments converted during bytes formatting",
        ));
    }
    Ok(out)
}

/// Reads the next positional `%` argument, mirroring CPython's cursor: a
/// non-tuple operand (`arglen < 0`) reuses its single value once.
fn percent_argument(argidx: &mut isize, arglen: isize, args: &[i64]) -> Result<i64, FormatError> {
    if *argidx >= arglen {
        return Err(FormatError::type_error(
            "not enough arguments for format string",
        ));
    }
    let index = *argidx;
    *argidx += 1;
    let found = if arglen < 0 {
        args.first().copied()
    } else {
        usize::try_from(index)
            .ok()
            .and_then(|slot| args.get(slot))
            .copied()
    };
    found.ok_or_else(|| FormatError::type_error("not enough arguments for format string"))
}

/// Reads the argument consumed by a `*` width or precision.
fn percent_star_argument(
    argidx: &mut isize,
    arglen: isize,
    args: &[i64],
) -> Result<i64, FormatError> {
    let arg = percent_argument(argidx, arglen, args)?;
    value::as_integer(arg).ok_or_else(|| FormatError::type_error("* wants int"))
}

/// `MemoryError` for a width that cannot be allocated, like CPython's failed
/// padding allocation (`b'%*b' % (sys.maxsize, b'x')`).
fn padding_memory_error() -> FormatError {
    FormatError {
        tag: crate::exc::MEMORY_ERROR,
        message: String::new(),
    }
}

/// Applies width and the `-` flag to raw bytes; the `0` flag does not pad
/// strings, matching CPython.
fn percent_pad_bytes(body: &[u8], width: usize, flags: &str) -> Result<Vec<u8>, FormatError> {
    if width <= body.len() {
        return Ok(body.to_vec());
    }
    let padding = width - body.len();
    let mut out = Vec::new();
    if out.try_reserve_exact(width).is_err() {
        return Err(padding_memory_error());
    }
    if flags.contains('-') {
        out.extend_from_slice(body);
        out.resize(width, b' ');
    } else {
        out.resize(padding, b' ');
        out.extend_from_slice(body);
    }
    Ok(out)
}

// Native value formatting

fn format_native(
    value: i64,
    spec_text: &str,
    parsed: Option<&Spec>,
) -> Result<String, FormatError> {
    // Instance-like values (class instances and user exception instances)
    // dispatch through their class's `__format__`. The native
    // `object.__format__` slot is skipped here: calling it would route back
    // through `format()` and recurse.
    if let Some(class) = value::instance_class_value(value) {
        return match value::class_lookup(class, "__format__") {
            Some(value::ClassEntry::Method(_, function))
                if value::function_native_name(function) == Some("__object_format__") =>
            {
                format_other(value, spec_text)
            }
            Some(value::ClassEntry::Method(kind, function)) => {
                call_user_format(value, class, kind, function, spec_text)
            }
            Some(value::ClassEntry::Attr(function)) if value::as_function(function).is_some() => {
                call_user_format(
                    value,
                    class,
                    hydro_ir::MethodKind::Normal,
                    function,
                    spec_text,
                )
            }
            _ => format_other(value, spec_text),
        };
    }

    if let Some(data) = value::as_complex(value) {
        let (real, imag) = (data.real, data.imag);
        return format_complex(real, imag, spec_text, parsed);
    }

    if value::is_special(value) {
        return match value >> 3 {
            // `False`/`True`: an empty spec renders the name, any other spec
            // formats the underlying integer.
            1 | 2 => {
                let spec = resolve_spec(parsed, spec_text, "bool")?;
                if spec.is_empty() {
                    Ok(value::to_string(value))
                } else if spec.ty == Some('s') {
                    Err(unknown_code('s', "bool"))
                } else {
                    format_int(value::as_integer(value).unwrap_or(0), spec.as_ref(), "bool")
                }
            }
            _ => format_other(value, spec_text),
        };
    }
    if value::is_int(value) {
        let spec = resolve_spec(parsed, spec_text, "int")?;
        return format_int(value >> 3, spec.as_ref(), "int");
    }
    if let Some(number) = value::as_bigint(value) {
        let spec = resolve_spec(parsed, spec_text, "int")?;
        return format_bigint(number, spec.as_ref());
    }
    if let Some(f) = value::as_float(value) {
        let spec = resolve_spec(parsed, spec_text, "float")?;
        return format_float_value(f, spec.as_ref());
    }
    if let Some(s) = value::as_str(value) {
        let spec = resolve_spec(parsed, spec_text, "str")?;
        return format_text(s, spec.as_ref());
    }
    format_other(value, spec_text)
}

/// Calls a user class's `__format__` with the raw spec text, checking the
/// returned value's type. The method resolved on the type is invoked directly
/// (CPython's `PyObject_Format` looks `__format__` up on `type(value)`, so an
/// instance attribute of the same name must not shadow it), and calling it
/// directly also keeps formatting from re-entering this dispatcher.
fn call_user_format(
    value: i64,
    class: i64,
    kind: hydro_ir::MethodKind,
    function: i64,
    spec_text: &str,
) -> Result<String, FormatError> {
    let receiver_roots = crate::heap::root_values(&[value]);
    let spec_value = value::str_alloc(spec_text.to_string());
    let spec_roots = crate::heap::root_values(&[spec_value]);
    let before = crate::exc::pending_value();
    let args = [spec_value];
    let result = if !value::function_signature(function).is_empty()
        && value::function_full_entry(function) != 0
    {
        crate::core::methods::call_user_method(
            value,
            class,
            kind,
            function,
            "__format__",
            &args,
            &[],
        )
    } else {
        let call_args = [value, spec_value];
        crate::core::builtins::call(function, call_args.len(), call_args.as_ptr())
    };
    crate::heap::release_roots(spec_roots);
    crate::heap::release_roots(receiver_roots);
    if let Some(error) = take_pending_error(before) {
        return Err(error);
    }
    match value::as_str(result) {
        Some(text) => Ok(text.to_string()),
        None => Err(FormatError::type_error("__format__ must return a str")),
    }
}

/// `object.__format__` semantics: the empty spec renders `str(value)`; any
/// other spec is unsupported.
fn format_other(value: i64, spec_text: &str) -> Result<String, FormatError> {
    if spec_text.is_empty() {
        // `str(value)` may run a user `__str__`, which can allocate.
        let roots = crate::heap::root_values(&[value]);
        let text = value::to_string(value);
        crate::heap::release_roots(roots);
        return Ok(text);
    }
    let type_name = value::instance_class_name(value).unwrap_or_else(|| value::type_name(value));
    Err(FormatError::type_error(format!(
        "unsupported format string passed to {type_name}.__format__"
    )))
}

fn format_text(text: &str, spec: &Spec) -> Result<String, FormatError> {
    if let Some(ty) = spec.ty {
        if ty != 's' {
            return Err(unknown_code(ty, "str"));
        }
    }
    if spec.sign.is_some() {
        return Err(FormatError::value_error(
            "Sign not allowed in string format specifier",
        ));
    }
    if spec.alternate {
        return Err(FormatError::value_error(
            "Alternate form (#) not allowed in string format specifier",
        ));
    }
    if let Some(separator) = spec.grouping.separator() {
        return Err(FormatError::value_error(format!(
            "Cannot specify '{separator}' with 's'."
        )));
    }
    if spec.align == Some('=') {
        return Err(FormatError::value_error(
            "'=' alignment not allowed in string format specifier",
        ));
    }

    let body: String = match spec.precision {
        Some(precision) => text.chars().take(precision).collect(),
        None => text.to_string(),
    };
    pad("", &body, "", spec, '<', false)
}

/// CPython validates the thousands separator against the presentation type
/// while parsing the spec, before dispatching on the type.
fn validate_grouping(spec: &Spec, ty: char) -> Result<(), FormatError> {
    let Some(separator) = spec.grouping.separator() else {
        return Ok(());
    };
    let allowed = match ty {
        '\0' | 'd' | 'e' | 'E' | 'f' | 'F' | 'g' | 'G' | '%' => true,
        // PEP 515 allows underscores in binary/octal/hex.
        'b' | 'o' | 'x' | 'X' => separator == '_',
        _ => false,
    };
    if allowed {
        Ok(())
    } else {
        Err(FormatError::value_error(format!(
            "Cannot specify '{separator}' with '{ty}'."
        )))
    }
}

/// Applies an integer presentation's grouping, inserting zero fill into the
/// digits first when CPython's zero-fill rule applies.
fn group_integer_body(body: String, spec: &Spec, ty: char, prefix_len: usize) -> String {
    if spec.grouping == Grouping::None {
        return body;
    }
    // Decimal groups every three digits; PEP 515 uses four for b/o/x/X.
    let group_width = if ty == 'd' { 3 } else { 4 };
    let body = if spec.zero_fill_equals() {
        match spec.width {
            Some(width) => zero_pad_grouped_digits(&body, prefix_len, width, group_width),
            None => body,
        }
    } else {
        body
    };
    match spec.grouping {
        Grouping::None => body,
        Grouping::Comma => group_int(&body, ','),
        Grouping::Underscore => group_digits(&body, '_', group_width),
    }
}

fn format_int(number: i64, spec: &Spec, type_name: &str) -> Result<String, FormatError> {
    let ty = spec.ty.unwrap_or('d');
    validate_grouping(spec, ty)?;

    // Integers accept the float presentation types.
    if matches!(ty, 'e' | 'E' | 'f' | 'F' | 'g' | 'G' | '%') {
        return format_float_value(number as f64, spec);
    }
    if ty == 'c' {
        if spec.sign.is_some() || spec.precision.is_some() {
            return Err(FormatError::value_error(
                "invalid format specifier for character format",
            ));
        }
        let Some(character) = u32::try_from(number)
            .ok()
            .and_then(value::code_to_storage_char)
        else {
            return Err(FormatError::value_error(
                "character code out of range for 'c' format",
            ));
        };
        let mut text_spec = spec.clone();
        text_spec.ty = None;
        return format_text(&character.to_string(), &text_spec);
    }
    if !matches!(ty, 'd' | 'b' | 'o' | 'x' | 'X') {
        return Err(unknown_code(ty, type_name));
    }
    if spec.precision.is_some() {
        return Err(FormatError::value_error(
            "Precision not allowed in integer format specifier",
        ));
    }
    let negative = number < 0;
    let magnitude = number.unsigned_abs();
    let body = match ty {
        'b' => format!("{magnitude:b}"),
        'o' => format!("{magnitude:o}"),
        'x' => format!("{magnitude:x}"),
        'X' => format!("{magnitude:X}"),
        _ => magnitude.to_string(),
    };
    let base_prefix = match ty {
        'b' if spec.alternate => "0b",
        'o' if spec.alternate => "0o",
        'x' if spec.alternate => "0x",
        'X' if spec.alternate => "0X",
        _ => "",
    };
    let sign = if negative {
        "-"
    } else {
        match spec.sign {
            Some('+') => "+",
            Some(' ') => " ",
            _ => "",
        }
    };
    let prefix = format!("{sign}{base_prefix}");
    let body = group_integer_body(body, spec, ty, prefix.chars().count());
    pad(&prefix, &body, "", spec, '>', true)
}

/// Formats an arbitrary-precision integer. Only the integer presentation
/// types (`b c d o x X`) are computed exactly; the float presentation types
/// fall back to the float path when the value fits an `f64`.
fn format_bigint(number: &num_bigint::BigInt, spec: &Spec) -> Result<String, FormatError> {
    let ty = spec.ty.unwrap_or('d');
    validate_grouping(spec, ty)?;
    if matches!(ty, 'e' | 'E' | 'f' | 'F' | 'g' | 'G' | '%') {
        let Some(as_float) = value::bigint_to_f64(number) else {
            return Err(FormatError::value_error(
                "int too large to convert to float",
            ));
        };
        return format_float_value(as_float, spec);
    }
    if ty == 'c' {
        if spec.sign.is_some() || spec.precision.is_some() {
            return Err(FormatError::value_error(
                "invalid format specifier for character format",
            ));
        }
        let Some(character) = u32::try_from(number)
            .ok()
            .and_then(value::code_to_storage_char)
        else {
            return Err(FormatError::value_error(
                "character code out of range for 'c' format",
            ));
        };
        let mut text_spec = spec.clone();
        text_spec.ty = None;
        return format_text(&character.to_string(), &text_spec);
    }
    if !matches!(ty, 'd' | 'b' | 'o' | 'x' | 'X') {
        return Err(unknown_code(ty, "int"));
    }
    if spec.precision.is_some() {
        return Err(FormatError::value_error(
            "Precision not allowed in integer format specifier",
        ));
    }
    let negative = number.sign() == num_bigint::Sign::Minus;
    let radix = match ty {
        'b' => 2,
        'o' => 8,
        'x' | 'X' => 16,
        _ => 10,
    };
    let mut body = number.magnitude().to_str_radix(radix);
    if ty == 'X' {
        body.make_ascii_uppercase();
    }
    let base_prefix = match ty {
        'b' if spec.alternate => "0b",
        'o' if spec.alternate => "0o",
        'x' if spec.alternate => "0x",
        'X' if spec.alternate => "0X",
        _ => "",
    };
    let sign = if negative {
        "-"
    } else {
        match spec.sign {
            Some('+') => "+",
            Some(' ') => " ",
            _ => "",
        }
    };
    let prefix = format!("{sign}{base_prefix}");
    let body = group_integer_body(body, spec, ty, prefix.chars().count());
    pad(&prefix, &body, "", spec, '>', true)
}

fn format_float_value(number: f64, spec: &Spec) -> Result<String, FormatError> {
    // Rust's `f64` formatter panics ("Formatting argument out of range") for
    // precisions above `u16::MAX`. CPython can render them, but no Python code
    // may make Hydro abort: report the overflow the `%` protocol expects.
    let ty = spec.ty.unwrap_or('\0');
    if spec
        .precision
        .is_some_and(|precision| precision > u16::MAX as usize && !matches!(ty, 'f' | 'F' | '%'))
    {
        return Err(FormatError::overflow_error("precision too big"));
    }
    validate_grouping(spec, ty)?;
    if !matches!(ty, '\0' | 'e' | 'E' | 'f' | 'F' | 'g' | 'G' | '%') {
        return Err(unknown_code(ty, "float"));
    }
    let upper = matches!(ty, 'E' | 'F' | 'G');
    let negative = number.is_sign_negative() && !number.is_nan();
    let magnitude = number.abs();
    let precision = spec.precision.unwrap_or(6);

    let special_suffix = if ty == '%' { "%" } else { "" };
    let (body, suffix) = if number.is_nan() {
        (
            if upper {
                "NAN".to_string()
            } else {
                "nan".to_string()
            },
            special_suffix.to_string(),
        )
    } else if number.is_infinite() {
        (
            if upper {
                "INF".to_string()
            } else {
                "inf".to_string()
            },
            special_suffix.to_string(),
        )
    } else {
        match ty {
            'f' | 'F' => (fixed_decimal(magnitude, precision), String::new()),
            '%' => (fixed_decimal(magnitude * 100.0, precision), "%".to_string()),
            'e' | 'E' => (scientific(magnitude, precision, upper), String::new()),
            'g' | 'G' => (
                general(magnitude, precision, upper, spec.alternate),
                String::new(),
            ),
            _ => match spec.precision {
                Some(precision) => (
                    general(magnitude, precision, false, spec.alternate),
                    String::new(),
                ),
                None => (value::format_float(magnitude), String::new()),
            },
        }
    };
    let body = match spec.grouping {
        Grouping::None => body,
        Grouping::Comma => group_number(&body, ','),
        Grouping::Underscore => group_number(&body, '_'),
    };
    let sign = if negative {
        "-"
    } else {
        match spec.sign {
            Some('+') => "+",
            Some(' ') => " ",
            _ => "",
        }
    };
    let prefix = sign.to_string();
    pad(&prefix, &body, &suffix, spec, '>', true)
}

/// CPython's `complex.__format__` (`format_complex_internal`).
///
/// The real and imaginary components share the float formatter; only the
/// imaginary sign, the optional parentheses and whole-value padding are
/// complex-specific.
fn format_complex(
    real: f64,
    imag: f64,
    spec_text: &str,
    parsed: Option<&Spec>,
) -> Result<String, FormatError> {
    if spec_text.is_empty() {
        return Ok(crate::core::builtins::complex_repr_text(real, imag));
    }
    let spec = resolve_spec(parsed, spec_text, "complex")?;
    if spec.fill == '0' || spec.zero {
        return Err(FormatError::value_error(
            "Zero padding is not allowed in complex format specifier",
        ));
    }
    if spec.align == Some('=') {
        return Err(FormatError::value_error(
            "'=' alignment flag is not allowed in complex format specifier",
        ));
    }
    if let Some(ty) = spec.ty {
        if !matches!(ty, 'e' | 'E' | 'f' | 'F' | 'g' | 'G' | 'n') {
            return Err(unknown_code(ty, "complex"));
        }
    }

    // With no presentation type, CPython omits a non-negative-zero real
    // component and wraps the remaining pair in parentheses; explicit float
    // presentation types always show both components without parentheses.
    let skip_re = spec.ty.is_none() && real == 0.0 && !real.is_sign_negative();
    let add_parens = spec.ty.is_none() && !skip_re;

    let mut component_spec = spec.as_ref().clone();
    component_spec.fill = ' ';
    component_spec.align = None;
    component_spec.width = None;
    component_spec.zero = false;
    if component_spec.ty == Some('n') {
        // The C locale's `n` presentation is `g`; grouping is preserved.
        component_spec.ty = Some('g');
    }

    let render = |number: f64, sign: Option<char>| -> Result<String, FormatError> {
        let mut part_spec = component_spec.clone();
        part_spec.sign = sign;
        let mut rendered = format_float_value(number, &part_spec)?;
        // Type `None` without a precision uses the shortest repr-like form;
        // CPython drops the trailing `.0` from integral components.
        if part_spec.ty.is_none() && part_spec.precision.is_none() {
            if let Some(stripped) = rendered.strip_suffix(".0") {
                rendered = stripped.to_string();
            }
        }
        // `#` guarantees a decimal point, including for paths that omit it
        // (integral repr-like components, `#.0f`, `#.0e`).
        if part_spec.alternate && number.is_finite() {
            rendered = ensure_decimal_point(rendered);
        }
        Ok(rendered)
    };

    let mut body = String::new();
    if add_parens {
        body.push('(');
    }
    if !skip_re {
        body.push_str(&render(real, spec.sign)?);
    }
    // CPython always gives the imaginary part an explicit sign when the real
    // part is present; when only the imaginary part is shown it follows the
    // requested sign option.
    let imag_sign = if skip_re { spec.sign } else { Some('+') };
    body.push_str(&render(imag, imag_sign)?);
    body.push('j');
    if add_parens {
        body.push(')');
    }
    pad("", &body, "", spec.as_ref(), '>', true)
}

/// Inserts the decimal point `#` requests when a rendered float component
/// lacks one (`1` -> `1.`, `1e+20` -> `1.e+20`), keeping its sign prefix.
fn ensure_decimal_point(text: String) -> String {
    if text.contains('.') {
        return text;
    }
    let sign_len = if text
        .as_bytes()
        .first()
        .is_some_and(|byte| matches!(*byte, b'+' | b'-' | b' '))
    {
        1
    } else {
        0
    };
    let (sign, rest) = text.split_at(sign_len);
    let mut out = String::with_capacity(text.len() + 1);
    out.push_str(sign);
    match rest.find(['e', 'E']) {
        Some(index) => {
            out.push_str(&rest[..index]);
            out.push('.');
            out.push_str(&rest[index..]);
        }
        None => {
            out.push_str(rest);
            out.push('.');
        }
    }
    out
}

/// Renders `magnitude` in fixed notation with exactly `precision` fractional
/// digits.
///
/// Rust's formatter aborts for precisions above `u16::MAX`, but CPython can
/// render arbitrary precision (the official `test_format` suite asks for
/// 123456). A binary `f64` has a finite exact decimal expansion of at most
/// 1074 fractional digits, so formatting to that many places and appending
/// zeros yields the same digits while keeping the Rust precision bounded.
fn fixed_decimal(magnitude: f64, precision: usize) -> String {
    if precision <= EXACT_FRACTION_DIGITS {
        return format!("{:.*}", precision, magnitude);
    }
    let mut out = format!("{:.*}", EXACT_FRACTION_DIGITS, magnitude);
    out.extend(std::iter::repeat_n('0', precision - EXACT_FRACTION_DIGITS));
    out
}

/// Scientific notation with CPython's exponent spelling (`e+05`).
fn scientific(magnitude: f64, precision: usize, upper: bool) -> String {
    let precision = precision.min(1100);
    let raw = format!("{:.*e}", precision, magnitude);
    let (mantissa, exponent) = raw.split_once('e').unwrap_or((raw.as_str(), "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let marker = if upper { 'E' } else { 'e' };
    let sign = if exponent < 0 { '-' } else { '+' };
    format!("{mantissa}{marker}{sign}{:02}", exponent.abs())
}

/// Python's `g` presentation: significant digits with optional exponent.
fn general(magnitude: f64, precision: usize, upper: bool, alternate: bool) -> String {
    let precision = precision.clamp(1, 1100);
    let raw = format!("{:.*e}", precision - 1, magnitude);
    let (mantissa, exponent) = raw.split_once('e').unwrap_or((raw.as_str(), "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let digits: String = mantissa.chars().filter(|c| c.is_ascii_digit()).collect();
    let digits = if digits.is_empty() {
        "0".to_string()
    } else {
        digits
    };

    if exponent < -4 || exponent >= precision as i32 {
        let head = &digits[..1];
        let tail = &digits[1..];
        let mut out = String::from(head);
        let tail_trimmed = tail.trim_end_matches('0');
        if alternate || !tail_trimmed.is_empty() {
            out.push('.');
            out.push_str(if alternate { tail } else { tail_trimmed });
        }
        out.push(if upper { 'E' } else { 'e' });
        out.push(if exponent < 0 { '-' } else { '+' });
        out.push_str(&format!("{:02}", exponent.abs()));
        return out;
    }

    let int_len = exponent + 1;
    let (int_part, frac_part) = if int_len <= 0 {
        (
            "0".to_string(),
            format!("{}{}", "0".repeat((-int_len) as usize), digits),
        )
    } else if int_len as usize >= digits.len() {
        (
            format!("{}{}", digits, "0".repeat(int_len as usize - digits.len())),
            String::new(),
        )
    } else {
        (
            digits[..int_len as usize].to_string(),
            digits[int_len as usize..].to_string(),
        )
    };
    let frac_trimmed = frac_part.trim_end_matches('0');
    let mut out = int_part;
    if alternate {
        out.push('.');
        out.push_str(&frac_part);
    } else if !frac_trimmed.is_empty() {
        out.push('.');
        out.push_str(frac_trimmed);
    }
    out
}

// Padding and grouping

/// Applies fill, alignment and width.
///
/// `prefix` holds the sign and base prefix, `suffix` the percent sign. `=`
/// padding goes between the prefix and the body; `zero` only selects `=`
/// padding for numeric values (strings keep their default alignment and pad
/// with zeros, as CPython does).
fn pad(
    prefix: &str,
    body: &str,
    suffix: &str,
    spec: &Spec,
    default_align: char,
    numeric: bool,
) -> Result<String, FormatError> {
    let mut align = spec.align.unwrap_or(default_align);
    let mut fill = spec.fill;
    if spec.zero && spec.align.is_none() {
        fill = '0';
        if numeric {
            align = '=';
        }
    }
    if align == '=' && !numeric {
        return Err(FormatError::value_error(
            "'=' alignment not allowed in string format specifier",
        ));
    }

    let length = prefix.chars().count() + body.chars().count() + suffix.chars().count();
    let width = spec.width.unwrap_or(0);
    if width <= length {
        return Ok(format!("{prefix}{body}{suffix}"));
    }
    let padding = width - length;
    Ok(match align {
        '<' => format!("{prefix}{body}{suffix}{}", fill.to_string().repeat(padding)),
        '>' => format!("{}{prefix}{body}{suffix}", fill.to_string().repeat(padding)),
        '^' => {
            let left = padding / 2;
            let right = padding - left;
            format!(
                "{}{prefix}{body}{suffix}{}",
                fill.to_string().repeat(left),
                fill.to_string().repeat(right)
            )
        }
        _ => format!("{prefix}{}{body}{suffix}", fill.to_string().repeat(padding)),
    })
}

/// CPython inserts zero fill into the digits *before* adding grouping
/// separators, so the separators count toward the requested width. Given the
/// raw digit string, the rendered prefix length (sign and base prefix) and the
/// group width, return the digits with just enough leading zeros for the
/// grouped result to reach `width`.
///
/// The grouped length of `n` digits is `n + (n - 1) / group_width`. A width
/// that falls inside a group is rounded up: CPython renders
/// `format(1234, "08,d")` as `0,001,234` (length 9), not `00,001,234`.
fn zero_pad_grouped_digits(
    digits: &str,
    prefix_len: usize,
    width: usize,
    group_width: usize,
) -> String {
    let base_len = digits.len();
    let Some(target) = width.checked_sub(prefix_len) else {
        return digits.to_string();
    };
    if target <= 1 || group_width == 0 {
        return digits.to_string();
    }
    let grouped_len = |count: usize| count + count.saturating_sub(1) / group_width;
    if grouped_len(base_len) >= target {
        return digits.to_string();
    }
    // Smallest `count >= base_len` with `count + (count - 1) / group_width >=
    // target`. Writing `target = groups * (group_width + 1) + remainder`,
    // a remainder of zero needs `groups * group_width + 1` digits, and any
    // other remainder needs exactly `groups * group_width + remainder` digits.
    let step = group_width + 1;
    let groups = target / step;
    let remainder = target % step;
    let within = remainder.saturating_sub(1);
    let count = groups
        .saturating_mul(group_width)
        .saturating_add(within)
        .saturating_add(1)
        .max(base_len);
    let mut out = String::with_capacity(count);
    out.extend(std::iter::repeat_n('0', count - base_len));
    out.push_str(digits);
    out
}

/// Inserts `separator` every three digits from the right.
fn group_int(digits: &str, separator: char) -> String {
    group_digits(digits, separator, 3)
}

/// Inserts `separator` every `width` digits from the right.
fn group_digits(digits: &str, separator: char, width: usize) -> String {
    // Integer bodies may be decimal, octal or hex; hex contains `a`-`f`.
    if width == 0 || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return digits.to_string();
    }
    let mut out = String::with_capacity(digits.len() + digits.len() / width);
    let offset = digits.len() % width;
    for (index, byte) in digits.bytes().enumerate() {
        if index > 0 && (index + width - offset).is_multiple_of(width) {
            out.push(separator);
        }
        out.push(byte as char);
    }
    out
}

/// Groups the integer part of a rendered number, leaving fraction and
/// exponent untouched.
fn group_number(text: &str, separator: char) -> String {
    let exponent_at = text.find(['e', 'E']).unwrap_or(text.len());
    let (mantissa, exponent) = text.split_at(exponent_at);
    let (int_part, frac_part) = match mantissa.split_once('.') {
        Some((int_part, frac_part)) => (int_part, frac_part),
        None => (mantissa, ""),
    };
    let mut out = group_int(int_part, separator);
    if !frac_part.is_empty() {
        out.push('.');
        out.push_str(frac_part);
    }
    out.push_str(exponent);
    out
}

/// `ascii()` escaping of a `repr` string: non-ASCII characters become
/// `\xNN`, `\uNNNN` or `\U000NNNNN` escapes.
fn ascii_repr(repr: &str) -> String {
    let mut out = String::with_capacity(repr.len() + 8);
    for character in repr.chars() {
        let code = character as u32;
        if code < 0x80 {
            out.push(character);
        } else if code <= 0xff {
            out.push_str(&format!("\\x{code:02x}"));
        } else if code <= 0xffff {
            out.push_str(&format!("\\u{code:04x}"));
        } else {
            out.push_str(&format!("\\U{code:08x}"));
        }
    }
    out
}

// Percent formatting

/// One rendered `%` conversion, split so width/sign padding can be applied.
struct Piece {
    prefix: String,
    body: String,
    suffix: String,
    numeric: bool,
}

fn percent_piece(
    arg: i64,
    ty: char,
    precision: Option<usize>,
    index: usize,
    flags: &str,
) -> Result<Piece, FormatError> {
    match ty {
        's' | 'r' | 'a' => {
            let mut body = match ty {
                's' => value::to_string(arg),
                'r' => value::repr(arg),
                _ => ascii_repr(&value::repr(arg)),
            };
            if let Some(precision) = precision {
                body = body.chars().take(precision).collect();
            }
            Ok(Piece {
                prefix: String::new(),
                body,
                suffix: String::new(),
                numeric: false,
            })
        }
        'd' | 'i' | 'u' => {
            // Arbitrary-precision integers keep every digit.
            if let Some(number) = value::as_bigint(arg) {
                let mut digits = number.magnitude().to_str_radix(10);
                if let Some(precision) = precision {
                    if digits.len() < precision {
                        digits = format!("{}{digits}", "0".repeat(precision - digits.len()));
                    }
                }
                return Ok(Piece {
                    prefix: percent_prefix(number.sign() == num_bigint::Sign::Minus, flags, ""),
                    body: digits,
                    suffix: String::new(),
                    numeric: true,
                });
            }
            let number = percent_integer(arg, ty)?;
            let mut digits = number.unsigned_abs().to_string();
            if let Some(precision) = precision {
                if digits.len() < precision {
                    digits = format!("{}{digits}", "0".repeat(precision - digits.len()));
                }
            }
            Ok(Piece {
                prefix: percent_prefix(number.is_negative(), flags, ""),
                body: digits,
                suffix: String::new(),
                numeric: true,
            })
        }
        'x' | 'X' | 'o' => {
            let negative;
            let digits;
            if let Some(number) = value::as_bigint(arg) {
                // Arbitrary-precision integers keep every digit in the
                // requested radix, exactly like the `%d` branch above.
                let radix = match ty {
                    'x' | 'X' => 16,
                    _ => 8,
                };
                let mut magnitude = number.magnitude().to_str_radix(radix);
                if ty == 'X' {
                    magnitude = magnitude.to_uppercase();
                }
                negative = number.sign() == num_bigint::Sign::Minus;
                digits = magnitude;
            } else {
                let number = percent_index(arg, ty)?;
                let magnitude = number.unsigned_abs();
                digits = match ty {
                    'x' => format!("{magnitude:x}"),
                    'X' => format!("{magnitude:X}"),
                    _ => format!("{magnitude:o}"),
                };
                negative = number.is_negative();
            }
            let digits = match precision {
                Some(precision) if digits.len() < precision => {
                    format!("{}{digits}", "0".repeat(precision - digits.len()))
                }
                _ => digits,
            };
            let base_prefix = if flags.contains('#') {
                match ty {
                    'x' => "0x",
                    'X' => "0X",
                    _ => "0o",
                }
            } else {
                ""
            };
            Ok(Piece {
                prefix: percent_prefix(negative, flags, base_prefix),
                body: digits,
                suffix: String::new(),
                numeric: true,
            })
        }
        'f' | 'F' | 'e' | 'E' | 'g' | 'G' => {
            let number = percent_float(arg, ty)?;
            let precision = precision.unwrap_or(6);
            let upper = matches!(ty, 'F' | 'E' | 'G');
            let magnitude = number.abs();
            let body = if number.is_nan() {
                if upper {
                    "NAN".to_string()
                } else {
                    "nan".to_string()
                }
            } else if number.is_infinite() {
                if upper {
                    "INF".to_string()
                } else {
                    "inf".to_string()
                }
            } else {
                match ty {
                    'f' | 'F' => fixed_decimal(magnitude, precision),
                    'e' | 'E' => scientific(magnitude, precision, upper),
                    _ => general(magnitude, precision, upper, flags.contains('#')),
                }
            };
            Ok(Piece {
                prefix: percent_prefix(number.is_sign_negative() && !number.is_nan(), flags, ""),
                body,
                suffix: String::new(),
                numeric: true,
            })
        }
        'c' => {
            let body = if let Some(number) = value::as_integer(arg) {
                u32::try_from(number)
                    .ok()
                    .and_then(value::code_to_storage_char)
                    .map(|c| c.to_string())
                    .ok_or_else(|| FormatError::value_error("%c arg not in range(0x110000)"))?
            } else if let Some(text) = value::as_str(arg) {
                if text.chars().count() == 1 {
                    text.to_string()
                } else {
                    return Err(FormatError::type_error("%c requires int or char"));
                }
            } else {
                return Err(FormatError::type_error("%c requires int or char"));
            };
            Ok(Piece {
                prefix: String::new(),
                body,
                suffix: String::new(),
                numeric: false,
            })
        }
        other => Err(FormatError::value_error(format!(
            "unsupported format character '{other}' (0x{:x}) at index {index}",
            other as u32
        ))),
    }
}

fn percent_prefix(negative: bool, flags: &str, base_prefix: &str) -> String {
    let sign = if negative {
        "-"
    } else if flags.contains('+') {
        "+"
    } else if flags.contains(' ') {
        " "
    } else {
        ""
    };
    format!("{sign}{base_prefix}")
}

fn percent_integer(arg: i64, ty: char) -> Result<i64, FormatError> {
    if let Some(number) = value::as_integer(arg) {
        return Ok(number);
    }
    if let Some(number) = value::as_float(arg) {
        // CPython truncates floats for `%d`/`%i`.
        return Ok(number.trunc() as i64);
    }
    Err(FormatError::type_error(format!(
        "%{ty} format: a real number is required, not {}",
        operand_class_name(arg)
    )))
}

fn percent_index(arg: i64, ty: char) -> Result<i64, FormatError> {
    value::as_integer(arg).ok_or_else(|| {
        FormatError::type_error(format!(
            "%{ty} format: an integer is required, not {}",
            operand_class_name(arg)
        ))
    })
}

fn percent_float(arg: i64, ty: char) -> Result<f64, FormatError> {
    if let Some(number) = value::as_integer(arg) {
        return Ok(number as f64);
    }
    if let Some(number) = value::as_float(arg) {
        return Ok(number);
    }
    // CPython's float conversions (`%f`, `%e`, `%g`) report the bare
    // `must be real number` message, unlike `%d`/`%x`.
    let _ = ty;
    Err(FormatError::type_error(format!(
        "must be real number, not {}",
        operand_class_name(arg)
    )))
}

fn percent_pad(piece: &Piece, width: usize, flags: &str) -> Result<String, FormatError> {
    let length =
        piece.prefix.chars().count() + piece.body.chars().count() + piece.suffix.chars().count();
    if width <= length {
        return Ok(format!("{}{}{}", piece.prefix, piece.body, piece.suffix));
    }
    let padding = width - length;
    let fill = if piece.numeric && flags.contains('0') && !flags.contains('-') {
        '0'
    } else {
        ' '
    };
    let mut pad = String::new();
    if pad.try_reserve_exact(padding).is_err() {
        return Err(padding_memory_error());
    }
    pad.extend(std::iter::repeat_n(fill, padding));
    Ok(
        if piece.numeric && flags.contains('0') && !flags.contains('-') {
            format!("{}{}{}{}", piece.prefix, pad, piece.body, piece.suffix)
        } else if flags.contains('-') {
            format!("{}{}{}{}", piece.prefix, piece.body, piece.suffix, pad)
        } else {
            format!("{}{}{}{}", pad, piece.prefix, piece.body, piece.suffix)
        },
    )
}

#[cfg(test)]
#[allow(clippy::approx_constant)]
mod tests {
    use super::*;
    use crate::value::{self, encode_int, FALSE, NONE, TRUE};

    fn int(number: i64) -> i64 {
        encode_int(number).expect("representable")
    }

    fn float(number: f64) -> i64 {
        value::float_new(number)
    }

    fn string(text: &str) -> i64 {
        value::str_from_bytes(text.as_bytes())
    }

    fn list(items: &[i64]) -> i64 {
        value::list_new(items.to_vec())
    }

    fn tuple(items: &[i64]) -> i64 {
        value::tuple_new(items.to_vec())
    }

    fn dict(pairs: &[(i64, i64)]) -> i64 {
        value::dict_new(pairs.to_vec())
    }

    fn text(result: Result<String, FormatError>) -> String {
        result.expect("formatting must succeed")
    }

    fn error_tag(result: Result<String, FormatError>) -> u32 {
        result.expect_err("formatting must fail").tag
    }

    #[test]
    fn integer_format_matrix() {
        assert_eq!(text(format_value(int(42), "04d", 0)), "0042");
        assert_eq!(text(format_value(int(-42), "08d", 0)), "-0000042");
        assert_eq!(text(format_value(int(42), "+d", 0)), "+42");
        assert_eq!(text(format_value(int(42), " d", 0)), " 42");
        assert_eq!(text(format_value(int(255), "#x", 0)), "0xff");
        assert_eq!(text(format_value(int(255), "X", 0)), "FF");
        assert_eq!(text(format_value(int(8), "#o", 0)), "0o10");
        assert_eq!(text(format_value(int(5), "#b", 0)), "0b101");
        assert_eq!(text(format_value(int(1234567), ",d", 0)), "1,234,567");
        assert_eq!(text(format_value(int(65), "c", 0)), "A");
        assert_eq!(
            error_tag(format_value(int(5), "5s", 0)),
            crate::exc::VALUE_ERROR
        );
    }

    #[test]
    fn integer_zero_fill_with_grouping() {
        // CPython inserts the zero fill into the digits *before* adding
        // grouping separators, so the separators count toward the field width.
        // This is the shape test_ipaddress uses (`format(value, "0039_b")`).
        assert_eq!(
            text(format_value(int(0x0102_032a), "0039_b", 0)),
            "0000_0001_0000_0010_0000_0011_0010_1010"
        );
        assert_eq!(
            text(format_value(int(0), "0039_b", 0)),
            "0000_0000_0000_0000_0000_0000_0000_0000"
        );
        // Verified against CPython 3.14: the zeros are grouped with the
        // digits (`0000001000000` grouped as `01,000,000`), not prepended to
        // the already-grouped text.
        assert_eq!(text(format_value(int(1_000_000), "010,d", 0)), "01,000,000");
        assert_eq!(text(format_value(int(1234), "010_d", 0)), "00_001_234");
        assert_eq!(text(format_value(int(1234), "+010,d", 0)), "+0,001,234");
        // A width that falls inside a group rounds up to the next separator
        // boundary: CPython renders `08,d` as `0,001,234` (length 9).
        assert_eq!(text(format_value(int(1234), "08,d", 0)), "0,001,234");

        // Signs and base prefixes stay outside the digit padding.
        assert_eq!(text(format_value(int(-1234), "010,d", 0)), "-0,001,234");
        assert_eq!(text(format_value(int(-1234), "010_d", 0)), "-0_001_234");
        assert_eq!(text(format_value(int(255), "#010_x", 0)), "0x000_00ff");
        assert_eq!(text(format_value(int(-255), "#010_x", 0)), "-0x00_00ff");
        assert_eq!(text(format_value(int(-255), "#010_X", 0)), "-0X00_00FF");

        // Grouping must accept hex letters as digits, not only `0`-`9`.
        assert_eq!(text(format_value(int(0x1_a2b3), "_x", 0)), "1_a2b3");
        // test_ipaddress's IPv4 `_x` presentation: width 9, hex digits.
        assert_eq!(text(format_value(int(0x0102_032a), "09_x", 0)), "0102_032a");

        // An explicit alignment other than `=` ignores the zero flag, and an
        // explicit `=` with the default space fill never zero-pads.
        assert_eq!(
            text(format_value(int(0x0102_032a), "0>39_b", 0)),
            "000000001_0000_0010_0000_0011_0010_1010"
        );
        assert_eq!(text(format_value(int(1234), "=10,d", 0)), "     1,234");

        let big = |literal: &str| {
            value::bigint_new(literal.parse::<num_bigint::BigInt>().expect("literal"))
        };
        assert_eq!(
            text(format_value(big("16909098"), "0039_b", 0)),
            "0000_0001_0000_0010_0000_0011_0010_1010"
        );
        assert_eq!(text(format_value(big("-1234"), "010,d", 0)), "-0,001,234");
        assert_eq!(text(format_value(big("255"), "#010_x", 0)), "0x000_00ff");
    }

    #[test]
    fn bigint_format_matrix() {
        let big = |literal: &str| {
            value::bigint_new(literal.parse::<num_bigint::BigInt>().expect("literal"))
        };
        let two_100 = big("1267650600228229401496703205376");
        assert_eq!(
            text(format_value(two_100, "", 0)),
            "1267650600228229401496703205376"
        );
        assert_eq!(
            text(format_value(two_100, "d", 0)),
            "1267650600228229401496703205376"
        );
        assert_eq!(
            text(format_value(two_100, ",d", 0)),
            "1,267,650,600,228,229,401,496,703,205,376"
        );
        assert_eq!(
            text(format_value(two_100, "x", 0)),
            "10000000000000000000000000"
        );
        assert_eq!(
            text(format_value(two_100, "#x", 0)),
            "0x10000000000000000000000000"
        );
        assert_eq!(
            text(format_value(two_100, "040", 0)),
            "0000000001267650600228229401496703205376"
        );

        let negative = big("-1267650600228229401496703205376");
        assert_eq!(
            text(format_value(negative, ",d", 0)),
            "-1,267,650,600,228,229,401,496,703,205,376"
        );
        assert_eq!(
            text(format_value(negative, "+d", 0)),
            "-1267650600228229401496703205376"
        );
        assert_eq!(
            text(format_value(two_100, "#X", 0)),
            "0X10000000000000000000000000"
        );
        assert_eq!(
            error_tag(format_value(two_100, "5s", 0)),
            crate::exc::VALUE_ERROR
        );
    }

    #[test]
    fn float_format_matrix() {
        assert_eq!(text(format_value(float(3.14159), ".2f", 0)), "3.14");
        assert_eq!(text(format_value(float(-3.5), "010.2f", 0)), "-000003.50");
        assert_eq!(text(format_value(float(3.14159), ".1e", 0)), "3.1e+00");
        assert_eq!(text(format_value(float(123456.0), ".2E", 0)), "1.23E+05");
        assert_eq!(text(format_value(float(3.5), "%", 0)), "350.000000%");
        assert_eq!(text(format_value(float(3.5), ".1%", 0)), "350.0%");
        assert_eq!(text(format_value(float(123456789.0), ".3g", 0)), "1.23e+08");
        assert_eq!(text(format_value(float(0.00001234), "g", 0)), "1.234e-05");
        assert_eq!(text(format_value(float(1234.5678), ",.2f", 0)), "1,234.57");
        assert_eq!(text(format_value(float(3.0), "", 0)), "3.0");
        assert_eq!(text(format_value(float(3.14159), ".2", 0)), "3.1");
        assert_eq!(
            error_tag(format_value(float(3.5), "d", 0)),
            crate::exc::VALUE_ERROR
        );
    }

    #[test]
    fn string_and_alignment_matrix() {
        assert_eq!(text(format_value(string("abc"), ">5", 0)), "  abc");
        assert_eq!(text(format_value(string("abc"), "<5", 0)), "abc  ");
        assert_eq!(text(format_value(string("abc"), "^6", 0)), " abc  ");
        assert_eq!(text(format_value(string("abc"), ".2", 0)), "ab");
        assert_eq!(text(format_value(string("x"), "05", 0)), "x0000");
        assert_eq!(
            error_tag(format_value(string("abc"), ",", 0)),
            crate::exc::VALUE_ERROR
        );
        assert_eq!(
            error_tag(format_value(string("abc"), "+", 0)),
            crate::exc::VALUE_ERROR
        );
    }

    #[test]
    fn bool_and_container_rendering() {
        assert_eq!(text(format_value(TRUE, "", 0)), "True");
        assert_eq!(text(format_value(FALSE, "", 0)), "False");
        assert_eq!(text(format_value(TRUE, ">5", 0)), "    1");
        assert_eq!(text(format_value(TRUE, "d", 0)), "1");
        assert_eq!(text(format_value(NONE, "", 0)), "None");
        assert_eq!(text(format_value(list(&[int(1), int(2)]), "", 0)), "[1, 2]");
        assert_eq!(
            text(format_value(dict(&[(string("k"), int(1))]), "", 0)),
            "{'k': 1}"
        );
        assert_eq!(
            error_tag(format_value(list(&[int(1)]), ">5", 0)),
            crate::exc::TYPE_ERROR
        );
    }

    #[test]
    fn conversions_apply_before_the_spec() {
        assert_eq!(text(format_value(string("x"), "", 2)), "'x'");
        assert_eq!(text(format_value(string("x"), ">5", 2)), "  'x'");
        assert_eq!(text(format_value(string("é"), "", 3)), "'\\xe9'");
        assert_eq!(text(format_value(string("😀"), "", 3)), "'\\U0001f600'");
        assert_eq!(text(format_value(int(3), "", 1)), "3");
        assert_eq!(text(format_value(TRUE, "", 2)), "True");
    }

    #[test]
    fn str_format_fields() {
        assert_eq!(
            text(call_format("{} {:.1f}", &[string("a"), float(2.25)])),
            "a 2.2"
        );
        assert_eq!(
            text(call_format("{1} {0}", &[string("a"), string("b")])),
            "b a"
        );
        assert_eq!(text(call_format("{{x}} {}", &[int(1)])), "{x} 1");
        assert_eq!(text(call_format("{!r}", &[string("x")])), "'x'");
        assert_eq!(text(call_format("{!a}", &[string("é")])), "'\\xe9'");
        assert_eq!(text(call_format("{0:04d}", &[int(42)])), "0042");
        assert_eq!(text(call_format("{0} {0}", &[int(5)])), "5 5");
        assert_eq!(
            text(call_format_kw(
                "{name}: {value:04d}",
                &[],
                &[
                    ("name".to_string(), string("x")),
                    ("value".to_string(), int(7))
                ]
            )),
            "x: 0007"
        );
        assert_eq!(
            error_tag(call_format("{name}", &[int(1)])),
            crate::exc::KEY_ERROR
        );
        assert_eq!(error_tag(call_format("{}", &[])), crate::exc::INDEX_ERROR);
        assert_eq!(
            error_tag(call_format("{0} {}", &[int(1), int(2)])),
            crate::exc::VALUE_ERROR
        );
        assert_eq!(error_tag(call_format("{", &[])), crate::exc::VALUE_ERROR);
    }

    #[test]
    fn str_format_item_access() {
        // `{0[0]}` indexes the positional argument before formatting it, the
        // shape CPython's own stdlib uses (`"...".format(self.delimiters)`).
        let delimiters = tuple(&[string(":"), string(";")]);
        assert_eq!(text(call_format("foo{0[0]}bar", &[delimiters])), "foo:bar");
        assert_eq!(text(call_format("{0[1]}", &[delimiters])), ";");
        assert_eq!(text(call_format("{0[0]:>3}", &[delimiters])), "  :");
        assert_eq!(
            text(call_format("{[0]}", &[delimiters])),
            ":",
            "an automatic field may be indexed too"
        );
        let mapping = dict(&[(string("k"), string("v"))]);
        assert_eq!(text(call_format("{0[k]}", &[mapping])), "v");
        assert_eq!(
            text(call_format_kw(
                "{x[0]}",
                &[],
                &[("x".to_string(), delimiters)]
            )),
            ":"
        );
        assert_eq!(
            error_tag(call_format("{0[9]}", &[delimiters])),
            crate::exc::INDEX_ERROR
        );
    }

    #[test]
    fn percent_format_positional_cursor() {
        // Each conversion consumes the item at the cursor's current position;
        // an off-by-one here used to index past the end of the tuple.
        assert_eq!(
            text(percent_format(
                "%s:%d:%s",
                tuple(&[string("a"), int(2), string("b")])
            )),
            "a:2:b"
        );
        assert_eq!(
            text(percent_format("%s%s", tuple(&[string("a"), string("b")]))),
            "ab"
        );
        assert_eq!(text(percent_format("%s", tuple(&[string("only")]))), "only");
        assert_eq!(text(percent_format("%s", string("solo"))), "solo");
        assert_eq!(
            text(percent_format(
                "%s %(a)s",
                dict(&[(string("a"), string("m"))])
            )),
            "{'a': 'm'} m"
        );
        assert_eq!(
            error_tag(percent_format("%s %s", tuple(&[string("a")]))),
            crate::exc::TYPE_ERROR
        );
        assert_eq!(
            error_tag(percent_format("%s", tuple(&[]))),
            crate::exc::TYPE_ERROR
        );
    }

    #[test]
    fn percent_format_mapping_fields() {
        let mapping = dict(&[
            (string("a"), string("x")),
            (string("b"), int(3)),
            (string("f"), float(2.5)),
            (string("neg"), int(-255)),
        ]);
        assert_eq!(text(percent_format("%(a)s:%(b)04d", mapping)), "x:0003");
        assert_eq!(text(percent_format("%(a)s/%(a)s", mapping)), "x/x");
        assert_eq!(text(percent_format("%(a)r", mapping)), "'x'");
        assert_eq!(text(percent_format("%(a)-5s|", mapping)), "x    |");
        assert_eq!(text(percent_format("%(b)+05d", mapping)), "+0003");
        assert_eq!(text(percent_format("%(neg)#x", mapping)), "-0xff");
        assert_eq!(text(percent_format("%(f)08.2f", mapping)), "00002.50");
        assert_eq!(text(percent_format("%(f).1e", mapping)), "2.5e+00");
        assert_eq!(
            text(percent_format(
                "%()s",
                dict(&[(string(""), string("empty"))])
            )),
            "empty"
        );

        // Missing keys raise `KeyError`, non-mapping operands `TypeError`.
        assert_eq!(
            error_tag(percent_format("%(missing)s", mapping)),
            crate::exc::KEY_ERROR
        );
        assert_eq!(
            error_tag(percent_format("%(a)s", int(1))),
            crate::exc::TYPE_ERROR
        );
        assert_eq!(
            error_tag(percent_format("%(a)s", tuple(&[string("x")]))),
            crate::exc::TYPE_ERROR
        );

        // A named conversion leaves no positional argument behind.
        assert_eq!(
            error_tag(percent_format("%(a)s %s", mapping)),
            crate::exc::TYPE_ERROR
        );
        // Matches CPython: a mapping operand may go unused, a string cannot.
        assert_eq!(text(percent_format("no fields", mapping)), "no fields");
        assert_eq!(
            error_tag(percent_format("%(a)s", string("{'a': 1}"))),
            crate::exc::TYPE_ERROR
        );

        // Sequence and single-argument formatting are unchanged.
        assert_eq!(
            text(percent_format("%s:%d", tuple(&[string("x"), int(3)]))),
            "x:3"
        );
        assert_eq!(
            text(percent_format("%s", dict(&[(string("a"), string("x"))]))),
            "{'a': 'x'}"
        );
    }

    #[test]
    fn percent_format_fields() {
        assert_eq!(
            text(percent_format("%s:%d", tuple(&[string("x"), int(3)]))),
            "x:3"
        );
        assert_eq!(text(percent_format("%s", int(3))), "3");
        assert_eq!(text(percent_format("%05.2f", float(3.14159))), "03.14");
        assert_eq!(text(percent_format("%r", string("x"))), "'x'");
        assert_eq!(text(percent_format("%a", string("é"))), "'\\xe9'");
        assert_eq!(text(percent_format("%c", int(65))), "A");
        assert_eq!(text(percent_format("%c", string("x"))), "x");
        assert_eq!(text(percent_format("%%", tuple(&[]))), "%");
        assert_eq!(text(percent_format("%#x", int(255))), "0xff");
        assert_eq!(text(percent_format("%#x", int(-255))), "-0xff");
        assert_eq!(text(percent_format("%d", float(3.7))), "3");

        // Arbitrary-precision integers render every digit.
        let big = value::bigint_new("1267650600228229401496703205376".parse().unwrap());
        assert_eq!(
            text(percent_format("%d", big)),
            "1267650600228229401496703205376"
        );
        let negative_big = value::bigint_new("-123456789012345678901234567890".parse().unwrap());
        assert_eq!(
            text(percent_format("%+d", negative_big)),
            "-123456789012345678901234567890"
        );
        // `%x`/`%X`/`%o` keep every digit too (they must not fall through to
        // the machine-integer path, which rejects a BigInt).
        assert_eq!(
            text(percent_format("%x", big)),
            "10000000000000000000000000"
        );
        assert_eq!(
            text(percent_format("%X", big)),
            "10000000000000000000000000"
        );
        assert_eq!(text(percent_format("%o", int(255))), "377");
        let hex_big = value::bigint_new("1267650600228229401496703205376".parse().unwrap());
        assert_eq!(
            text(percent_format("%x", hex_big)),
            "10000000000000000000000000"
        );
        assert_eq!(
            text(percent_format(
                "%#x",
                value::bigint_new("255".parse().unwrap())
            )),
            "0xff"
        );
        assert_eq!(
            text(percent_format("%x", negative_big)),
            "-18ee90ff6c373e0ee4e3f0ad2"
        );
        assert_eq!(
            error_tag(percent_format("%s %s", tuple(&[string("a")]))),
            crate::exc::TYPE_ERROR
        );
        assert_eq!(
            error_tag(percent_format("%s", tuple(&[int(1), int(2)]))),
            crate::exc::TYPE_ERROR
        );
        assert_eq!(
            error_tag(percent_format("%d", string("x"))),
            crate::exc::TYPE_ERROR
        );
        assert_eq!(
            error_tag(percent_format("%q", int(1))),
            crate::exc::VALUE_ERROR
        );
    }

    fn bytes_value(bytes: &[u8]) -> i64 {
        value::bytes_from_slice(bytes)
    }

    fn bytes_text(result: Result<Vec<u8>, FormatError>) -> Vec<u8> {
        result.expect("bytes formatting must succeed")
    }

    fn bytes_error(result: Result<Vec<u8>, FormatError>) -> FormatError {
        result.expect_err("bytes formatting must fail")
    }

    #[test]
    fn bytes_percent_format_fields() {
        // The reported case: a bytes template with a tuple of bytes-like
        // arguments. `%s` is CPython's alias for `%b` on bytes templates.
        assert_eq!(
            bytes_text(bytes_percent_format(
                b"'%s' %s",
                tuple(&[bytes_value(b"/x"), bytes_value(b"y")])
            )),
            b"'/x' y"
        );
        // A single non-tuple operand supplies the one argument.
        assert_eq!(
            bytes_text(bytes_percent_format(b"%s", bytes_value(b"solo"))),
            b"solo"
        );
        assert_eq!(
            bytes_text(bytes_percent_format(
                b"%d %x %c %% %05d",
                tuple(&[int(42), int(255), int(65), int(7)])
            )),
            b"42 ff A % 00007"
        );
        // Width and precision count bytes.
        assert_eq!(
            bytes_text(bytes_percent_format(
                b"%10.3s|%-5b|",
                tuple(&[bytes_value(b"abcdef"), bytes_value(b"xy")])
            )),
            b"       abc|xy   |"
        );
        // `%a` is `ascii()`; `%c` also takes a one-byte bytes-like object.
        assert_eq!(
            bytes_text(bytes_percent_format(b"%a", string("é"))),
            b"'\\xe9'"
        );
        assert_eq!(
            bytes_text(bytes_percent_format(b"%c", bytes_value(b"Z"))),
            b"Z"
        );
        // `*` consumes a width argument.
        assert_eq!(
            bytes_text(bytes_percent_format(
                b"%*d|%-*s|",
                tuple(&[int(5), int(42), int(3), bytes_value(b"x")])
            )),
            b"   42|x  |"
        );
        // `%(key)` reads a bytes key from a mapping operand.
        assert_eq!(
            bytes_text(bytes_percent_format(
                b"%(x)s",
                dict(&[(bytes_value(b"x"), bytes_value(b"y"))])
            )),
            b"y"
        );
    }

    #[test]
    fn bytes_percent_format_errors() {
        // A `str` argument is not bytes-like.
        let error = bytes_error(bytes_percent_format(b"%s", string("x")));
        assert_eq!(error.tag, crate::exc::TYPE_ERROR);
        assert_eq!(
            error.message,
            "%b requires a bytes-like object, or an object that implements __bytes__, not 'str'"
        );
        // Too few positional arguments.
        let error = bytes_error(bytes_percent_format(b"%s %s", tuple(&[bytes_value(b"a")])));
        assert_eq!(error.tag, crate::exc::TYPE_ERROR);
        assert_eq!(error.message, "not enough arguments for format string");
        // `%c` rejects out-of-range integers and multi-byte objects.
        assert_eq!(
            bytes_error(bytes_percent_format(b"%c", int(300))).tag,
            crate::exc::VALUE_ERROR
        );
        assert_eq!(
            bytes_error(bytes_percent_format(b"%c", bytes_value(b"ab"))).tag,
            crate::exc::TYPE_ERROR
        );
        // A bytes operand is a single argument, never a mapping; an
        // unconverted one is an error like CPython.
        let error = bytes_error(bytes_percent_format(b"abc", bytes_value(b"x")));
        assert_eq!(error.tag, crate::exc::TYPE_ERROR);
        assert_eq!(
            error.message,
            "not all arguments converted during bytes formatting"
        );
        // `%(key)` without a mapping operand.
        let error = bytes_error(bytes_percent_format(b"%(x)s", int(1)));
        assert_eq!(error.tag, crate::exc::TYPE_ERROR);
        assert_eq!(error.message, "format requires a mapping");
    }
}
