//! `_codecs`: the built-in codecs and the codec/error-handler registries.
//!
//! Hydro's strings are UTF-8, and the runtime implements three codecs
//! natively: `utf-8`, `ascii` and `latin-1` (ISO-8859-1). Latin-1 maps every
//! byte to the code point of the same value and therefore never fails to
//! decode; ASCII rejects bytes above `0x7f` and both single-byte codecs
//! reject code points they cannot represent. Every other encoding name fails
//! with `LookupError` before any conversion happens; it is never silently
//! treated as UTF-8.
//!
//! The codec registry keeps callable search functions registered with
//! `register()` and consults them from `lookup()` after the built-in names
//! (and their aliases) are answered. Registered search functions must return
//! a 4-tuple (encode, decode, incremental encoder, incremental decoder), like
//! CPython's `CodecInfo` tuple. The built-in entries are the stateless
//! `utf_8_*`/`ascii_*`/`latin_1_*` functions; `encode`/`decode` themselves
//! take the encoding name and route to the same engines.
//!
//! The error-handler registry stores callables. `strict`, `ignore`,
//! `replace` and `surrogateescape` are built in (and can be overridden by
//! `register_error`, as in CPython). During decoding, a registered handler is
//! called with a `UnicodeDecodeError` object and must return
//! `(replacement_str, new_pos)`. Hydro's exception objects expose `args`
//! rather than `.object/.start/.end`, so the error object carries
//! `(encoding, object_repr, start, end, reason)` as its args tuple. Encoding
//! handlers accept either a `str` (encoded with the target codec, the shape
//! the runtime's own handlers use) or a `bytes` replacement, which is
//! appended verbatim as CPython's encoder protocol specifies.
//!
//! Lone surrogates are real Python code points in this runtime: a string
//! payload keeps `U+D800..U+DFFF` in a reserved private-use mirror block, and
//! `value::str_codes`/`value::str_from_codes` translate at the boundary.
//! Every codec path here uses those accessors, so `surrogateescape` maps an
//! undecodable byte `b` to code point `0xDC00 + b` (and back), `surrogatepass`
//! emits and accepts the generalized UTF-8 `ED A0..BF ..` forms, and `strict`
//! reports `UnicodeDecodeError`/`UnicodeEncodeError` with the offending span.
//!
//! `escape_encode`/`escape_decode` implement CPython's `unicode_escape`
//! subset used by the `codecs` module.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use super::ModuleDef;
use crate::builtins as core_builtins;
use crate::core::globals;
use crate::exc::{
    self, INDEX_ERROR, LOOKUP_ERROR, RUNTIME_ERROR, TYPE_ERROR, UNICODE_DECODE_ERROR,
    UNICODE_ENCODE_ERROR, UNICODE_ERROR, VALUE_ERROR,
};
use crate::heap;
use crate::iter;
use crate::ops;
use crate::value::{self, NONE};

thread_local! {
    /// Codec search functions, in registration order.
    static SEARCH_FUNCTIONS: RefCell<Vec<i64>> = const { RefCell::new(Vec::new()) };
    /// Named error handlers; later registrations replace earlier ones.
    static ERROR_HANDLERS: RefCell<Vec<(String, i64)>> = const { RefCell::new(Vec::new()) };
    /// Guards against a recursive import of `encodings` while its body is
    /// still loading and the package is not yet in `sys.modules`.
    static ENCODINGS_IMPORTING: RefCell<bool> = const { RefCell::new(false) };
    /// Whether the `encodings` package registered its search function.
    static ENCODINGS_REGISTERED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the codec registry holds no search functions besides the ones the
/// `encodings` package registers at import.
///
/// In that state a native codec's stateless entry point is exactly what the
/// Python `encodings.<name>` wrapper would call, so the hot `str.encode` path
/// may invoke it directly. A user search function may override any codec name
/// (and `test_codecs` exercises registering/unregistering them), so the fast
/// path steps aside as soon as one exists.
fn only_encodings_search_functions() -> bool {
    let encodings_registered = ENCODINGS_REGISTERED.with(std::cell::Cell::get);
    SEARCH_FUNCTIONS.with(|functions| {
        functions.borrow().len() == usize::from(encodings_registered)
    })
}

/// Imports the `encodings` package on first use.
///
/// CPython imports `encodings` during interpreter startup, which registers its
/// `search_function` with the codec registry. Hydro's codec table answers the
/// built-in names directly, but codecs implemented by the pure-Python
/// `encodings` package (`idna`, `punycode`, ...) are only reachable after that
/// package has run. Importing it lazily keeps startup cheap and matches the
/// observable CPython behaviour, where `"...".encode("idna")` works without an
/// explicit `import encodings`.
fn ensure_encodings_registered() {
    if crate::modules::registry_lookup("encodings").is_some() {
        return;
    }
    if ENCODINGS_IMPORTING.with(|flag| *flag.borrow()) {
        return;
    }
    ENCODINGS_IMPORTING.with(|flag| *flag.borrow_mut() = true);
    let name = value::str_alloc("encodings".to_string());
    let roots = heap::root_values(std::slice::from_ref(&name));
    let imported = crate::modules::importlib::import_module(name, NONE);
    let loaded = !exc::pending() && imported != NONE;
    heap::release_roots(roots);
    ENCODINGS_IMPORTING.with(|flag| *flag.borrow_mut() = false);
    if loaded {
        ENCODINGS_REGISTERED.with(|flag| flag.set(true));
    }
    // A missing `encodings` package just means no extra codecs are available;
    // the caller still reports `LookupError` for the requested name.
    if exc::pending() {
        exc::clear();
    }
}

/// How malformed input is treated.
enum ErrorMode {
    Strict,
    Ignore,
    Replace,
    /// PEP 383: an undecodable byte `b` becomes code point `0xDC00 + b`, and
    /// that code point encodes back to the byte.
    SurrogateEscape,
    /// Lone surrogates pass through UTF-8 (and are accepted when decoding).
    SurrogatePass,
    /// `\xNN`, `\uNNNN` and `\UNNNNNNNN` escapes.
    BackslashReplace,
    /// `\N{NAME}` for encoding, falling back to `\uNNNN`.
    NameReplace,
    /// `&#NNN;` for encoding.
    XmlCharrefReplace,
    /// A name registered through `codecs.register_error`; the name travels
    /// with the handler so accelerator engines can resolve it by name too.
    Custom(i64, String),
}

/// The codecs the runtime implements natively.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Codec {
    Utf8,
    Ascii,
    Latin1,
    Utf8Sig,
    Utf16,
    Utf16Le,
    Utf16Be,
    Utf32,
    Utf32Le,
    Utf32Be,
    Utf7,
    UnicodeEscape,
    RawUnicodeEscape,
    Charmap,
    Rot13,
    /// RFC 3492 bootstring used by IDNA label conversion (`encodings.punycode`).
    Punycode,
    Undefined,
    /// A single-byte (or otherwise `iconv`-convertible) codec: the
    /// `_codecs` programmatic name, the canonical `CodecInfo.name` and the
    /// `iconv` charset spelling.
    Charset {
        prog: &'static str,
        name: &'static str,
        charset: &'static str,
    },
    /// A codec from [`crate::modules::codecs_native`] (CJK and ISO-2022 families).
    Multibyte {
        prog: &'static str,
    },
}

impl Codec {
    /// The spelling CPython uses in error messages and registry keys.
    fn name(self) -> &'static str {
        match self {
            Codec::Utf8 => "utf-8",
            Codec::Ascii => "ascii",
            Codec::Latin1 => "latin-1",
            Codec::Utf8Sig => "utf-8-sig",
            Codec::Utf16 => "utf-16",
            Codec::Utf16Le => "utf-16-le",
            Codec::Utf16Be => "utf-16-be",
            Codec::Utf32 => "utf-32",
            Codec::Utf32Le => "utf-32-le",
            Codec::Utf32Be => "utf-32-be",
            Codec::Utf7 => "utf-7",
            Codec::UnicodeEscape => "unicode-escape",
            Codec::RawUnicodeEscape => "raw-unicode-escape",
            Codec::Charmap => "charmap",
            Codec::Rot13 => "rot-13",
            Codec::Punycode => "punycode",
            Codec::Undefined => "undefined",
            Codec::Charset { name, .. } => name,
            Codec::Multibyte { prog } => prog,
        }
    }

    /// The programmatic name `_codecs` uses for the codec's entry points
    /// (`utf_8_encode`, `gb2312_decode`, ...).
    fn prog(self) -> &'static str {
        match self {
            Codec::Utf8 => "utf_8",
            Codec::Ascii => "ascii",
            Codec::Latin1 => "latin_1",
            Codec::Utf8Sig => "utf_8_sig",
            Codec::Utf16 => "utf_16",
            Codec::Utf16Le => "utf_16_le",
            Codec::Utf16Be => "utf_16_be",
            Codec::Utf32 => "utf_32",
            Codec::Utf32Le => "utf_32_le",
            Codec::Utf32Be => "utf_32_be",
            Codec::Utf7 => "utf_7",
            Codec::UnicodeEscape => "unicode_escape",
            Codec::RawUnicodeEscape => "raw_unicode_escape",
            Codec::Charmap => "charmap",
            Codec::Rot13 => "rot_13",
            Codec::Punycode => "punycode",
            Codec::Undefined => "undefined",
            Codec::Charset { prog, .. } => prog,
            Codec::Multibyte { prog } => prog,
        }
    }

    /// Whether the codec converts text to bytes (`True`) or is a non-text
    /// codec such as `rot-13` (`False`, the `_is_text_encoding` flag).
    fn is_text(self) -> bool {
        !matches!(self, Codec::Rot13)
    }

    /// Highest code point the codec can represent as one unit.
    fn limit(self) -> u32 {
        match self {
            Codec::Utf8
            | Codec::Utf8Sig
            | Codec::Utf16
            | Codec::Utf16Le
            | Codec::Utf16Be
            | Codec::Utf32
            | Codec::Utf32Le
            | Codec::Utf32Be
            | Codec::Utf7
            | Codec::UnicodeEscape
            | Codec::RawUnicodeEscape
            | Codec::Multibyte { .. } => 0x10_FFFF,
            Codec::Ascii => 0x7f,
            Codec::Latin1 => 0xff,
            // `charmap` with no map accepts every code point below 0x100 on
            // encode and rejects the rest; the generic engine reports that.
            Codec::Charmap => 0xff,
            Codec::Rot13 | Codec::Punycode | Codec::Undefined | Codec::Charset { .. } => 0x10_FFFF,
        }
    }
}

/// Single-byte codecs served through the system `iconv`.
///
/// Each entry is `(programmatic name, canonical CodecInfo.name, iconv
/// charset)`. `codecs.lookup` answers them only when the system `iconv`
/// actually provides the charset; a missing table is reported as
/// `LookupError` rather than silently treated as Latin-1.
const CHARSET_CODECS: &[(&str, &str, &str)] = &[
    ("cp037", "cp037", "IBM037"),
    ("cp1006", "cp1006", "IBM1006"),
    ("cp1026", "cp1026", "IBM1026"),
    ("cp1125", "cp1125", "CP1125"),
    ("cp1140", "cp1140", "IBM1140"),
    ("cp1250", "cp1250", "CP1250"),
    ("cp1251", "cp1251", "CP1251"),
    ("cp1252", "cp1252", "CP1252"),
    ("cp1253", "cp1253", "CP1253"),
    ("cp1254", "cp1254", "CP1254"),
    ("cp1255", "cp1255", "CP1255"),
    ("cp1256", "cp1256", "CP1256"),
    ("cp1257", "cp1257", "CP1257"),
    ("cp1258", "cp1258", "CP1258"),
    ("cp273", "cp273", "IBM273"),
    ("cp424", "cp424", "IBM424"),
    ("cp437", "cp437", "CP437"),
    ("cp500", "cp500", "IBM500"),
    ("cp720", "cp720", "CP720"),
    ("cp737", "cp737", "CP737"),
    ("cp775", "cp775", "CP775"),
    ("cp850", "cp850", "CP850"),
    ("cp852", "cp852", "CP852"),
    ("cp855", "cp855", "CP855"),
    ("cp856", "cp856", "CP856"),
    ("cp857", "cp857", "CP857"),
    ("cp858", "cp858", "CP858"),
    ("cp860", "cp860", "CP860"),
    ("cp861", "cp861", "CP861"),
    ("cp862", "cp862", "CP862"),
    ("cp863", "cp863", "CP863"),
    ("cp864", "cp864", "CP864"),
    ("cp865", "cp865", "CP865"),
    ("cp866", "cp866", "CP866"),
    ("cp869", "cp869", "CP869"),
    ("cp874", "cp874", "CP874"),
    ("cp875", "cp875", "IBM875"),
    ("hp_roman8", "hp-roman8", "HP-ROMAN8"),
    ("iso8859_2", "iso8859-2", "ISO-8859-2"),
    ("iso8859_3", "iso8859-3", "ISO-8859-3"),
    ("iso8859_4", "iso8859-4", "ISO-8859-4"),
    ("iso8859_5", "iso8859-5", "ISO-8859-5"),
    ("iso8859_6", "iso8859-6", "ISO-8859-6"),
    ("iso8859_7", "iso8859-7", "ISO-8859-7"),
    ("iso8859_8", "iso8859-8", "ISO-8859-8"),
    ("iso8859_9", "iso8859-9", "ISO-8859-9"),
    ("iso8859_10", "iso8859-10", "ISO-8859-10"),
    ("iso8859_11", "iso8859-11", "ISO-8859-11"),
    ("iso8859_13", "iso8859-13", "ISO-8859-13"),
    ("iso8859_14", "iso8859-14", "ISO-8859-14"),
    ("iso8859_15", "iso8859-15", "ISO-8859-15"),
    ("iso8859_16", "iso8859-16", "ISO-8859-16"),
    ("koi8_r", "koi8-r", "KOI8-R"),
    ("koi8_t", "koi8-t", "KOI8-T"),
    ("koi8_u", "koi8-u", "KOI8-U"),
    ("kz1048", "kz1048", "RK1048"),
    ("mac_cyrillic", "mac-cyrillic", "MAC-CYRILLIC"),
    ("mac_greek", "mac-greek", "MAC-GREEK"),
    ("mac_iceland", "mac-iceland", "MAC-ICELAND"),
    ("mac_latin2", "mac-latin2", "MAC-CENTRALEUROPE"),
    ("mac_roman", "mac-roman", "MACINTOSH"),
    ("mac_turkish", "mac-turkish", "MAC-TURKISH"),
    ("palmos", "palmos", "PALMOS"),
    ("ptcp154", "ptcp154", "PT154"),
    ("tis_620", "tis-620", "TIS-620"),
];

/// CPython's alias names for [`CHARSET_CODECS`] and [`MULTIBYTE_CODECS`].
///
/// Every key is already in the normalized form [`normalize_encoding`] produces
/// (lowercase ASCII alphanumerics and `.`, every other run collapsed to one
/// `_`). This mirrors `Lib/encodings/aliases.py` for exactly the codecs this
/// runtime serves natively, so `codecs.lookup("latin9")`, `str.encode(...,
/// "windows_1252")` and the direct `decode_with`/`encode_with` path used by
/// `Path.read_text`/`write_text` all resolve the same spellings CPython does
/// instead of only the canonical programmatic names.
const CODEC_ALIASES: &[(&str, &str)] = &[
    // big5
    ("big5_tw", "big5"),
    ("csbig5", "big5"),
    ("x_mac_trad_chinese", "big5"),
    // big5hkscs
    ("big5_hkscs", "big5hkscs"),
    ("hkscs", "big5hkscs"),
    // cp037
    ("037", "cp037"),
    ("csibm037", "cp037"),
    ("ebcdic_cp_ca", "cp037"),
    ("ebcdic_cp_nl", "cp037"),
    ("ebcdic_cp_us", "cp037"),
    ("ebcdic_cp_wt", "cp037"),
    ("ibm037", "cp037"),
    ("ibm039", "cp037"),
    // cp1026
    ("1026", "cp1026"),
    ("csibm1026", "cp1026"),
    ("ibm1026", "cp1026"),
    // cp1125
    ("1125", "cp1125"),
    ("cp866u", "cp1125"),
    ("ibm1125", "cp1125"),
    ("ruscii", "cp1125"),
    // cp1140
    ("1140", "cp1140"),
    ("cp01140", "cp1140"),
    ("csibm01140", "cp1140"),
    ("ebcdic_us_37_euro", "cp1140"),
    ("ibm01140", "cp1140"),
    ("ibm1140", "cp1140"),
    // cp1250
    ("1250", "cp1250"),
    ("windows_1250", "cp1250"),
    // cp1251
    ("1251", "cp1251"),
    ("windows_1251", "cp1251"),
    // cp1252
    ("1252", "cp1252"),
    ("windows_1252", "cp1252"),
    // cp1253
    ("1253", "cp1253"),
    ("windows_1253", "cp1253"),
    // cp1254
    ("1254", "cp1254"),
    ("windows_1254", "cp1254"),
    // cp1255
    ("1255", "cp1255"),
    ("windows_1255", "cp1255"),
    // cp1256
    ("1256", "cp1256"),
    ("windows_1256", "cp1256"),
    // cp1257
    ("1257", "cp1257"),
    ("windows_1257", "cp1257"),
    // cp1258
    ("1258", "cp1258"),
    ("windows_1258", "cp1258"),
    // cp273
    ("273", "cp273"),
    ("csibm273", "cp273"),
    ("ibm273", "cp273"),
    // cp424
    ("424", "cp424"),
    ("csibm424", "cp424"),
    ("ebcdic_cp_he", "cp424"),
    ("ibm424", "cp424"),
    // cp437
    ("437", "cp437"),
    ("cspc8codepage437", "cp437"),
    ("ibm437", "cp437"),
    // cp500
    ("500", "cp500"),
    ("csibm500", "cp500"),
    ("ebcdic_cp_be", "cp500"),
    ("ebcdic_cp_ch", "cp500"),
    ("ibm500", "cp500"),
    // cp775
    ("775", "cp775"),
    ("cspc775baltic", "cp775"),
    ("ibm775", "cp775"),
    // cp850
    ("850", "cp850"),
    ("cspc850multilingual", "cp850"),
    ("ibm850", "cp850"),
    // cp852
    ("852", "cp852"),
    ("cspcp852", "cp852"),
    ("ibm852", "cp852"),
    // cp855
    ("855", "cp855"),
    ("csibm855", "cp855"),
    ("ibm855", "cp855"),
    // cp857
    ("857", "cp857"),
    ("csibm857", "cp857"),
    ("ibm857", "cp857"),
    // cp858
    ("858", "cp858"),
    ("cp00858", "cp858"),
    ("csibm00858", "cp858"),
    ("csibm858", "cp858"),
    ("ibm00858", "cp858"),
    ("ibm858", "cp858"),
    ("pc_multilingual_850_euro", "cp858"),
    // cp860
    ("860", "cp860"),
    ("csibm860", "cp860"),
    ("ibm860", "cp860"),
    // cp861
    ("861", "cp861"),
    ("cp_is", "cp861"),
    ("csibm861", "cp861"),
    ("ibm861", "cp861"),
    // cp862
    ("862", "cp862"),
    ("cspc862latinhebrew", "cp862"),
    ("ibm862", "cp862"),
    // cp863
    ("863", "cp863"),
    ("csibm863", "cp863"),
    ("ibm863", "cp863"),
    // cp864
    ("864", "cp864"),
    ("csibm864", "cp864"),
    ("ibm864", "cp864"),
    // cp865
    ("865", "cp865"),
    ("csibm865", "cp865"),
    ("ibm865", "cp865"),
    // cp866
    ("866", "cp866"),
    ("csibm866", "cp866"),
    ("ibm866", "cp866"),
    // cp869
    ("869", "cp869"),
    ("cp_gr", "cp869"),
    ("csibm869", "cp869"),
    ("ibm869", "cp869"),
    // cp874
    ("874", "cp874"),
    ("ms874", "cp874"),
    ("windows_874", "cp874"),
    // cp932
    ("932", "cp932"),
    ("ms932", "cp932"),
    ("ms_kanji", "cp932"),
    ("mskanji", "cp932"),
    ("windows_31j", "cp932"),
    // cp949
    ("949", "cp949"),
    ("ms949", "cp949"),
    ("uhc", "cp949"),
    // cp950
    ("950", "cp950"),
    ("ms950", "cp950"),
    // euc_jis_2004
    ("euc_jis2004", "euc_jis_2004"),
    ("eucjis2004", "euc_jis_2004"),
    ("jisx0213", "euc_jis_2004"),
    // euc_jisx0213
    ("eucjisx0213", "euc_jisx0213"),
    // euc_jp
    ("eucjp", "euc_jp"),
    ("u_jis", "euc_jp"),
    ("ujis", "euc_jp"),
    // euc_kr
    ("cseuckr", "euc_kr"),
    ("euckr", "euc_kr"),
    ("korean", "euc_kr"),
    ("ks_c_5601", "euc_kr"),
    ("ks_c_5601_1987", "euc_kr"),
    ("ks_x_1001", "euc_kr"),
    ("ksc5601", "euc_kr"),
    ("ksx1001", "euc_kr"),
    ("x_mac_korean", "euc_kr"),
    // gb18030
    ("gb18030_2000", "gb18030"),
    // gb2312
    ("chinese", "gb2312"),
    ("csiso58gb231280", "gb2312"),
    ("euc_cn", "gb2312"),
    ("euccn", "gb2312"),
    ("eucgb2312_cn", "gb2312"),
    ("gb2312_1980", "gb2312"),
    ("gb2312_80", "gb2312"),
    ("iso_ir_58", "gb2312"),
    ("x_mac_simp_chinese", "gb2312"),
    // gbk
    ("936", "gbk"),
    ("cp936", "gbk"),
    ("ms936", "gbk"),
    // hp_roman8
    ("cp1051", "hp_roman8"),
    ("cshproman8", "hp_roman8"),
    ("ibm1051", "hp_roman8"),
    ("r8", "hp_roman8"),
    ("roman8", "hp_roman8"),
    // hz
    ("hz_gb", "hz"),
    ("hz_gb_2312", "hz"),
    ("hzgb", "hz"),
    // iso2022_jp
    ("csiso2022jp", "iso2022_jp"),
    ("iso2022jp", "iso2022_jp"),
    ("iso_2022_jp", "iso2022_jp"),
    // iso2022_jp_1
    ("iso2022jp_1", "iso2022_jp_1"),
    ("iso_2022_jp_1", "iso2022_jp_1"),
    // iso2022_jp_2
    ("iso2022jp_2", "iso2022_jp_2"),
    ("iso_2022_jp_2", "iso2022_jp_2"),
    // iso2022_jp_2004
    ("iso2022jp_2004", "iso2022_jp_2004"),
    ("iso_2022_jp_2004", "iso2022_jp_2004"),
    // iso2022_jp_3
    ("iso2022jp_3", "iso2022_jp_3"),
    ("iso_2022_jp_3", "iso2022_jp_3"),
    // iso2022_jp_ext
    ("iso2022jp_ext", "iso2022_jp_ext"),
    ("iso_2022_jp_ext", "iso2022_jp_ext"),
    // iso2022_kr
    ("csiso2022kr", "iso2022_kr"),
    ("iso2022kr", "iso2022_kr"),
    ("iso_2022_kr", "iso2022_kr"),
    // iso8859_10
    ("csisolatin6", "iso8859_10"),
    ("iso_8859_10", "iso8859_10"),
    ("iso_8859_10_1992", "iso8859_10"),
    ("iso_ir_157", "iso8859_10"),
    ("l6", "iso8859_10"),
    ("latin6", "iso8859_10"),
    // iso8859_11
    ("iso_8859_11", "iso8859_11"),
    ("iso_8859_11_2001", "iso8859_11"),
    ("thai", "iso8859_11"),
    // iso8859_13
    ("iso_8859_13", "iso8859_13"),
    ("l7", "iso8859_13"),
    ("latin7", "iso8859_13"),
    // iso8859_14
    ("iso_8859_14", "iso8859_14"),
    ("iso_8859_14_1998", "iso8859_14"),
    ("iso_celtic", "iso8859_14"),
    ("iso_ir_199", "iso8859_14"),
    ("l8", "iso8859_14"),
    ("latin8", "iso8859_14"),
    // iso8859_15
    ("iso_8859_15", "iso8859_15"),
    ("l9", "iso8859_15"),
    ("latin9", "iso8859_15"),
    // iso8859_16
    ("iso_8859_16", "iso8859_16"),
    ("iso_8859_16_2001", "iso8859_16"),
    ("iso_ir_226", "iso8859_16"),
    ("l10", "iso8859_16"),
    ("latin10", "iso8859_16"),
    // iso8859_2
    ("csisolatin2", "iso8859_2"),
    ("iso_8859_2", "iso8859_2"),
    ("iso_8859_2_1987", "iso8859_2"),
    ("iso_ir_101", "iso8859_2"),
    ("l2", "iso8859_2"),
    ("latin2", "iso8859_2"),
    // iso8859_3
    ("csisolatin3", "iso8859_3"),
    ("iso_8859_3", "iso8859_3"),
    ("iso_8859_3_1988", "iso8859_3"),
    ("iso_ir_109", "iso8859_3"),
    ("l3", "iso8859_3"),
    ("latin3", "iso8859_3"),
    // iso8859_4
    ("csisolatin4", "iso8859_4"),
    ("iso_8859_4", "iso8859_4"),
    ("iso_8859_4_1988", "iso8859_4"),
    ("iso_ir_110", "iso8859_4"),
    ("l4", "iso8859_4"),
    ("latin4", "iso8859_4"),
    // iso8859_5
    ("csisolatincyrillic", "iso8859_5"),
    ("cyrillic", "iso8859_5"),
    ("iso_8859_5", "iso8859_5"),
    ("iso_8859_5_1988", "iso8859_5"),
    ("iso_ir_144", "iso8859_5"),
    // iso8859_6
    ("arabic", "iso8859_6"),
    ("asmo_708", "iso8859_6"),
    ("csisolatinarabic", "iso8859_6"),
    ("ecma_114", "iso8859_6"),
    ("iso_8859_6", "iso8859_6"),
    ("iso_8859_6_1987", "iso8859_6"),
    ("iso_ir_127", "iso8859_6"),
    // iso8859_7
    ("csisolatingreek", "iso8859_7"),
    ("ecma_118", "iso8859_7"),
    ("elot_928", "iso8859_7"),
    ("greek", "iso8859_7"),
    ("greek8", "iso8859_7"),
    ("iso_8859_7", "iso8859_7"),
    ("iso_8859_7_1987", "iso8859_7"),
    ("iso_ir_126", "iso8859_7"),
    // iso8859_8
    ("csisolatinhebrew", "iso8859_8"),
    ("hebrew", "iso8859_8"),
    ("iso_8859_8", "iso8859_8"),
    ("iso_8859_8_1988", "iso8859_8"),
    ("iso_8859_8_e", "iso8859_8"),
    ("iso_8859_8_i", "iso8859_8"),
    ("iso_ir_138", "iso8859_8"),
    // iso8859_9
    ("csisolatin5", "iso8859_9"),
    ("iso_8859_9", "iso8859_9"),
    ("iso_8859_9_1989", "iso8859_9"),
    ("iso_ir_148", "iso8859_9"),
    ("l5", "iso8859_9"),
    ("latin5", "iso8859_9"),
    // johab
    ("cp1361", "johab"),
    ("ms1361", "johab"),
    // koi8_r
    ("cskoi8r", "koi8_r"),
    // kz1048
    ("kz_1048", "kz1048"),
    ("rk1048", "kz1048"),
    ("strk1048_2002", "kz1048"),
    // mac_cyrillic
    ("maccyrillic", "mac_cyrillic"),
    // mac_greek
    ("macgreek", "mac_greek"),
    // mac_iceland
    ("maciceland", "mac_iceland"),
    // mac_latin2
    ("mac_centeuro", "mac_latin2"),
    ("maccentraleurope", "mac_latin2"),
    ("maclatin2", "mac_latin2"),
    // mac_roman
    ("macintosh", "mac_roman"),
    ("macroman", "mac_roman"),
    // mac_turkish
    ("macturkish", "mac_turkish"),
    // ptcp154
    ("cp154", "ptcp154"),
    ("csptcp154", "ptcp154"),
    ("cyrillic_asian", "ptcp154"),
    ("pt154", "ptcp154"),
    // shift_jis
    ("csshiftjis", "shift_jis"),
    ("s_jis", "shift_jis"),
    ("shiftjis", "shift_jis"),
    ("sjis", "shift_jis"),
    ("x_mac_japanese", "shift_jis"),
    // shift_jis_2004
    ("s_jis_2004", "shift_jis_2004"),
    ("shiftjis2004", "shift_jis_2004"),
    ("sjis_2004", "shift_jis_2004"),
    // shift_jisx0213
    ("s_jisx0213", "shift_jisx0213"),
    ("shiftjisx0213", "shift_jisx0213"),
    ("sjisx0213", "shift_jisx0213"),
    // tis_620
    ("iso_ir_166", "tis_620"),
    ("tis620", "tis_620"),
    ("tis_620_0", "tis_620"),
    ("tis_620_2529_0", "tis_620"),
    ("tis_620_2529_1", "tis_620"),
];

/// CJK codecs implemented by [`crate::modules::codecs_native`].
const MULTIBYTE_CODECS: &[&str] = &[
    "big5",
    "big5hkscs",
    "cp932",
    "cp949",
    "cp950",
    "euc_jis_2004",
    "euc_jisx0213",
    "euc_jp",
    "euc_kr",
    "gb18030",
    "gb2312",
    "gbk",
    "hz",
    "iso2022_jp",
    "iso2022_jp_1",
    "iso2022_jp_2",
    "iso2022_jp_2004",
    "iso2022_jp_3",
    "iso2022_jp_ext",
    "iso2022_kr",
    "johab",
    "shift_jis",
    "shift_jis_2004",
    "shift_jisx0213",
];

/// CPython's encoding-name normalization: ASCII alphanumerics are lowercased,
/// `.` is kept, and every other run of characters becomes a single `_`
/// (non-ASCII characters contribute nothing).
fn normalize_encoding(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut punct = false;
    for character in name.chars() {
        if character.is_ascii_alphanumeric() || character == '.' {
            if punct && !out.is_empty() {
                out.push('_');
            }
            if character.is_ascii() {
                out.push(character.to_ascii_lowercase());
            }
            punct = false;
        } else {
            punct = true;
        }
    }
    out
}

/// Resolves an encoding name, including the CPython aliases, to a codec the
/// runtime implements itself. Names are normalized the way `_codecs.lookup`
/// does before consulting the search-function registry.
fn codec_for_name(name: &str) -> Option<Codec> {
    if name.contains('\0') {
        return None;
    }
    let normalized = normalize_encoding(name);
    if let Some(codec) = fixed_codec(&normalized) {
        return Some(codec);
    }
    if let Some(codec) = codec_for_program(&normalized) {
        return Some(codec);
    }
    // CPython resolves the spelling through `encodings.aliases` before it
    // imports the canonical `encodings.<name>` module. Serve the same aliases
    // directly so the one-shot decoder/encoder path (`bytes.decode`,
    // `Path.read_text`, ...) accepts them too, not just `codecs.lookup`.
    if let Some(codec) = CODEC_ALIASES
        .iter()
        .find(|entry| entry.0 == normalized.as_str())
        .and_then(|entry| codec_for_program(entry.1))
    {
        return Some(codec);
    }
    // The `iso_8859_N` alias of the `iso8859_N` table entries. The alias table
    // above covers every `iso8859_N` CPython ships; this keeps the rule for a
    // future table entry that has no `encodings` alias module.
    if let Some(rest) = normalized.strip_prefix("iso_8859_") {
        let wanted = format!("iso8859_{rest}");
        if let Some(codec) = codec_for_program(&wanted) {
            return Some(codec);
        }
    }
    None
}

/// Resolves a canonical programmatic name (`iso8859_15`, `gb2312`, ...) to the
/// codec that serves it, without consulting [`CODEC_ALIASES`].
fn codec_for_program(program: &str) -> Option<Codec> {
    if let Some(entry) = CHARSET_CODECS.iter().find(|entry| entry.0 == program) {
        return Some(Codec::Charset {
            prog: entry.0,
            name: entry.1,
            charset: entry.2,
        });
    }
    MULTIBYTE_CODECS
        .iter()
        .find(|prog| **prog == program)
        .map(|prog| Codec::Multibyte { prog })
}

/// The codecs with fixed names, including the CPython aliases.
fn fixed_codec(normalized: &str) -> Option<Codec> {
    match normalized {
        "utf_8" | "utf8" | "u8" | "cp65001" => Some(Codec::Utf8),
        "utf_8_sig" | "utf8_sig" => Some(Codec::Utf8Sig),
        "ascii" | "us_ascii" | "us" | "646" | "ansi_x3.4.1968" => Some(Codec::Ascii),
        "latin_1" | "latin1" | "latin" | "iso8859_1" | "iso_8859_1" | "iso_latin_1" | "l1"
        | "cp819" | "8859" | "819" | "iso8859" | "cp28591" => Some(Codec::Latin1),
        "utf_16" | "utf16" | "u16" | "unicodelittleunmarked" => Some(Codec::Utf16),
        "utf_16_le" | "utf16_le" | "utf_16le" | "utf16le" | "unicodelittle" => Some(Codec::Utf16Le),
        "utf_16_be" | "utf16_be" | "utf_16be" | "utf16be" | "unicodebig" | "unicodebigunmarked" => {
            Some(Codec::Utf16Be)
        }
        "utf_32" | "utf32" | "u32" => Some(Codec::Utf32),
        "utf_32_le" | "utf32_le" | "utf_32le" | "utf32le" => Some(Codec::Utf32Le),
        "utf_32_be" | "utf32_be" | "utf_32be" | "utf32be" => Some(Codec::Utf32Be),
        "utf_7" | "utf7" | "u7" => Some(Codec::Utf7),
        "unicode_escape" | "unicodeescape" => Some(Codec::UnicodeEscape),
        "raw_unicode_escape" | "rawunicodeescape" => Some(Codec::RawUnicodeEscape),
        "charmap" => Some(Codec::Charmap),
        "rot_13" | "rot13" => Some(Codec::Rot13),
        "punycode" => Some(Codec::Punycode),
        "undefined" => Some(Codec::Undefined),
        _ => None,
    }
}

/// Compares the normalized form of `name` (the CPython codec lookup
/// normalization: lowercase ASCII alphanumerics and `.` kept, every other run
/// collapsed to one `_`) with an already-normalized alias, without allocating.
fn normalized_equals(name: &str, expected: &str) -> bool {
    let expected = expected.as_bytes();
    let mut index = 0usize;
    let mut punct = false;
    for character in name.chars() {
        if character.is_ascii_alphanumeric() || character == '.' {
            if punct && index > 0 {
                if expected.get(index).copied() != Some(b'_') {
                    return false;
                }
                index += 1;
            }
            let lower = character.to_ascii_lowercase() as u8;
            if expected.get(index).copied() != Some(lower) {
                return false;
            }
            index += 1;
            punct = false;
        } else {
            punct = true;
        }
    }
    index == expected.len()
}

/// Allocation-free alias resolver for the three codecs served by the method
/// fast paths. Anything else declines so codec lookup and search functions
/// keep their full semantics.
fn fast_codec_for_name(name: &str) -> Option<Codec> {
    if name.contains('\0') {
        return None;
    }
    if normalized_equals(name, "utf_8")
        || normalized_equals(name, "utf8")
        || normalized_equals(name, "u8")
        || normalized_equals(name, "cp65001")
    {
        return Some(Codec::Utf8);
    }
    if normalized_equals(name, "ascii")
        || normalized_equals(name, "us_ascii")
        || normalized_equals(name, "us")
        || normalized_equals(name, "646")
        || normalized_equals(name, "ansi_x3.4.1968")
    {
        return Some(Codec::Ascii);
    }
    if normalized_equals(name, "latin_1")
        || normalized_equals(name, "latin1")
        || normalized_equals(name, "latin")
        || normalized_equals(name, "iso8859_1")
        || normalized_equals(name, "iso_8859_1")
        || normalized_equals(name, "iso_latin_1")
        || normalized_equals(name, "l1")
        || normalized_equals(name, "cp819")
        || normalized_equals(name, "8859")
        || normalized_equals(name, "819")
        || normalized_equals(name, "iso8859")
        || normalized_equals(name, "cp28591")
    {
        return Some(Codec::Latin1);
    }
    None
}

/// Resolves the optional positional encoding argument of `str.encode` /
/// `bytes.decode` for the method fast paths. Only an omitted argument or an
/// exact `str` matching a supported built-in alias is eligible.
fn fast_method_codec(argument: Option<i64>) -> Option<Codec> {
    match argument {
        None => Some(Codec::Utf8),
        Some(argument_value) => {
            let name = value::plain_str_data(argument_value)?.as_str();
            fast_codec_for_name(name)
        }
    }
}

/// Checks the optional positional errors argument and the registry state for
/// the method fast paths: only an omitted argument or an exact `str` equal to
/// `strict` is eligible, no user error handler may shadow `strict`, and no
/// user codec search function may override a built-in codec.
fn fast_require_strict(argument: Option<i64>) -> Option<()> {
    if let Some(argument_value) = argument {
        if value::plain_str_data(argument_value)?.as_str() != "strict" {
            return None;
        }
    }
    if registered_error_override("strict") || !only_encodings_search_functions() {
        return None;
    }
    Some(())
}

/// Builds a UTF-8 string value from Latin-1 input bytes. Every byte is one
/// code point, so `char_len` is the input length.
fn latin1_str_value(data: &[u8]) -> i64 {
    if data.is_ascii() {
        return value::str_alloc_ascii_bytes(data);
    }
    let mut out = Vec::with_capacity(data.len() * 2);
    for &byte in data {
        if byte < 0x80 {
            out.push(byte);
        } else {
            out.push(0xC0 | (byte >> 6));
            out.push(0x80 | (byte & 0x3F));
        }
    }
    // SAFETY: every byte pushed above is part of a valid one- or two-byte
    // UTF-8 sequence.
    let text = unsafe { String::from_utf8_unchecked(out) };
    value::str_alloc_slice_meta(&text, false, data.len())
}

/// Builds a UTF-8 `String` from Latin-1 input bytes.
fn latin1_string(data: &[u8]) -> String {
    if data.is_ascii() {
        // SAFETY: ASCII is valid UTF-8.
        return unsafe { String::from_utf8_unchecked(data.to_vec()) };
    }
    let mut out = Vec::with_capacity(data.len() * 2);
    for &byte in data {
        if byte < 0x80 {
            out.push(byte);
        } else {
            out.push(0xC0 | (byte >> 6));
            out.push(0x80 | (byte & 0x3F));
        }
    }
    // SAFETY: every byte pushed above is part of a valid one- or two-byte
    // UTF-8 sequence.
    unsafe { String::from_utf8_unchecked(out) }
}

/// Method fast path for `str.encode(encoding, errors)` on a plain `str`.
///
/// Returns `None` whenever the generic dispatcher is needed: a non-built-in
/// encoding or alias, an error handler other than `strict`, a shadowed
/// handler/search registry, or input that would invoke an error path.
pub(crate) fn fast_str_encode(obj: i64, args: &[i64]) -> Option<i64> {
    if args.len() > 2 {
        return None;
    }
    let view = value::plain_str_view(obj)?;
    let codec = fast_method_codec(args.first().copied())?;
    fast_require_strict(args.get(1).copied())?;
    let bytes = match codec {
        Codec::Utf8 => {
            // A lone surrogate is stored as U+F0000..U+F07FF, whose UTF-8
            // contains the 0xF3 lead byte; without it the payload is already
            // the encoded form.
            if !view.ascii && view.bytes.contains(&0xF3) {
                return None;
            }
            view.bytes.to_vec()
        }
        Codec::Ascii => {
            if !view.ascii {
                return None;
            }
            view.bytes.to_vec()
        }
        Codec::Latin1 => {
            if view.ascii {
                view.bytes.to_vec()
            } else {
                let text = value::plain_str_data(obj)?.as_str();
                let mut out = Vec::with_capacity(view.bytes.len());
                for character in text.chars() {
                    let code = character as u32;
                    if code > 0xFF {
                        return None;
                    }
                    out.push(code as u8);
                }
                out
            }
        }
        _ => return None,
    };
    Some(value::bytes_new(bytes))
}

/// Method fast path for `bytes.decode(encoding, errors)` on plain `bytes`.
///
/// The source bytes are immutable (`KIND_BYTES`), so the decoded string is
/// built directly from the borrowed payload. Invalid input or unsupported
/// arguments decline so the generic dispatcher preserves the exact exception.
pub(crate) fn fast_bytes_decode(obj: i64, args: &[i64]) -> Option<i64> {
    if args.len() > 2 {
        return None;
    }
    let data = value::plain_bytes(obj)?;
    let codec = fast_method_codec(args.first().copied())?;
    fast_require_strict(args.get(1).copied())?;
    let text = match codec {
        Codec::Utf8 => {
            let text = std::str::from_utf8(data).ok()?;
            if data.is_ascii() {
                value::str_alloc_ascii_bytes(data)
            } else {
                let char_len = data.iter().filter(|byte| (**byte & 0xC0) != 0x80).count();
                value::str_alloc_slice_meta(text, false, char_len)
            }
        }
        Codec::Ascii => {
            if !data.is_ascii() {
                return None;
            }
            value::str_alloc_ascii_bytes(data)
        }
        Codec::Latin1 => latin1_str_value(data),
        _ => return None,
    };
    Some(text)
}

pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    if let Some(method) = function.strip_prefix("BufferedIncrementalEncoder.") {
        return buffered_incremental_method(method, args, true);
    }
    if let Some(method) = function.strip_prefix("BufferedIncrementalDecoder.") {
        return buffered_incremental_method(method, args, false);
    }
    if let Some(method) = function.strip_prefix("IncrementalEncoder.") {
        return incremental_base_method(method, args, true);
    }
    if let Some(method) = function.strip_prefix("IncrementalDecoder.") {
        return incremental_base_method(method, args, false);
    }
    match function {
        "encode" => encode(args),
        "decode" => decode(args),
        "utf_8_encode" => utf_8_encode(args),
        "utf_8_decode" => utf_8_decode(args),
        "ascii_encode" => ascii_encode(args),
        "ascii_decode" => ascii_decode(args),
        "latin_1_encode" => latin_1_encode(args),
        "latin_1_decode" => latin_1_decode(args),
        "escape_encode" => escape_encode(args),
        "escape_decode" => escape_decode(args),
        // `charmap_encode`/`charmap_decode` take an optional mapping object
        // that overrides the identity byte<->code-point table.
        "charmap_encode" => charmap_encode_entry(args),
        "charmap_decode" => charmap_decode_entry(args),
        "charmap_build" => charmap_build(args),
        "make_identity_dict" => make_identity_dict(args),
        "make_encoding_map" => make_encoding_map(args),
        "lookup" => lookup(args),
        "getdecoder" => codec_member(args, "decode"),
        "getencoder" => codec_member(args, "encode"),
        // `_codecs.getreader(encoding)`/`getwriter(encoding)` return the
        // registry entry's `streamreader`/`streamwriter` class. The vendored
        // `encodings.*` search functions provide them for the multibyte
        // codecs; a codec without a stream class reports `None`, exactly like
        // CPython's accessors.
        "getreader" => codec_member(args, "streamreader"),
        "getwriter" => codec_member(args, "streamwriter"),
        // CPython's `Lib/codecs.py`: the incremental getters read the
        // `incrementalencoder`/`incrementaldecoder` member of the registry
        // entry and raise `LookupError(encoding)` when the codec provides
        // none.
        "getincrementaldecoder" => incremental_member(args, "incrementaldecoder"),
        "getincrementalencoder" => incremental_member(args, "incrementalencoder"),
        // `codecs.iterencode`/`iterdecode` are streaming generator wrappers
        // around the stateless encoder/decoder entry points.
        "iterencode" => streaming_codec(args, true),
        "iterdecode" => streaming_codec(args, false),
        "register" => register(args),
        "unregister" => unregister(args),
        "register_error" => register_error(args),
        "_unregister_error" => unregister_error(args),
        "lookup_error" => lookup_error(args),
        "strict_errors" => strict_errors(args),
        "ignore_errors" => ignore_errors(args),
        "replace_errors" => replace_errors(args),
        "surrogateescape_errors" => surrogateescape_errors(args),
        "surrogatepass_errors" => surrogatepass_errors(args),
        "backslashreplace_errors" => backslashreplace_errors(args),
        "xmlcharrefreplace_errors" => xmlcharrefreplace_errors(args),
        // The stateless entry points [`codec_info`] advertises for the codecs
        // without a hand-written function above: `utf_16_encode`,
        // `cp1252_decode`, `shift_jis_encode`, ...
        _ => codec_entry(function, args),
    }
}

/// `codecs.iterencode(iterator, encoding)` / `iterdecode`.
fn streaming_codec(args: &[i64], encode_chunks: bool) -> i64 {
    let Some(&iterator) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "iterencode() missing iterator");
    };
    let encoding = args.get(1).copied().unwrap_or(NONE);
    let entry: extern "C" fn(*const i64) -> i64 = if encode_chunks {
        iterencode_entry
    } else {
        iterdecode_entry
    };
    value::fiber_generator_new(
        entry as usize,
        if encode_chunks { "iterencode" } else { "iterdecode" }.to_string(),
        vec![iterator, encoding],
    )
    .unwrap_or_else(|| {
        exc::raise_with_message(exc::RUNTIME_ERROR, "cannot create a codec generator")
    })
}

extern "C" fn iterencode_entry(argv: *const i64) -> i64 {
    // SAFETY: the fiber creation buffer carries the two bound arguments.
    let iterator = unsafe { *argv };
    let encoding = unsafe { *argv.add(1) };
    stream_codec_chunks(iterator, encoding, true)
}

extern "C" fn iterdecode_entry(argv: *const i64) -> i64 {
    // SAFETY: the fiber creation buffer carries the two bound arguments.
    let iterator = unsafe { *argv };
    let encoding = unsafe { *argv.add(1) };
    stream_codec_chunks(iterator, encoding, false)
}

fn stream_codec_chunks(iterator: i64, encoding: i64, encode_chunks: bool) -> i64 {
    let source = iter::iter_new(iterator);
    if exc::pending() {
        return NONE;
    }
    loop {
        let mut item = NONE;
        let status = iter::iter_next(source, &mut item);
        if exc::pending() {
            return NONE;
        }
        if status == 0 {
            break;
        }
        let result = if encode_chunks {
            encode(&[item, encoding])
        } else {
            decode(&[item, encoding])
        };
        if exc::pending() {
            return NONE;
        }
        // CPython's `iterencode`/`iterdecode` only yield non-empty chunks, so
        // a stateless codec's empty final flush is never surfaced.
        let empty = if encode_chunks {
            value::as_bytes(result).is_some_and(<[u8]>::is_empty)
        } else {
            value::as_str(result).is_some_and(str::is_empty)
        };
        if !empty {
            crate::fiber::yield_value(result);
        }
    }
    NONE
}

/// Dispatches a generic `{codec}_encode`/`{codec}_decode` entry point.
///
/// The suffix is stripped and the remainder resolved through the same alias
/// table `lookup` uses, so `utf_16_le_decode` and `iso8859_15_encode` reach the
/// shared engines instead of failing as unknown module attributes.
fn codec_entry(function: &str, args: &[i64]) -> i64 {
    let (prog, encode) = match function
        .strip_suffix("_encode")
        .map(|prog| (prog, true))
        .or_else(|| function.strip_suffix("_decode").map(|prog| (prog, false)))
    {
        Some(entry) => entry,
        None => return unknown_entry(function),
    };
    let Some(codec) = codec_for_name(prog) else {
        return unknown_entry(function);
    };
    if encode {
        encode_entry(args, codec, function)
    } else {
        decode_entry(args, codec, function)
    }
}

/// `AttributeError` for a name `_codecs` does not expose.
fn unknown_entry(function: &str) -> i64 {
    exc::raise_with_message(
        exc::ATTRIBUTE_ERROR,
        &format!("module '_codecs' has no attribute '{function}'"),
    )
}

/// Arity specs for the codec entry points `codec_info` materialises as native
/// function values (`gb2312_encode`, `cp1252_decode`, ...). CPython's
/// `_codecs` exposes one `{codec}_encode`/`{codec}_decode` pair per registered
/// codec, so the table cannot be enumerated statically; the spec is built on
/// first use and kept for the process lifetime (the central spec table holds a
/// `&'static FunctionSpec`).
fn generic_codec_spec(function: &str) -> Option<&'static hydro_ir::stdlib::FunctionSpec> {
    static SPECS: OnceLock<
        Mutex<HashMap<String, &'static hydro_ir::stdlib::FunctionSpec>>,
    > = OnceLock::new();
    let specs = SPECS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut specs = specs.lock().unwrap_or_else(|poison| poison.into_inner());
    if let Some(spec) = specs.get(function) {
        return Some(*spec);
    }
    let (min_args, max_args) = match codec_base_method_arity(function) {
        Some(arity) => arity,
        None => {
            let (prog, _) = function
                .strip_suffix("_encode")
                .map(|prog| (prog, true))
                .or_else(|| function.strip_suffix("_decode").map(|prog| (prog, false)))?;
            codec_for_name(prog)?;
            // The generic entry points accept the optional mapping argument
            // (`charmap_encode`) and the trailing `final` flag (`*_decode`);
            // the hand-written `_codecs`/`codecs` specs stay authoritative for
            // the names they list, but a dynamic spec must not be narrower than
            // any of the stateless forms.
            (1, 3)
        }
    };
    let name: &'static str = Box::leak(function.to_string().into_boxed_str());
    let params: &'static [&'static str] = match function.rsplit_once('.').map(|(_, method)| method) {
        // The incremental base classes take `errors` by keyword
        // (`codecs.IncrementalDecoder.__init__(self, errors=...)`, which
        // `_pyio.IncrementalNewlineDecoder` uses).
        Some("__init__")
            if function.starts_with("Incremental")
                || function.starts_with("BufferedIncremental") =>
        {
            &["self", "errors"]
        }
        Some("encode") | Some("decode")
            if function.starts_with("Incremental")
                || function.starts_with("BufferedIncremental") =>
        {
            &["self", "input", "final"]
        }
        _ => &[],
    };
    let spec: &'static hydro_ir::stdlib::FunctionSpec =
        Box::leak(Box::new(hydro_ir::stdlib::FunctionSpec {
            name,
            min_args,
            max_args,
            ret: hydro_ir::Type::Any,
            params,
            dynamic_keywords: false,
        }));
    specs.insert(function.to_string(), spec);
    Some(spec)
}

/// Arity of a `codecs` incremental base-class method (`BufferedIncrementalDecoder.__init__`,
/// `IncrementalEncoder.encode`, ...), whose `FunctionBody::Native` name must
/// resolve through the module's function-spec table.
fn codec_base_method_arity(function: &str) -> Option<(usize, usize)> {
    let method = function.rsplit_once('.')?.1;
    if !function.starts_with("Incremental")
        && !function.starts_with("BufferedIncremental")
    {
        return None;
    }
    match method {
        "__init__" | "encode" | "decode" => Some((1, usize::MAX)),
        "reset" | "getstate" => Some((1, 1)),
        "setstate" => Some((1, 2)),
        _ => None,
    }
}

// Argument helpers

fn type_error(message: &str) -> i64 {
    exc::raise_with_message(TYPE_ERROR, message)
}

fn text_argument(function: &str, slot: &str, value: i64) -> Result<&'static str, i64> {
    match value::as_str(value) {
        Some(text) => Ok(text),
        None => Err(type_error(&format!(
            "{function}() argument '{slot}' must be str, not {}",
            value::type_name(value)
        ))),
    }
}

fn bytes_argument(_function: &str, value: i64) -> Result<&'static [u8], i64> {
    match value::as_bytes(value) {
        Some(data) => Ok(data),
        None => Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "a bytes-like object is required, not '{}'",
                value::type_name(value)
            ),
        )),
    }
}

/// Resolves the optional `encoding` argument (index 1) to a built-in codec.
fn encoding_argument(args: &[i64], function: &str) -> Result<Codec, i64> {
    let raw = match args.get(1).copied() {
        None => "utf-8",
        Some(value) => text_argument(function, "encoding", value)?,
    };
    if raw.contains('\0') {
        return Err(exc::raise_with_message(
            VALUE_ERROR,
            "embedded null character",
        ));
    }
    codec_for_name(raw).ok_or_else(|| lookup_error_message(&format!("unknown encoding: {raw}")))
}

/// Resolves the optional `errors` argument (index 2). `encode`/`decode`
/// require a string (CPython rejects `None` there).
fn errors_argument(args: &[i64], function: &str) -> Result<&'static str, i64> {
    match args.get(2).copied() {
        None => Ok("strict"),
        Some(value) => text_argument(function, "errors", value),
    }
}

/// Resolves the `errors` argument of the stateless per-codec entry points,
/// which accept `None` as "strict" like CPython's `ascii_decode` family.
fn optional_errors_argument(
    args: &[i64],
    index: usize,
    function: &str,
) -> Result<&'static str, i64> {
    match args.get(index).copied() {
        None | Some(NONE) => Ok("strict"),
        Some(value) => match value::as_str(value) {
            Some(errors) => Ok(errors),
            None => Err(type_error(&format!(
                "{function}() argument {} must be str or None, not {}",
                index + 1,
                value::type_name(value)
            ))),
        },
    }
}

/// Resolves an error-handler name to its behavior, consulting the registry
/// first so a registered handler can override a built-in name.
fn error_mode(name: &str) -> Result<ErrorMode, i64> {
    if let Some(handler) = registered_error(name) {
        return Ok(ErrorMode::Custom(handler, name.to_string()));
    }
    match name {
        "strict" => Ok(ErrorMode::Strict),
        "ignore" => Ok(ErrorMode::Ignore),
        "replace" => Ok(ErrorMode::Replace),
        "surrogateescape" => Ok(ErrorMode::SurrogateEscape),
        // PEP 383's sibling: generalized UTF-8 forms for lone surrogates.
        // CPython's handler only accepts the standard UTF encodings; the
        // other codecs reject it through the same handler (see
        // [`surrogatepass_errors`] and `codecs_native`'s error bridge).
        "surrogatepass" => Ok(ErrorMode::SurrogatePass),
        // Decoding escapes the rejected bytes, encoding escapes the rejected
        // code points; both are valid for either direction in CPython.
        "backslashreplace" => Ok(ErrorMode::BackslashReplace),
        // Encoding-only: a decode error reports CPython's TypeError from the
        // handler.
        "xmlcharrefreplace" => Ok(ErrorMode::XmlCharrefReplace),
        _ => Err(lookup_error_message(&format!(
            "unknown error handler name '{name}'"
        ))),
    }
}

fn lookup_error_message(message: &str) -> i64 {
    exc::raise_with_message(LOOKUP_ERROR, message)
}

fn registered_error(name: &str) -> Option<i64> {
    ERROR_HANDLERS.with(|handlers| {
        handlers
            .borrow()
            .iter()
            .rev()
            .find(|(registered, _)| registered.as_str() == name)
            .map(|(_, handler)| *handler)
    })
}

/// Whether a user handler registered through `codecs.register_error` shadows
/// the built-in handler of this name. Accelerator codecs use it to take the
/// allocation-free built-in fast path only when no override exists.
pub(crate) fn registered_error_override(name: &str) -> bool {
    registered_error(name).is_some()
}

// encode / decode

/// `codecs.encode(obj, encoding='utf-8', errors='strict')`.
///
/// Resolution goes through [`lookup`], so a registered search function (the
/// `encodings` package or a test codec) contributes its own encoder with the
/// same semantics `str.encode` has in CPython.
fn encode(args: &[i64]) -> i64 {
    codec_call(args, "encode")
}

/// `codecs.decode(obj, encoding='utf-8', errors='strict')`.
fn decode(args: &[i64]) -> i64 {
    codec_call(args, "decode")
}

/// Shared body of [`encode`] and [`decode`]: resolve the codec, then invoke
/// its `encode`/`decode` entry point.
fn codec_call(args: &[i64], member: &str) -> i64 {
    let Some(&object) = args.first() else {
        return type_error(&format!("{member}() missing required argument 'obj'"));
    };
    let encoding_value = args.get(1).copied();
    let errors_value = args.get(2).copied();
    let encoding_name: &str = match encoding_value {
        None => "utf-8",
        Some(value) => match value::as_str(value) {
            Some(name) => name,
            None => {
                return type_error(&format!(
                    "{member}() argument 'encoding' must be str, not {}",
                    value::type_name(value)
                ))
            }
        },
    };
    let errors_name: &str = match errors_value {
        None => "strict",
        Some(value) => match value::as_str(value) {
            Some(name) => name,
            None => {
                return type_error(&format!(
                    "{member}() argument 'errors' must be str, not {}",
                    value::type_name(value)
                ))
            }
        },
    };
    // The common `str.encode(x, errors=...)` shape: the built-in codec table
    // has the same stateless encoder the `encodings` wrapper would call, and
    // no user search function can override it while only the package's own
    // search function is registered. Skipping the Python `CodecInfo` lookup
    // here removes an interpreter callback and its temporaries from the hot
    // encode path. The same shortcut applies to decoding exact `bytes`
    // through UTF-8/ASCII/Latin-1, where the valid-input string builders avoid
    // the code-point buffer entirely. Defaults stay `&str` until the generic
    // `CodecInfo` lookup actually needs values.
    if only_encodings_search_functions() {
        if member == "encode" {
            if let Some(text) = value::as_str(object) {
                if let Some(codec) =
                    fast_codec_for_name(encoding_name).or_else(|| codec_for_name(encoding_name))
                {
                    let mode = match error_mode(errors_name) {
                        Ok(mode) => mode,
                        Err(error) => return error,
                    };
                    return match encode_text(text, codec, &mode) {
                        Ok(bytes) => value::bytes_new(bytes),
                        Err(error) => error,
                    };
                }
            }
        } else if member == "decode" {
            if let Some(data) = value::plain_bytes(object) {
                if let Some(codec) = fast_codec_for_name(encoding_name) {
                    let mode = match error_mode(errors_name) {
                        Ok(mode) => mode,
                        Err(error) => return error,
                    };
                    match decode_value(codec, data, &mode, true) {
                        Ok((text, _)) => return text,
                        Err(error) => return error,
                    }
                }
            }
        }
    }
    let encoding = match encoding_value {
        Some(value) => value,
        None => value::str_alloc("utf-8".to_string()),
    };
    let errors = match errors_value {
        Some(value) => value,
        None => value::str_alloc("strict".to_string()),
    };
    let info = lookup(&[encoding]);
    if exc::pending() {
        return NONE;
    }
    let entry =
        if value::instance_class_value(info) == Some(codecs_codecinfo_class()) {
            crate::core::methods::getattr(info, member.as_ptr(), member.len())
        } else if let Some(items) = value::as_tuple(info) {
            if items.len() != 4 {
                return type_error("codec registry entry is not a 4-tuple");
            }
            if member == "encode" {
                items[0]
            } else {
                items[1]
            }
        } else {
            return type_error("codec registry entry is not a 4-tuple");
        };
    if exc::pending() {
        return NONE;
    }
    let roots = heap::root_values(&[info, object, errors, entry]);
    // A built-in `_codecs` entry is invoked through this module directly. The
    // central `_codecs` specs cap the positional count below the trailing
    // `final` flag the stateless decoder protocol defines (`ascii_decode` and
    // `latin_1_decode` stop at two arguments, `utf_8_encode` at one), so the
    // module dispatcher would reject the trailing flag. Decoding treats its
    // whole input as final — an incomplete trailing sequence is a
    // `UnicodeDecodeError`, not silently unconsumed — and encoding takes
    // `(object, errors)` like CPython's `_codecs.encode`.
    let native_entry = value::as_function(entry).and_then(|function| match &function.body {
        value::FunctionBody::Native { module, name } if *module == "_codecs" => Some(*name),
        _ => None,
    });
    let result = if let Some(function) = native_entry {
        let call_args = [object, errors, value::bool_value(true)];
        let count = if member == "decode" { 3 } else { 2 };
        call(function, &call_args[..count])
    } else {
        let call_args = [object, errors];
        core_builtins::call(entry, call_args.len(), call_args.as_ptr())
    };
    let output = if exc::pending() {
        NONE
    } else if let Some(items) = value::as_tuple(result) {
        items.first().copied().unwrap_or(NONE)
    } else {
        result
    };
    heap::release_roots(roots);
    output
}

/// Encodes `text` with `codec` under `mode`.
fn encode_text(text: &str, codec: Codec, mode: &ErrorMode) -> Result<Vec<u8>, i64> {
    encode_codes(codec, text, mode)
}

/// Decodes `data` with `codec`, applying `mode` to bytes the codec rejects.
fn decode_bytes(data: &[u8], codec: Codec, mode: &ErrorMode) -> Result<String, i64> {
    match codec {
        Codec::Utf8 => {
            if let Ok(text) = std::str::from_utf8(data) {
                return Ok(text.to_owned());
            }
            decode_utf8(data, mode, true).map(|(codes, _)| value::str_from_codes(codes))
        }
        Codec::Ascii => {
            if data.is_ascii() {
                // SAFETY: ASCII is valid UTF-8.
                return Ok(unsafe { String::from_utf8_unchecked(data.to_vec()) });
            }
            decode_ascii(data, mode, true).map(value::str_from_codes)
        }
        Codec::Latin1 => Ok(latin1_string(data)),
        _ => decode_codes(codec, data, mode, true).map(|(codes, _)| value::str_from_codes(codes)),
    }
}

/// Decodes `data` into a Hydro `str` value plus the number of consumed bytes.
///
/// UTF-8/ASCII/Latin-1 valid input builds the string directly from the
/// borrowed bytes (no code-point vector or extra metadata scan); every other
/// codec and every error/incomplete path keeps the code-point engine's exact
/// consumed-offset and error-handler behavior.
fn decode_value(
    codec: Codec,
    data: &[u8],
    mode: &ErrorMode,
    final_: bool,
) -> Result<(i64, usize), i64> {
    match codec {
        Codec::Utf8 => {
            if let Ok(text) = std::str::from_utf8(data) {
                let decoded = if data.is_ascii() {
                    value::str_alloc_ascii_bytes(data)
                } else {
                    let char_len = data.iter().filter(|byte| (**byte & 0xC0) != 0x80).count();
                    value::str_alloc_slice_meta(text, false, char_len)
                };
                return Ok((decoded, data.len()));
            }
            let (codes, consumed) = decode_utf8(data, mode, final_)?;
            Ok((value::str_alloc(value::str_from_codes(codes)), consumed))
        }
        Codec::Ascii => {
            if data.is_ascii() {
                return Ok((value::str_alloc_ascii_bytes(data), data.len()));
            }
            let codes = decode_ascii(data, mode, final_)?;
            Ok((value::str_alloc(value::str_from_codes(codes)), data.len()))
        }
        Codec::Latin1 => Ok((latin1_str_value(data), data.len())),
        _ => {
            let (codes, consumed) = decode_codes(codec, data, mode, final_)?;
            Ok((value::str_alloc(value::str_from_codes(codes)), consumed))
        }
    }
}

/// Decodes `data` with a built-in encoding name and the `surrogatepass`
/// error handler.
///
/// `json.loads` decodes `bytes`/`bytearray` this way after sniffing the
/// encoding (`detect_encoding`). Returns the raised exception value as `Err`
/// when the name is not a native codec or the bytes are invalid.
pub(crate) fn decode_surrogatepass(data: &[u8], encoding: &str) -> Result<String, i64> {
    let Some(codec) = codec_for_name(encoding) else {
        return Err(lookup_error_message(&format!("unknown encoding: {encoding}")));
    };
    decode_bytes(data, codec, &ErrorMode::SurrogatePass)
}

// Filesystem names (`os.fsdecode`/`os.fsencode`)

/// Decodes a filesystem name the way POSIX `os.fsdecode` does.
///
/// The filesystem encoding is UTF-8 under `surrogateescape`, which accepts
/// every byte sequence: an undecodable byte `b` becomes code point `0xDC00+b`.
pub(crate) fn fsdecode(data: &[u8]) -> String {
    match decode_codes(Codec::Utf8, data, &ErrorMode::SurrogateEscape, true) {
        Ok((codes, _)) => value::str_from_codes(codes),
        // `surrogateescape` rejects nothing, so this arm cannot be reached;
        // keep the helper infallible for its `os` callers.
        Err(_) => String::new(),
    }
}

/// Encodes a filesystem name the way POSIX `os.fsencode` does.
///
/// The filesystem encoding is UTF-8 under `surrogateescape`, so code point
/// `0xDC00+b` is written back as the byte `b`.
pub(crate) fn fsencode(text: &str) -> Vec<u8> {
    match encode_codes(Codec::Utf8, text, &ErrorMode::SurrogateEscape) {
        Ok(bytes) => bytes,
        // `surrogateescape` rejects nothing; keep the helper infallible.
        Err(_) => text.as_bytes().to_vec(),
    }
}

/// Decodes bytes with a named built-in codec, as `open(path, encoding=...)`
/// and `bytes.decode(encoding)` do. Any other encoding name raises
/// `LookupError`, exactly like `_codecs.lookup`.
pub(crate) fn decode_with(
    data: &[u8],
    encoding: &str,
    errors: Option<&str>,
) -> Result<String, i64> {
    let codec = codec_for_name(encoding)
        .ok_or_else(|| lookup_error_message(&format!("unknown encoding: {encoding}")))?;
    let mode = error_mode(errors.unwrap_or("strict"))?;
    decode_bytes(data, codec, &mode)
}

/// Encodes text with a named built-in codec. The mirror of [`decode_with`].
pub(crate) fn encode_with(
    text: &str,
    encoding: &str,
    errors: Option<&str>,
) -> Result<Vec<u8>, i64> {
    let codec = codec_for_name(encoding)
        .ok_or_else(|| lookup_error_message(&format!("unknown encoding: {encoding}")))?;
    let mode = error_mode(errors.unwrap_or("strict"))?;
    encode_text(text, codec, &mode)
}

/// `ascii_encode(text, errors='strict')` -> `(bytes, length)`.
fn ascii_encode(args: &[i64]) -> i64 {
    single_byte_encode(args, Codec::Ascii, "ascii_encode")
}

/// `latin_1_encode(text, errors='strict')` -> `(bytes, length)`.
fn latin_1_encode(args: &[i64]) -> i64 {
    single_byte_encode(args, Codec::Latin1, "latin_1_encode")
}

fn single_byte_encode(args: &[i64], codec: Codec, function: &str) -> i64 {
    let Some(text) = value::as_str(args[0]) else {
        return type_error(&format!(
            "{function}() argument 1 must be str, not {}",
            value::type_name(args[0])
        ));
    };
    let errors = match optional_errors_argument(args, 1, function) {
        Ok(errors) => errors,
        Err(error) => return error,
    };
    let mode = match error_mode(errors) {
        Ok(mode) => mode,
        Err(error) => return error,
    };
    let bytes = match encode_single_byte(text, codec, &mode) {
        Ok(bytes) => bytes,
        Err(error) => return error,
    };
    let length = ops::int_result(
        value::str_len(args[0]).unwrap_or_else(|| text.chars().count()) as i64,
    );
    let encoded = value::bytes_new(bytes);
    value::tuple_new(vec![encoded, length])
}

/// `ascii_decode(data, errors='strict')` -> `(text, consumed)`.
fn ascii_decode(args: &[i64]) -> i64 {
    single_byte_decode(args, Codec::Ascii, "ascii_decode")
}

/// `latin_1_decode(data, errors='strict')` -> `(text, consumed)`.
fn latin_1_decode(args: &[i64]) -> i64 {
    single_byte_decode(args, Codec::Latin1, "latin_1_decode")
}

fn single_byte_decode(args: &[i64], codec: Codec, function: &str) -> i64 {
    let data = match bytes_argument(function, args[0]) {
        Ok(data) => data,
        Err(error) => return error,
    };
    let errors = match optional_errors_argument(args, 1, function) {
        Ok(errors) => errors,
        Err(error) => return error,
    };
    let mode = match error_mode(errors) {
        Ok(mode) => mode,
        Err(error) => return error,
    };
    let (text, consumed) = match decode_value(codec, data, &mode, true) {
        Ok(decoded) => decoded,
        Err(error) => return error,
    };
    value::tuple_new(vec![text, ops::int_result(consumed as i64)])
}

fn utf_8_encode(args: &[i64]) -> i64 {
    encode_entry(args, Codec::Utf8, "utf_8_encode")
}

fn utf_8_decode(args: &[i64]) -> i64 {
    decode_entry(args, Codec::Utf8, "utf_8_decode")
}

/// Shared stateless encoder entry: `(text, errors='strict')` ->
/// `(bytes, length)`.
fn encode_entry(args: &[i64], codec: Codec, function: &str) -> i64 {
    let Some(text) = value::as_str(args[0]) else {
        return type_error(&format!(
            "{function}() argument 1 must be str, not {}",
            value::type_name(args[0])
        ));
    };
    let errors = match optional_errors_argument(args, 1, function) {
        Ok(errors) => errors,
        Err(error) => return error,
    };
    let mode = match error_mode(errors) {
        Ok(mode) => mode,
        Err(error) => return error,
    };
    let length = ops::int_result(
        value::str_len(args[0]).unwrap_or_else(|| value::str_codes(text).count()) as i64,
    );
    // `rot-13` is the one text transform: it maps `str` to `str` (never to
    // bytes), so the stateless entry returns its payload unchanged as text.
    if codec == Codec::Rot13 {
        return value::tuple_new(vec![value::str_alloc(rot13_text(text)), length]);
    }
    let bytes = match encode_codes(codec, text, &mode) {
        Ok(bytes) => bytes,
        Err(error) => return error,
    };
    value::tuple_new(vec![value::bytes_new(bytes), length])
}

/// Shared stateless decoder entry: `(data, errors='strict'[, final])` ->
/// `(text, consumed)`.
fn decode_entry(args: &[i64], codec: Codec, function: &str) -> i64 {
    // `rot-13` decodes `str` to `str` (it is its own inverse). The `errors`
    // argument is not consulted for this text transform.
    if codec == Codec::Rot13 {
        let Some(text) = value::as_str(args[0]) else {
            return type_error(&format!(
                "{function}() argument 1 must be str, not {}",
                value::type_name(args[0])
            ));
        };
        let length = ops::int_result(value::str_codes(text).count() as i64);
        return value::tuple_new(vec![value::str_alloc(rot13_text(text)), length]);
    }
    // CPython's `unicode_escape`/`raw_unicode_escape` decoders accept a `str`
    // as well as bytes-like input: the code points are processed exactly like
    // the UTF-8 bytes of that string (`codecs.decode("é\\n",
    // "unicode-escape") == "Ã©\\n"`). Every other stateless decoder rejects a
    // str with the usual bytes-like TypeError.
    let data: &'static [u8] = if let Some(data) = value::as_bytes(args[0]) {
        data
    } else if matches!(codec, Codec::UnicodeEscape | Codec::RawUnicodeEscape) {
        match value::as_str(args[0]) {
            Some(text) => text.as_bytes(),
            None => match bytes_argument(function, args[0]) {
                Ok(data) => data,
                Err(error) => return error,
            },
        }
    } else {
        match bytes_argument(function, args[0]) {
            Ok(data) => data,
            Err(error) => return error,
        }
    };
    let errors = match optional_errors_argument(args, 1, function) {
        Ok(errors) => errors,
        Err(error) => return error,
    };
    let mode = match error_mode(errors) {
        Ok(mode) => mode,
        Err(error) => return error,
    };
    let final_ = args.get(2).copied().map(value::truthy).unwrap_or(false);
    match decode_value(codec, data, &mode, final_) {
        Ok((text, consumed)) => value::tuple_new(vec![text, ops::int_result(consumed as i64)]),
        Err(error) => error,
    }
}

/// Looks up one code point in a `charmap` encoding mapping.
///
/// `mapping` is the optional third argument of `charmap_encode`: `None` is the
/// identity table limited to code points below 0x100; a dict maps a code point
/// to `bytes` (appended verbatim), an integer byte value, or `None`
/// (undefined).
fn charmap_encode_lookup(mapping: i64, code: u32) -> Result<Option<Vec<u8>>, i64> {
    if mapping == NONE {
        return Ok((code <= 0xff).then(|| vec![code as u8]));
    }
    let Some(pairs) = value::as_dict(mapping) else {
        return Err(type_error("character mapping must be a dict"));
    };
    let Some((_, item)) = pairs
        .iter()
        .find(|(key, _)| value::as_integer(*key) == Some(i64::from(code)))
    else {
        return Ok(None);
    };
    if *item == NONE {
        return Ok(None);
    }
    if let Some(byte) = value::as_integer(*item) {
        if !(0..256).contains(&byte) {
            return Err(type_error("character mapping must be in range(256)"));
        }
        return Ok(Some(vec![byte as u8]));
    }
    if let Some(bytes) = value::as_bytes(*item) {
        return Ok(Some(bytes.to_vec()));
    }
    Err(type_error(&format!(
        "character mapping must return integer, bytes or None, not {}",
        value::type_name(*item)
    )))
}

/// Encodes replacement text through the charmap table, reporting an undefined
/// character against the original span.
fn charmap_encode_text(
    mapping: i64,
    replacement: &str,
    original: &str,
    start: usize,
    end: usize,
    out: &mut Vec<u8>,
) -> Result<(), i64> {
    for code in value::str_codes(replacement) {
        match charmap_encode_lookup(mapping, code)? {
            Some(bytes) => out.extend_from_slice(&bytes),
            None => {
                return Err(unicode_encode_error(
                    Codec::Charmap,
                    original,
                    start,
                    end,
                    "character maps to <undefined>",
                ))
            }
        }
    }
    Ok(())
}

/// `charmap_encode(text, errors='strict', mapping=None)` -> `(bytes, length)`.
fn charmap_encode_entry(args: &[i64]) -> i64 {
    let Some(text) = value::as_str(args[0]) else {
        return type_error(&format!(
            "charmap_encode() argument 1 must be str, not {}",
            value::type_name(args[0])
        ));
    };
    let errors = match optional_errors_argument(args, 1, "charmap_encode") {
        Ok(errors) => errors,
        Err(error) => return error,
    };
    let mode = match error_mode(errors) {
        Ok(mode) => mode,
        Err(error) => return error,
    };
    let mapping = args.get(2).copied().unwrap_or(NONE);
    let codes: Vec<u32> = value::str_codes(text).collect();
    let mut out = Vec::with_capacity(codes.len());
    let mut index = 0usize;
    while index < codes.len() {
        match charmap_encode_lookup(mapping, codes[index]) {
            Ok(Some(bytes)) => {
                out.extend_from_slice(&bytes);
                index += 1;
            }
            Ok(None) => {
                let start = index;
                let mut end = index + 1;
                if !matches!(mode, ErrorMode::Custom(_, _)) {
                    while end < codes.len()
                        && matches!(charmap_encode_lookup(mapping, codes[end]), Ok(None))
                    {
                        end += 1;
                    }
                }
                match &mode {
                    ErrorMode::Strict
                    | ErrorMode::SurrogateEscape
                    | ErrorMode::SurrogatePass => {
                        return unicode_encode_error(
                            Codec::Charmap,
                            text,
                            start,
                            end,
                            "character maps to <undefined>",
                        )
                    }
                    ErrorMode::Ignore => {}
                    ErrorMode::Replace => {
                        for _ in start..end {
                            if let Err(error) = charmap_encode_text(
                                mapping, "?", text, start, end, &mut out,
                            ) {
                                return error;
                            }
                        }
                    }
                    ErrorMode::BackslashReplace => {
                        for &code in &codes[start..end] {
                            if let Err(error) = charmap_encode_text(
                                mapping,
                                &escaped_code(code),
                                text,
                                start,
                                end,
                                &mut out,
                            ) {
                                return error;
                            }
                        }
                    }
                    ErrorMode::NameReplace => {
                        for &code in &codes[start..end] {
                            if let Err(error) = charmap_encode_text(
                                mapping,
                                &namereplace_escape(code),
                                text,
                                start,
                                end,
                                &mut out,
                            ) {
                                return error;
                            }
                        }
                    }
                    ErrorMode::XmlCharrefReplace => {
                        for &code in &codes[start..end] {
                            if let Err(error) = charmap_encode_text(
                                mapping,
                                &format!("&#{code};"),
                                text,
                                start,
                                end,
                                &mut out,
                            ) {
                                return error;
                            }
                        }
                    }
                    ErrorMode::Custom(handler, _) => {
                        let exception = encode_exception_value(
                            Codec::Charmap,
                            text,
                            start,
                            end,
                            "character maps to <undefined>",
                        );
                        let result = core_builtins::call(*handler, 1, [exception].as_ptr());
                        if exc::pending() {
                            return result;
                        }
                        let (replacement, position) = match encode_handler_result(result) {
                            Ok(valid) => valid,
                            Err(error) => return error,
                        };
                        match replacement {
                            EncodeReplacement::Bytes(bytes) => out.extend_from_slice(bytes),
                            EncodeReplacement::Text(replacement_text) => {
                                if let Err(error) = charmap_encode_text(
                                    mapping,
                                    replacement_text,
                                    text,
                                    start,
                                    end,
                                    &mut out,
                                ) {
                                    return error;
                                }
                            }
                        }
                        if position < 0 || position > codes.len() as i64 {
                            return exc::raise_with_message(
                                INDEX_ERROR,
                                &format!("position {position} from error handler out of bounds"),
                            );
                        }
                        index = position as usize;
                        continue;
                    }
                }
                index = end;
            }
            Err(error) => return error,
        }
    }
    let length = ops::int_result(codes.len() as i64);
    value::tuple_new(vec![value::bytes_new(out), length])
}

/// Looks up one byte in a `charmap` decoding mapping, returning the code
/// points it expands to (`None` means undefined).
fn charmap_decode_lookup(mapping: i64, byte: u8) -> Result<Option<Vec<u32>>, i64> {
    if mapping == NONE {
        return Ok(Some(vec![u32::from(byte)]));
    }
    if let Some(text) = value::as_str(mapping) {
        return Ok(value::str_codes(text).nth(usize::from(byte)).map(|code| vec![code]));
    }
    let Some(pairs) = value::as_dict(mapping) else {
        return Err(type_error("character mapping must be a dict or a string"));
    };
    let Some((_, item)) = pairs
        .iter()
        .find(|(key, _)| value::as_integer(*key) == Some(i64::from(byte)))
    else {
        return Ok(None);
    };
    if *item == NONE {
        return Ok(None);
    }
    if let Some(code) = value::as_integer(*item) {
        if !(0..0x110000).contains(&code) {
            return Err(type_error("character mapping must be in range(0x110000)"));
        }
        return Ok(Some(vec![code as u32]));
    }
    if let Some(text) = value::as_str(*item) {
        return Ok(Some(value::str_codes(text).collect()));
    }
    Err(type_error(&format!(
        "character mapping must return integer, None or str, not {}",
        value::type_name(*item)
    )))
}

/// `charmap_decode(data, errors='strict', mapping=None)` -> `(str, consumed)`.
fn charmap_decode_entry(args: &[i64]) -> i64 {
    let data = match bytes_argument("charmap_decode", args[0]) {
        Ok(data) => data,
        Err(error) => return error,
    };
    let errors = match optional_errors_argument(args, 1, "charmap_decode") {
        Ok(errors) => errors,
        Err(error) => return error,
    };
    let mode = match error_mode(errors) {
        Ok(mode) => mode,
        Err(error) => return error,
    };
    let mapping = args.get(2).copied().unwrap_or(NONE);
    let mut out: Vec<u32> = Vec::with_capacity(data.len());
    let mut index = 0usize;
    while index < data.len() {
        match charmap_decode_lookup(mapping, data[index]) {
            Ok(Some(codes)) => {
                out.extend_from_slice(&codes);
                index += 1;
            }
            Ok(None) => {
                let start = index;
                match &mode {
                    ErrorMode::Strict
                    | ErrorMode::SurrogateEscape
                    | ErrorMode::SurrogatePass => {
                        return unicode_decode_error(
                            Codec::Charmap,
                            data,
                            start,
                            start + 1,
                            "character maps to <undefined>",
                        )
                    }
                    ErrorMode::Ignore => {}
                    ErrorMode::Replace => out.push(0xFFFD),
                    ErrorMode::BackslashReplace => push_escaped_byte(&mut out, data[start]),
                    ErrorMode::NameReplace | ErrorMode::XmlCharrefReplace => {
                        return type_error(
                            "don't know how to handle UnicodeDecodeError in error callback",
                        )
                    }
                    ErrorMode::Custom(handler, _) => {
                        let exception = decode_exception_value(
                            Codec::Charmap,
                            data,
                            start,
                            start + 1,
                            "character maps to <undefined>",
                        );
                        let result = core_builtins::call(*handler, 1, [exception].as_ptr());
                        if exc::pending() {
                            return result;
                        }
                        let (replacement, position) = match error_handler_result(result) {
                            Ok(valid) => valid,
                            Err(error) => return error,
                        };
                        if position < 0 || position > data.len() as i64 {
                            return exc::raise_with_message(
                                INDEX_ERROR,
                                &format!("position {position} from error handler out of bounds"),
                            );
                        }
                        out.extend(value::str_codes(replacement));
                        index = position as usize;
                        continue;
                    }
                }
                index += 1;
            }
            Err(error) => return error,
        }
    }
    let consumed = ops::int_result(data.len() as i64);
    value::tuple_new(vec![value::str_alloc(value::str_from_codes(out)), consumed])
}

/// `charmap_build(map)` -> the encoding table for a 256-entry decoding
/// string: every character of `map` maps to the byte index holding it.
///
/// CPython's C implementation returns an opaque trie; every consumer in the
/// stdlib (`encodings/*.py` pass it back to `charmap_encode`) only needs a
/// code-point -> byte mapping, which is the dict form here.
fn charmap_build(args: &[i64]) -> i64 {
    let Some(map) = value::as_str(args[0]) else {
        return type_error(&format!(
            "charmap_build() argument 1 must be str, not {}",
            value::type_name(args[0])
        ));
    };
    let codes: Vec<u32> = value::str_codes(map).take(256).collect();
    if codes.is_empty() {
        return type_error("charmap_build() argument must not be an empty string");
    }
    let mut pairs = Vec::with_capacity(codes.len());
    for (index, code) in codes.into_iter().enumerate() {
        pairs.push((
            ops::int_result(i64::from(code)),
            ops::int_result(index as i64),
        ));
    }
    value::dict_new(pairs)
}

/// `make_identity_dict(rng)` -> `{item: item}` for every item yielded.
fn make_identity_dict(args: &[i64]) -> i64 {
    let iterator = crate::iter::iter_new(args[0]);
    if exc::pending() {
        return NONE;
    }
    let mut pairs = Vec::new();
    loop {
        let mut item = NONE;
        let status = crate::iter::iter_next(iterator, &mut item);
        if exc::pending() {
            return NONE;
        }
        if status == 0 {
            break;
        }
        pairs.push((item, item));
    }
    value::dict_new(pairs)
}

/// `make_encoding_map(decoding_map)` -> the inverse mapping.
///
/// A target that several keys decode to is ambiguous, so it is stored as
/// `None` and the charmap encoder reports it as undefined.
fn make_encoding_map(args: &[i64]) -> i64 {
    let Some(source) = value::as_dict(args[0]) else {
        return type_error(&format!(
            "make_encoding_map() argument must be a dict, not {}",
            value::type_name(args[0])
        ));
    };
    let mut pairs: Vec<(i64, i64)> = Vec::with_capacity(source.len());
    for (key, item) in source {
        match pairs
            .iter_mut()
            .find(|(target, _)| crate::core::container::equals(*target, *item))
        {
            Some(slot) => slot.1 = NONE,
            None => pairs.push((*item, *key)),
        }
    }
    value::dict_new(pairs)
}

/// Encodes `text` as UTF-8, including the lone surrogates a runtime string
/// may hold.
fn encode_utf8(text: &str, mode: &ErrorMode) -> Result<Vec<u8>, i64> {
    // A lone surrogate is stored as U+F0000..U+F07FF, whose UTF-8 lead byte is
    // 0xF3. Without that byte the payload is already the encoded form.
    if !text.as_bytes().contains(&0xF3) {
        return Ok(text.as_bytes().to_vec());
    }
    let codes: Vec<u32> = value::str_codes(text).collect();
    let mut out = Vec::with_capacity(text.len());
    let mut index = 0usize;
    while index < codes.len() {
        let code = codes[index];
        if !value::is_surrogate_code(code) {
            let character = char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER);
            let mut buffer = [0u8; 4];
            out.extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
            index += 1;
            continue;
        }
        let start = index;
        let mut end = index + 1;
        match mode {
            ErrorMode::SurrogatePass => {
                let (first, second, third) = surrogate_utf8_bytes(code);
                out.extend_from_slice(&[first, second, third]);
                index += 1;
                continue;
            }
            ErrorMode::SurrogateEscape => {
                if (0xDC80..=0xDCFF).contains(&code) {
                    out.push((code - 0xDC00) as u8);
                    index += 1;
                    continue;
                }
                return Err(unicode_encode_error(
                    Codec::Utf8,
                    text,
                    start,
                    end,
                    "surrogates not allowed",
                ));
            }
            // Consecutive unencodable code points share one report.
            ErrorMode::Strict | ErrorMode::Ignore | ErrorMode::Replace => {
                while end < codes.len() && value::is_surrogate_code(codes[end]) {
                    end += 1;
                }
            }
            _ => {}
        }
        match mode {
            ErrorMode::Strict => {
                return Err(unicode_encode_error(
                    Codec::Utf8,
                    text,
                    start,
                    end,
                    "surrogates not allowed",
                ));
            }
            ErrorMode::Ignore => {}
            ErrorMode::Replace => out.resize(out.len() + (end - start), b'?'),
            ErrorMode::BackslashReplace => {
                for &code in &codes[start..end] {
                    out.extend_from_slice(escaped_code(code).as_bytes());
                }
            }
            ErrorMode::NameReplace => {
                for &code in &codes[start..end] {
                    out.extend_from_slice(escaped_code(code).as_bytes());
                }
            }
            ErrorMode::XmlCharrefReplace => {
                for &code in &codes[start..end] {
                    out.extend_from_slice(format!("&#{code};").as_bytes());
                }
            }
            ErrorMode::Custom(handler, _) => {
                let exception =
                    encode_exception_value(Codec::Utf8, text, start, end, "surrogates not allowed");
                let result = core_builtins::call(*handler, 1, [exception].as_ptr());
                if exc::pending() {
                    return Err(result);
                }
                let (replacement, position) = encode_handler_result(result)?;
                match replacement {
                    EncodeReplacement::Bytes(bytes) => out.extend_from_slice(bytes),
                    EncodeReplacement::Text(text) => {
                        for code in value::str_codes(text) {
                            match char::from_u32(code) {
                                Some(character) => {
                                    let mut buffer = [0u8; 4];
                                    out.extend_from_slice(
                                        character.encode_utf8(&mut buffer).as_bytes(),
                                    );
                                }
                                None => {
                                    return Err(unicode_encode_error(
                                        Codec::Utf8,
                                        text,
                                        start,
                                        end,
                                        "surrogates not allowed",
                                    ))
                                }
                            }
                        }
                    }
                }
                if position < 0 || position > codes.len() as i64 {
                    return Err(exc::raise_with_message(
                        INDEX_ERROR,
                        &format!("position {position} from error handler out of bounds"),
                    ));
                }
                index = position as usize;
                continue;
            }
            ErrorMode::SurrogatePass | ErrorMode::SurrogateEscape => unreachable!(),
        }
        index = end;
    }
    Ok(out)
}

/// The generalized UTF-8 encoding of a lone surrogate, as CPython's
/// `surrogatepass` handler produces it.
fn surrogate_utf8_bytes(code: u32) -> (u8, u8, u8) {
    (
        0xE0 | ((code >> 12) as u8),
        0x80 | (((code >> 6) & 0x3F) as u8),
        0x80 | ((code & 0x3F) as u8),
    )
}

/// Decodes `data` as UTF-8 into Python code points.
///
/// Returns `(codes, consumed_bytes)`. With `final == false` an incomplete
/// trailing sequence is left unconsumed; `surrogatepass` accepts the
/// generalized surrogate forms instead of rejecting them.
fn decode_utf8(data: &[u8], mode: &ErrorMode, final_: bool) -> Result<(Vec<u32>, usize), i64> {
    // Valid UTF-8 (the overwhelmingly common input) needs no per-byte state
    // machine and no error handling; `str::from_utf8` rejects surrogates and
    // overlong forms exactly like the strict decoder below.
    if let Ok(text) = std::str::from_utf8(data) {
        return Ok((text.chars().map(|character| character as u32).collect(), data.len()));
    }
    let mut out = Vec::with_capacity(data.len());
    let mut offset = 0usize;
    while offset < data.len() {
        let first = data[offset];
        if first < 0x80 {
            out.push(first as u32);
            offset += 1;
            continue;
        }
        let (width, minimum) = match first {
            0xC2..=0xDF => (2usize, 0x80u32),
            0xE0..=0xEF => (3, 0x800),
            0xF0..=0xF4 => (4, 0x10000),
            _ => (0, 0),
        };
        if width == 0 {
            offset = decode_error(
                Codec::Utf8,
                data,
                offset,
                offset + 1,
                decode_reason(first),
                mode,
                final_,
                &mut out,
            )?;
            continue;
        }
        if offset + width > data.len() {
            if !final_ {
                return Ok((out, offset));
            }
            offset = decode_error(
                Codec::Utf8,
                data,
                offset,
                data.len(),
                "unexpected end of data",
                mode,
                final_,
                &mut out,
            )?;
            continue;
        }
        let mut code = (first as u32) & (0x7F >> width);
        let mut valid = true;
        for step in 1..width {
            let continuation = data[offset + step];
            if continuation & 0xC0 != 0x80 {
                valid = false;
                break;
            }
            code = (code << 6) | (continuation as u32 & 0x3F);
        }
        if !valid || code < minimum || code > 0x10_FFFF {
            offset = decode_error(
                Codec::Utf8,
                data,
                offset,
                offset + 1,
                decode_reason(first),
                mode,
                final_,
                &mut out,
            )?;
            continue;
        }
        if value::is_surrogate_code(code) && !matches!(mode, ErrorMode::SurrogatePass) {
            offset = decode_error(
                Codec::Utf8,
                data,
                offset,
                offset + 1,
                "invalid continuation byte",
                mode,
                final_,
                &mut out,
            )?;
            continue;
        }
        out.push(code);
        offset += width;
    }
    Ok((out, offset))
}

/// Applies `mode` to one rejected input span and returns the resume offset.
///
/// `final_` only matters for the incomplete-sequence case some codecs report
/// as `unexpected end of data`.
#[allow(clippy::too_many_arguments)]
fn decode_error(
    codec: Codec,
    data: &[u8],
    start: usize,
    end: usize,
    reason: &str,
    mode: &ErrorMode,
    final_: bool,
    out: &mut Vec<u32>,
) -> Result<usize, i64> {
    let _ = final_;
    let width = end.saturating_sub(start).max(1);
    match mode {
        ErrorMode::Strict | ErrorMode::SurrogatePass => {
            Err(unicode_decode_error(codec, data, start, end, reason))
        }
        ErrorMode::Ignore => Ok(end.max(start + 1)),
        ErrorMode::Replace => {
            out.push(0xFFFD);
            Ok(end.max(start + 1))
        }
        ErrorMode::SurrogateEscape => {
            // PEP 383 consumes up to four consecutive non-ASCII bytes from
            // the start of the span; an ASCII byte stops the escape, and a
            // span that starts with one is left unhandled (CPython's handler
            // refuses to escape ASCII and re-raises the original error).
            let mut consumed = 0usize;
            while consumed < 4 && start + consumed < data.len() {
                let byte = data[start + consumed];
                if byte < 0x80 {
                    break;
                }
                out.push(0xDC00 + u32::from(byte));
                consumed += 1;
            }
            if consumed == 0 {
                return Err(unicode_decode_error(codec, data, start, end, reason));
            }
            Ok(start + consumed)
        }
        ErrorMode::BackslashReplace => {
            for byte in &data[start..end.max(start + 1)] {
                push_escaped_byte(out, *byte);
            }
            Ok(end.max(start + 1))
        }
        ErrorMode::NameReplace | ErrorMode::XmlCharrefReplace => Err(type_error(
            "don't know how to handle UnicodeDecodeError in error callback",
        )),
        ErrorMode::Custom(handler, _) => {
            let exception = decode_exception_value(codec, data, start, end, reason);
            let result = core_builtins::call(*handler, 1, [exception].as_ptr());
            if exc::pending() {
                return Err(result);
            }
            let (replacement, position) = error_handler_result(result)?;
            if position < 0 || position > data.len() as i64 {
                return Err(exc::raise_with_message(
                    INDEX_ERROR,
                    &format!("position {position} from error handler out of bounds"),
                ));
            }
            out.extend(value::str_codes(replacement));
            let _ = width;
            Ok(position as usize)
        }
    }
}

/// Appends the `\xNN` escape of one byte to a code-point buffer.
fn push_escaped_byte(out: &mut Vec<u32>, byte: u8) {
    out.push(u32::from(b'\\'));
    out.push(u32::from(b'x'));
    for nibble in [byte >> 4, byte & 0x0F] {
        out.push(u32::from(hex_digit(nibble)));
    }
}

/// Lowercase hexadecimal digit for `value` (`0..=15`).
fn hex_digit(value: u8) -> u8 {
    match value {
        0..=9 => b'0' + value,
        _ => b'a' + (value - 10),
    }
}

/// Strict/ignore/replace/surrogateescape/custom-handler ASCII decoding.
///
/// CPython reports every rejected byte on its own, so the error span is
/// always one byte wide. Latin-1 never reaches this path.
fn decode_ascii(data: &[u8], mode: &ErrorMode, final_: bool) -> Result<Vec<u32>, i64> {
    const REASON: &str = "ordinal not in range(128)";
    let mut out = Vec::with_capacity(data.len());
    let mut offset = 0usize;
    while offset < data.len() {
        let byte = data[offset];
        if byte < 0x80 {
            out.push(u32::from(byte));
            offset += 1;
            continue;
        }
        offset = decode_error(
            Codec::Ascii,
            data,
            offset,
            offset + 1,
            REASON,
            mode,
            final_,
            &mut out,
        )?;
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Cross-codec engines
// ---------------------------------------------------------------------------

/// The byte a `surrogateescape` code point stands for.
///
/// PEP 383 maps undecodable byte `b` to code point `0xDC00 + b`; the byte
/// range that can be escaped this way is `0x80..=0xFF`.
fn surrogate_escape_byte(code: u32) -> Option<u8> {
    (0xDC80..=0xDCFF)
        .contains(&code)
        .then(|| (code - 0xDC00) as u8)
}

/// Whether this host stores UTF-16/UTF-32 code units big-endian first.
const NATIVE_BIG_ENDIAN: bool = cfg!(target_endian = "big");

/// Encodes `text` with `codec` under `mode`.
fn encode_codes(codec: Codec, text: &str, mode: &ErrorMode) -> Result<Vec<u8>, i64> {
    match codec {
        Codec::Utf8 => encode_utf8(text, mode),
        Codec::Utf8Sig => {
            let mut out = vec![0xEF, 0xBB, 0xBF];
            out.extend_from_slice(&encode_utf8(text, mode)?);
            Ok(out)
        }
        Codec::Ascii | Codec::Latin1 | Codec::Charmap => encode_single_byte(text, codec, mode),
        Codec::Utf16 => encode_utf16(codec, text, NATIVE_BIG_ENDIAN, true, mode),
        Codec::Utf16Le => encode_utf16(codec, text, false, false, mode),
        Codec::Utf16Be => encode_utf16(codec, text, true, false, mode),
        Codec::Utf32 => encode_utf32(codec, text, NATIVE_BIG_ENDIAN, true, mode),
        Codec::Utf32Le => encode_utf32(codec, text, false, false, mode),
        Codec::Utf32Be => encode_utf32(codec, text, true, false, mode),
        Codec::Utf7 => iconv_encode("UTF-7", codec, text, mode),
        Codec::UnicodeEscape => Ok(encode_unicode_escape(text, false)),
        Codec::RawUnicodeEscape => Ok(encode_unicode_escape(text, true)),
        Codec::Rot13 => Ok(rot13_bytes(text)),
        Codec::Punycode => Ok(punycode_encode(text)),
        Codec::Undefined => Err(exc::raise_with_message(UNICODE_ERROR, "undefined encoding")),
        Codec::Charset { charset, .. } => iconv_encode(charset, codec, text, mode),
        Codec::Multibyte { prog } => multibyte_encode(prog, text, mode),
    }
}

/// Decodes `data` with `codec`, applying `mode` to the spans it rejects.
///
/// With `final_ == false` an incomplete trailing sequence is left unconsumed,
/// as the incremental codec contract requires.
fn decode_codes(
    codec: Codec,
    data: &[u8],
    mode: &ErrorMode,
    final_: bool,
) -> Result<(Vec<u32>, usize), i64> {
    match codec {
        Codec::Utf8 => decode_utf8(data, mode, final_),
        Codec::Utf8Sig => decode_utf8_sig(data, mode, final_),
        Codec::Ascii => decode_ascii(data, mode, final_).map(|codes| (codes, data.len())),
        // Latin-1 (and the mapping-less `charmap`) is a total byte-to-code
        // point mapping, so no error handler can be consulted.
        Codec::Latin1 | Codec::Charmap => Ok((
            data.iter().map(|byte| u32::from(*byte)).collect(),
            data.len(),
        )),
        Codec::Utf16 => decode_utf16(data, codec, mode, final_, NATIVE_BIG_ENDIAN, true),
        Codec::Utf16Le => decode_utf16(data, codec, mode, final_, false, false),
        Codec::Utf16Be => decode_utf16(data, codec, mode, final_, true, false),
        Codec::Utf32 => decode_utf32(data, codec, mode, final_, NATIVE_BIG_ENDIAN, true),
        Codec::Utf32Le => decode_utf32(data, codec, mode, final_, false, false),
        Codec::Utf32Be => decode_utf32(data, codec, mode, final_, true, false),
        Codec::Utf7 => iconv_decode("UTF-7", codec, data, mode, final_),
        Codec::UnicodeEscape => decode_unicode_escape(data, codec, false, mode, final_),
        Codec::RawUnicodeEscape => decode_unicode_escape(data, codec, true, mode, final_),
        Codec::Rot13 => Ok((rot13_codes(data), data.len())),
        Codec::Punycode => Ok((punycode_decode(data, mode)?, data.len())),
        Codec::Undefined => Err(exc::raise_with_message(UNICODE_ERROR, "undefined encoding")),
        Codec::Charset { charset, .. } => iconv_decode(charset, codec, data, mode, final_),
        Codec::Multibyte { prog } => multibyte_decode(prog, data, mode, final_),
    }
}

/// Encodes `text` as UTF-16, optionally preceded by a byte-order mark.
///
/// UTF-16 strict encoding rejects lone surrogates, matching CPython's
/// `UnicodeEncodeError`; `surrogatepass` still writes them as code units.
fn encode_utf16(
    codec: Codec,
    text: &str,
    big_endian: bool,
    bom: bool,
    mode: &ErrorMode,
) -> Result<Vec<u8>, i64> {
    let mut out = Vec::with_capacity(text.len() * 2 + 2);
    if bom {
        out.extend_from_slice(if big_endian {
            &[0xFE, 0xFF]
        } else {
            &[0xFF, 0xFE]
        });
    }
    let codes: Vec<u32> = value::str_codes(text).collect();
    let mut index = 0usize;
    while index < codes.len() {
        let code = codes[index];
        if !value::is_surrogate_code(code) {
            push_utf16_unit(&mut out, code, big_endian);
            index += 1;
            continue;
        }
        // CPython reports one surrogate per error span for UTF-16 (unlike
        // UTF-8, which lumps a run of surrogates into one "positions 0-1"
        // report).
        let start = index;
        match mode {
            ErrorMode::SurrogatePass => {
                push_utf16_unit(&mut out, code, big_endian);
                index += 1;
            }
            ErrorMode::Strict | ErrorMode::SurrogateEscape => {
                return Err(unicode_encode_error(
                    codec,
                    text,
                    start,
                    start + 1,
                    "surrogates not allowed",
                ));
            }
            ErrorMode::Ignore => index += 1,
            ErrorMode::Replace => {
                push_utf16_unit(&mut out, u32::from(b'?'), big_endian);
                index += 1;
            }
            ErrorMode::BackslashReplace => {
                push_utf16_text(&mut out, &escaped_code(code), big_endian, codec)?;
                index += 1;
            }
            ErrorMode::NameReplace => {
                push_utf16_text(&mut out, &namereplace_escape(code), big_endian, codec)?;
                index += 1;
            }
            ErrorMode::XmlCharrefReplace => {
                push_utf16_text(&mut out, &format!("&#{code};"), big_endian, codec)?;
                index += 1;
            }
            ErrorMode::Custom(handler, _) => {
                let exception =
                    encode_exception_value(codec, text, start, start + 1, "surrogates not allowed");
                let result = core_builtins::call(*handler, 1, [exception].as_ptr());
                if exc::pending() {
                    return Err(result);
                }
                let (replacement, position) = encode_handler_result(result)?;
                if position < 0 || position > codes.len() as i64 {
                    return Err(exc::raise_with_message(
                        INDEX_ERROR,
                        &format!("position {position} from error handler out of bounds"),
                    ));
                }
                match replacement {
                    EncodeReplacement::Bytes(bytes) => out.extend_from_slice(bytes),
                    EncodeReplacement::Text(replacement_text) => {
                        push_utf16_text(&mut out, replacement_text, big_endian, codec)?;
                    }
                }
                index = position as usize;
            }
        }
    }
    Ok(out)
}

/// Writes one code point as UTF-16 code units (surrogates included, as the
/// `surrogatepass` handler requires).
fn push_utf16_unit(out: &mut Vec<u8>, code: u32, big_endian: bool) {
    let mut units = [0u16; 2];
    let count = if code <= 0xFFFF {
        units[0] = code as u16;
        1
    } else {
        let offset = code - 0x1_0000;
        units[0] = 0xD800 + ((offset >> 10) as u16 & 0x3FF);
        units[1] = 0xDC00 + (offset as u16 & 0x3FF);
        2
    };
    for unit in &units[..count] {
        if big_endian {
            out.extend_from_slice(&unit.to_be_bytes());
        } else {
            out.extend_from_slice(&unit.to_le_bytes());
        }
    }
}

/// Encodes replacement text (an error-handler escape) with the same UTF-16
/// codec and strict surrogate rules, matching CPython's re-encoding of a
/// handler result.
fn push_utf16_text(
    out: &mut Vec<u8>,
    text: &str,
    big_endian: bool,
    codec: Codec,
) -> Result<(), i64> {
    for code in value::str_codes(text) {
        if value::is_surrogate_code(code) {
            return Err(unicode_encode_error(
                codec,
                text,
                0,
                1,
                "surrogates not allowed",
            ));
        }
        push_utf16_unit(out, code, big_endian);
    }
    Ok(())
}

/// Encodes `text` as UTF-32, optionally preceded by a byte-order mark.
///
/// Lone surrogates follow the active error mode: `surrogatepass` writes the
/// surrogate value (CPython's generalized form), `strict`/`surrogateescape`
/// raise "surrogates not allowed", and the escape handlers re-encode their
/// replacement text in UTF-32.
fn encode_utf32(
    codec: Codec,
    text: &str,
    big_endian: bool,
    bom: bool,
    mode: &ErrorMode,
) -> Result<Vec<u8>, i64> {
    let mut out = Vec::with_capacity(text.len() * 4 + 4);
    if bom {
        out.extend_from_slice(if big_endian {
            &[0x00, 0x00, 0xFE, 0xFF]
        } else {
            &[0xFF, 0xFE, 0x00, 0x00]
        });
    }
    let codes: Vec<u32> = value::str_codes(text).collect();
    let mut index = 0usize;
    while index < codes.len() {
        let code = codes[index];
        if !value::is_surrogate_code(code) {
            push_utf32_unit(&mut out, code, big_endian);
            index += 1;
            continue;
        }
        let start = index;
        match mode {
            ErrorMode::SurrogatePass => {
                push_utf32_unit(&mut out, code, big_endian);
                index += 1;
            }
            ErrorMode::Strict | ErrorMode::SurrogateEscape => {
                return Err(unicode_encode_error(
                    codec,
                    text,
                    start,
                    start + 1,
                    "surrogates not allowed",
                ));
            }
            ErrorMode::Ignore => index += 1,
            ErrorMode::Replace => {
                push_utf32_unit(&mut out, u32::from(b'?'), big_endian);
                index += 1;
            }
            ErrorMode::BackslashReplace => {
                push_utf32_text(&mut out, &escaped_code(code), big_endian, codec)?;
                index += 1;
            }
            ErrorMode::NameReplace => {
                push_utf32_text(&mut out, &namereplace_escape(code), big_endian, codec)?;
                index += 1;
            }
            ErrorMode::XmlCharrefReplace => {
                push_utf32_text(&mut out, &format!("&#{code};"), big_endian, codec)?;
                index += 1;
            }
            ErrorMode::Custom(handler, _) => {
                let exception =
                    encode_exception_value(codec, text, start, start + 1, "surrogates not allowed");
                let result = core_builtins::call(*handler, 1, [exception].as_ptr());
                if exc::pending() {
                    return Err(result);
                }
                let (replacement, position) = encode_handler_result(result)?;
                if position < 0 || position > codes.len() as i64 {
                    return Err(exc::raise_with_message(
                        INDEX_ERROR,
                        &format!("position {position} from error handler out of bounds"),
                    ));
                }
                match replacement {
                    EncodeReplacement::Bytes(bytes) => out.extend_from_slice(bytes),
                    EncodeReplacement::Text(replacement_text) => {
                        push_utf32_text(&mut out, replacement_text, big_endian, codec)?;
                    }
                }
                index = position as usize;
            }
        }
    }
    Ok(out)
}

/// Writes one code point as a UTF-32 code unit (surrogates included).
fn push_utf32_unit(out: &mut Vec<u8>, code: u32, big_endian: bool) {
    if big_endian {
        out.extend_from_slice(&code.to_be_bytes());
    } else {
        out.extend_from_slice(&code.to_le_bytes());
    }
}

/// Encodes replacement text in UTF-32 with strict surrogate rules.
fn push_utf32_text(
    out: &mut Vec<u8>,
    text: &str,
    big_endian: bool,
    codec: Codec,
) -> Result<(), i64> {
    for code in value::str_codes(text) {
        if value::is_surrogate_code(code) {
            return Err(unicode_encode_error(
                codec,
                text,
                0,
                1,
                "surrogates not allowed",
            ));
        }
        push_utf32_unit(out, code, big_endian);
    }
    Ok(())
}

/// Decodes UTF-16, honouring and stripping a byte-order mark when `bom` is
/// set (`utf-16`); the explicit endian variants pass their own order.
fn decode_utf16(
    data: &[u8],
    codec: Codec,
    mode: &ErrorMode,
    final_: bool,
    native_big_endian: bool,
    bom: bool,
) -> Result<(Vec<u32>, usize), i64> {
    let mut offset = 0usize;
    let mut big_endian = native_big_endian;
    if bom {
        if data.len() >= 2 {
            match (data[0], data[1]) {
                (0xFF, 0xFE) => {
                    big_endian = false;
                    offset = 2;
                }
                (0xFE, 0xFF) => {
                    big_endian = true;
                    offset = 2;
                }
                _ => {}
            }
        } else if !final_ && data.len() == 1 && (data[0] == 0xFF || data[0] == 0xFE) {
            // A split byte-order mark stays unconsumed for the next call.
            return Ok((Vec::new(), 0));
        }
    }
    let unit = |position: usize| -> u16 {
        let bytes = [data[position], data[position + 1]];
        if big_endian {
            u16::from_be_bytes(bytes)
        } else {
            u16::from_le_bytes(bytes)
        }
    };
    let mut out = Vec::with_capacity(data.len() / 2);
    while offset < data.len() {
        if data.len() - offset < 2 {
            if !final_ {
                return Ok((out, offset));
            }
            offset = decode_error(
                codec,
                data,
                offset,
                data.len(),
                "unexpected end of data",
                mode,
                final_,
                &mut out,
            )?;
            continue;
        }
        let first = unit(offset);
        if (0xD800..=0xDBFF).contains(&first) {
            if data.len() - offset < 4 {
                if !final_ {
                    return Ok((out, offset));
                }
                if matches!(mode, ErrorMode::SurrogatePass) {
                    // A lone high surrogate is a legal code point for
                    // `surrogatepass`.
                    out.push(u32::from(first));
                    offset += 2;
                    continue;
                }
                offset = decode_error(
                    codec,
                    data,
                    offset,
                    data.len(),
                    "unexpected end of data",
                    mode,
                    final_,
                    &mut out,
                )?;
                continue;
            }
            let second = unit(offset + 2);
            if (0xDC00..=0xDFFF).contains(&second) {
                let code =
                    0x1_0000 + ((u32::from(first) - 0xD800) << 10) + (u32::from(second) - 0xDC00);
                out.push(code);
                offset += 4;
                continue;
            }
            if matches!(mode, ErrorMode::SurrogatePass) {
                // High surrogate followed by a non-low unit: the lone
                // surrogate passes and decoding resumes at the unit after
                // it, like CPython's generalized UTF-16 decoder.
                out.push(u32::from(first));
                offset += 2;
                continue;
            }
            offset = decode_error(
                codec,
                data,
                offset,
                offset + 2,
                "illegal UTF-16 surrogate",
                mode,
                final_,
                &mut out,
            )?;
            continue;
        }
        if (0xDC00..=0xDFFF).contains(&first) {
            if matches!(mode, ErrorMode::SurrogatePass) {
                out.push(u32::from(first));
                offset += 2;
                continue;
            }
            offset = decode_error(
                codec,
                data,
                offset,
                offset + 2,
                "illegal UTF-16 surrogate",
                mode,
                final_,
                &mut out,
            )?;
            continue;
        }
        out.push(u32::from(first));
        offset += 2;
    }
    Ok((out, offset))
}

/// Decodes UTF-32, honouring and stripping a byte-order mark when `bom` is
/// set (`utf-32`).
fn decode_utf32(
    data: &[u8],
    codec: Codec,
    mode: &ErrorMode,
    final_: bool,
    native_big_endian: bool,
    bom: bool,
) -> Result<(Vec<u32>, usize), i64> {
    let mut offset = 0usize;
    let mut big_endian = native_big_endian;
    if bom {
        if data.len() >= 4 {
            match data[..4] {
                [0xFF, 0xFE, 0x00, 0x00] => {
                    big_endian = false;
                    offset = 4;
                }
                [0x00, 0x00, 0xFE, 0xFF] => {
                    big_endian = true;
                    offset = 4;
                }
                _ => {}
            }
        } else if !final_ && data.iter().all(|byte| matches!(byte, 0x00 | 0xFE | 0xFF)) {
            return Ok((Vec::new(), 0));
        }
    }
    let mut out = Vec::with_capacity(data.len() / 4);
    while offset < data.len() {
        if data.len() - offset < 4 {
            if !final_ {
                return Ok((out, offset));
            }
            offset = decode_error(
                codec,
                data,
                offset,
                data.len(),
                "unexpected end of data",
                mode,
                final_,
                &mut out,
            )?;
            continue;
        }
        let bytes = [
            data[offset],
            data[offset + 1],
            data[offset + 2],
            data[offset + 3],
        ];
        let code = if big_endian {
            u32::from_be_bytes(bytes)
        } else {
            u32::from_le_bytes(bytes)
        };
        if code > 0x10_FFFF {
            offset = decode_error(
                codec,
                data,
                offset,
                offset + 4,
                "code point not in range(0x110000)",
                mode,
                final_,
                &mut out,
            )?;
            continue;
        }
        if value::is_surrogate_code(code) && !matches!(mode, ErrorMode::SurrogatePass) {
            // CPython's UTF-32 decoder rejects surrogates with this reason;
            // `surrogatepass` is the only mode that writes them out as
            // themselves.
            offset = decode_error(
                codec,
                data,
                offset,
                offset + 4,
                "code point in surrogate code point range(0xd800, 0xe000)",
                mode,
                final_,
                &mut out,
            )?;
            continue;
        }
        out.push(code);
        offset += 4;
    }
    Ok((out, offset))
}

/// Decodes UTF-8-sig: an optional leading byte-order mark is stripped.
fn decode_utf8_sig(data: &[u8], mode: &ErrorMode, final_: bool) -> Result<(Vec<u32>, usize), i64> {
    const BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];
    if data.len() >= 3 {
        if data[..3] == BOM {
            let (codes, used) = decode_utf8(&data[3..], mode, final_)?;
            return Ok((codes, used + 3));
        }
    } else if !final_ && BOM.starts_with(data) {
        // A split byte-order mark stays unconsumed for the next call.
        return Ok((Vec::new(), 0));
    }
    decode_utf8(data, mode, final_)
}

/// Encodes `text` with the `unicode_escape` or `raw_unicode_escape` codec.
fn encode_unicode_escape(text: &str, raw: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for code in value::str_codes(text) {
        if raw {
            if code <= 0xFF {
                out.push(code as u8);
            } else if code <= 0xFFFF {
                out.extend_from_slice(format!("\\u{code:04x}").as_bytes());
            } else {
                out.extend_from_slice(format!("\\U{code:08x}").as_bytes());
            }
            continue;
        }
        match code {
            0x5C => out.extend_from_slice(b"\\\\"),
            0x0A => out.extend_from_slice(b"\\n"),
            0x0D => out.extend_from_slice(b"\\r"),
            0x09 => out.extend_from_slice(b"\\t"),
            0x20..=0x7E => out.push(code as u8),
            0x00..=0xFF => out.extend_from_slice(format!("\\x{code:02x}").as_bytes()),
            0x100..=0xFFFF => out.extend_from_slice(format!("\\u{code:04x}").as_bytes()),
            _ => out.extend_from_slice(format!("\\U{code:08x}").as_bytes()),
        }
    }
    out
}

/// Reads `count` hexadecimal digits at `start` into a code point.
fn read_hex_digits(data: &[u8], start: usize, count: usize) -> Option<u32> {
    let digits = data.get(start..start + count)?;
    let mut code = 0u32;
    for digit in digits {
        let value = (*digit as char).to_digit(16)?;
        code = code.checked_mul(16)? + value;
    }
    Some(code)
}

/// Recognizes a `\xNN`/`\uNNNN`/`\UNNNNNNNN` escape at `index`, returning the
/// code point and the escape's length. `raw_unicode_escape` has no `\xNN`.
fn hex_escape_at(data: &[u8], index: usize, raw: bool) -> Option<(u32, usize)> {
    match *data.get(index + 1)? {
        b'x' if !raw => read_hex_digits(data, index + 2, 2).map(|code| (code, 4)),
        b'u' => read_hex_digits(data, index + 2, 4).map(|code| (code, 6)),
        b'U' => read_hex_digits(data, index + 2, 8).map(|code| (code, 10)),
        _ => None,
    }
}

/// Decodes `unicode_escape` / `raw_unicode_escape` input into code points.
fn decode_unicode_escape(
    data: &[u8],
    codec: Codec,
    raw: bool,
    mode: &ErrorMode,
    final_: bool,
) -> Result<(Vec<u32>, usize), i64> {
    let mut out = Vec::with_capacity(data.len());
    let mut index = 0usize;
    while index < data.len() {
        let byte = data[index];
        if byte != b'\\' {
            out.push(u32::from(byte));
            index += 1;
            continue;
        }
        if let Some((code, length)) = hex_escape_at(data, index, raw) {
            out.push(code);
            index += length;
            continue;
        }
        let Some(&escape) = data.get(index + 1) else {
            index = decode_error(
                codec,
                data,
                index,
                data.len(),
                "\\ at end of string",
                mode,
                final_,
                &mut out,
            )?;
            continue;
        };
        if raw {
            // Only `\u`/`\U` escapes exist; anything else stays literal.
            out.push(u32::from(b'\\'));
            index += 1;
            continue;
        }
        match escape {
            b'\\' => {
                out.push(u32::from(b'\\'));
                index += 2;
            }
            b'\'' => {
                out.push(u32::from(b'\''));
                index += 2;
            }
            b'"' => {
                out.push(u32::from(b'"'));
                index += 2;
            }
            b'n' => {
                out.push(0x0A);
                index += 2;
            }
            b't' => {
                out.push(0x09);
                index += 2;
            }
            b'r' => {
                out.push(0x0D);
                index += 2;
            }
            b'a' => {
                out.push(0x07);
                index += 2;
            }
            b'b' => {
                out.push(0x08);
                index += 2;
            }
            b'f' => {
                out.push(0x0C);
                index += 2;
            }
            b'v' => {
                out.push(0x0B);
                index += 2;
            }
            b'\n' => index += 2,
            b'0'..=b'7' => {
                let mut code = 0u32;
                let mut position = index + 1;
                let mut digits = 0usize;
                while digits < 3 && position < data.len() && (b'0'..=b'7').contains(&data[position])
                {
                    code = code * 8 + u32::from(data[position] - b'0');
                    position += 1;
                    digits += 1;
                }
                out.push(code);
                index = position;
            }
            b'x' | b'u' | b'U' => {
                index = decode_error(
                    codec,
                    data,
                    index,
                    (index + 2).min(data.len()),
                    "truncated escape",
                    mode,
                    final_,
                    &mut out,
                )?;
            }
            _ => {
                // Unknown escapes keep the backslash; the character is
                // copied on the next iteration.
                out.push(u32::from(b'\\'));
                index += 1;
            }
        }
    }
    Ok((out, index))
}

/// The `rot-13` byte mapping (ASCII letters only).
fn rot13_byte(byte: u8) -> u8 {
    match byte {
        b'A'..=b'Z' => b'A' + (byte - b'A' + 13) % 26,
        b'a'..=b'z' => b'a' + (byte - b'a' + 13) % 26,
        other => other,
    }
}

/// Encodes text with `rot-13`, returning the rotated payload's bytes.
fn rot13_bytes(text: &str) -> Vec<u8> {
    text.as_bytes()
        .iter()
        .map(|byte| rot13_byte(*byte))
        .collect()
}

/// Rotates the ASCII letters of `text`, leaving every other character
/// (including non-ASCII code points) unchanged. `rot-13` is its own inverse.
fn rot13_text(text: &str) -> String {
    text.chars()
        .map(|character| {
            if character.is_ascii() {
                rot13_byte(character as u8) as char
            } else {
                character
            }
        })
        .collect()
}

/// `rot-13` is its own inverse; the rotated payload keeps UTF-8 bytes.
fn rot13_codes(data: &[u8]) -> Vec<u32> {
    let rotated: Vec<u8> = data.iter().map(|byte| rot13_byte(*byte)).collect();
    match std::str::from_utf8(&rotated) {
        Ok(text) => value::str_codes(text).collect(),
        Err(_) => rotated.iter().map(|byte| u32::from(*byte)).collect(),
    }
}

// RFC 3492 bootstring, the `encodings.punycode` codec.

const PUNYCODE_BASE: u32 = 36;
const PUNYCODE_TMIN: u32 = 1;
const PUNYCODE_TMAX: u32 = 26;
const PUNYCODE_SKEW: u32 = 38;
const PUNYCODE_DAMP: u32 = 700;
const PUNYCODE_INITIAL_BIAS: u32 = 72;
const PUNYCODE_INITIAL_N: u32 = 128;

fn punycode_threshold(k: u32, bias: u32) -> u32 {
    if k <= bias + PUNYCODE_TMIN {
        PUNYCODE_TMIN
    } else if k >= bias + PUNYCODE_TMAX {
        PUNYCODE_TMAX
    } else {
        k - bias
    }
}

fn punycode_adapt(mut delta: u64, first: bool, numchars: u64) -> u32 {
    delta = if first {
        delta / u64::from(PUNYCODE_DAMP)
    } else {
        delta / 2
    };
    delta += delta / numchars;
    let mut k = 0u32;
    while delta > 455 {
        delta /= 35;
        k += 36;
    }
    k + (36 * delta / (delta + u64::from(PUNYCODE_SKEW))) as u32
}

fn punycode_encode_digit(digit: u32) -> u8 {
    if digit < 26 {
        b'a' + digit as u8
    } else {
        b'0' + (digit - 26) as u8
    }
}

fn punycode_decode_digit(byte: u8) -> Option<u32> {
    match byte {
        b'A'..=b'Z' => Some(u32::from(byte - b'A')),
        b'a'..=b'z' => Some(u32::from(byte - b'a')),
        b'0'..=b'9' => Some(u32::from(byte - b'0') + 26),
        _ => None,
    }
}

/// `encodings.punycode.punycode_encode`: transfer the non-ASCII code points of
/// `text` into a bootstring appended after the ASCII prefix and `-`.
fn punycode_encode(text: &str) -> Vec<u8> {
    let codes: Vec<u32> = value::str_codes(text).collect();
    let mut output = Vec::with_capacity(codes.len());
    let basic: Vec<u8> = codes.iter().copied().filter(|&c| c < 0x80).map(|c| c as u8).collect();
    let b = basic.len();
    output.extend_from_slice(&basic);
    if b > 0 {
        output.push(b'-');
    }
    let mut handled = b;
    let mut n = PUNYCODE_INITIAL_N;
    let mut delta: u64 = 0;
    let mut bias = PUNYCODE_INITIAL_BIAS;
    while handled < codes.len() {
        let Some(m) = codes.iter().copied().filter(|&c| c >= n).min() else {
            break;
        };
        delta += u64::from(m - n) * (handled as u64 + 1);
        n = m;
        for &code in &codes {
            if code < n {
                delta += 1;
            } else if code == n {
                let mut q = delta;
                let mut k = PUNYCODE_BASE;
                loop {
                    let t = u64::from(punycode_threshold(k, bias));
                    if q < t {
                        break;
                    }
                    let width = u64::from(PUNYCODE_BASE - punycode_threshold(k, bias));
                    output.push(punycode_encode_digit((t + (q - t) % width) as u32));
                    q = (q - t) / width;
                    k += PUNYCODE_BASE;
                }
                output.push(punycode_encode_digit(q as u32));
                bias = punycode_adapt(delta, handled == b, handled as u64 + 1);
                delta = 0;
                handled += 1;
            }
        }
        delta += 1;
        n += 1;
    }
    output
}

/// `encodings.punycode.punycode_decode`: the inverse bootstring transform.
///
/// `ignore`/`replace` stop at the first malformed extension and keep the ASCII
/// prefix, exactly like the pure-Python implementation; `strict` reports a
/// `UnicodeDecodeError`.
fn punycode_decode(data: &[u8], mode: &ErrorMode) -> Result<Vec<u32>, i64> {
    let mut out: Vec<u32> = Vec::new();
    let mut ext_start = 0usize;
    if let Some(position) = data.iter().rposition(|&byte| byte == b'-') {
        for (offset, &byte) in data[..position].iter().enumerate() {
            if byte >= 0x80 {
                return Err(unicode_decode_error(
                    Codec::Punycode,
                    data,
                    offset,
                    offset + 1,
                    "ordinal not in range(128)",
                ));
            }
            out.push(u32::from(byte));
        }
        ext_start = position + 1;
    }
    let extended = &data[ext_start..];
    let strict = matches!(mode, ErrorMode::Strict | ErrorMode::SurrogatePass);
    let mut n = PUNYCODE_INITIAL_N;
    let mut i: u64 = 0;
    let mut bias = PUNYCODE_INITIAL_BIAS;
    let mut pos = 0usize;
    while pos < extended.len() {
        let old = i;
        let mut weight: u64 = 1;
        let mut k = PUNYCODE_BASE;
        loop {
            if pos >= extended.len() {
                if strict {
                    return Err(unicode_decode_error(
                        Codec::Punycode,
                        data,
                        ext_start + pos,
                        ext_start + pos + 1,
                        "incomplete punycode string",
                    ));
                }
                return Ok(out);
            }
            let byte = extended[pos];
            pos += 1;
            let Some(digit) = punycode_decode_digit(byte) else {
                if strict {
                    return Err(unicode_decode_error(
                        Codec::Punycode,
                        data,
                        ext_start + pos - 1,
                        ext_start + pos,
                        "Invalid extended code point",
                    ));
                }
                return Ok(out);
            };
            let t = punycode_threshold(k, bias);
            i = i.wrapping_add(u64::from(digit) * weight);
            if digit < t {
                break;
            }
            weight = weight.wrapping_mul(u64::from(PUNYCODE_BASE - t));
            k += PUNYCODE_BASE;
        }
        let length = out.len() as u64 + 1;
        bias = punycode_adapt(i - old, old == 0, length);
        n = n.saturating_add((i / length) as u32);
        i %= length;
        if n > 0x10_FFFF {
            if strict {
                return Err(unicode_decode_error(
                    Codec::Punycode,
                    data,
                    ext_start + pos.saturating_sub(1),
                    ext_start + pos,
                    "Invalid character",
                ));
            }
            n = u32::from(b'?');
        }
        out.insert(i as usize, n);
        i = i.saturating_add(1);
    }
    Ok(out)
}

/// The error-handler spelling `codecs_native`'s codec objects expect.
fn mode_name(mode: &ErrorMode) -> &str {
    match mode {
        ErrorMode::Strict => "strict",
        ErrorMode::Ignore => "ignore",
        ErrorMode::Replace => "replace",
        ErrorMode::SurrogateEscape => "surrogateescape",
        ErrorMode::SurrogatePass => "surrogatepass",
        ErrorMode::BackslashReplace => "backslashreplace",
        ErrorMode::NameReplace => "namereplace",
        ErrorMode::XmlCharrefReplace => "xmlcharrefreplace",
        // The accelerator engines resolve the handler through
        // `_codecs.lookup_error`, so the registered name must survive.
        ErrorMode::Custom(_, name) => name.as_str(),
    }
}

/// The `_codecs_*` accelerator module that implements a multibyte codec.
fn multibyte_module(prog: &str) -> &'static str {
    match prog {
        "gb2312" | "gbk" | "gb18030" | "hz" => "_codecs_cn",
        "cp932" | "euc_jis_2004" | "euc_jisx0213" | "euc_jp" | "shift_jis" | "shift_jis_2004"
        | "shift_jisx0213" => "_codecs_jp",
        "cp949" | "euc_kr" | "johab" => "_codecs_kr",
        "big5" | "cp950" => "_codecs_tw",
        "big5hkscs" => "_codecs_hk",
        _ => "_codecs_iso2022",
    }
}

/// Resolves a multibyte codec to the codec object `codecs_native` builds.
fn multibyte_codec(prog: &str) -> Result<i64, i64> {
    let name = value::str_alloc(prog.to_string());
    let codec = crate::modules::codecs_native::call(multibyte_module(prog), "getcodec", &[name]);
    if exc::pending() {
        return Err(codec);
    }
    if codec == NONE {
        return Err(exc::raise_with_message(
            LOOKUP_ERROR,
            &format!("unknown encoding: {prog}"),
        ));
    }
    Ok(codec)
}

/// Encodes through a `codecs_native` codec object.
fn multibyte_encode(prog: &str, text: &str, mode: &ErrorMode) -> Result<Vec<u8>, i64> {
    let codec = multibyte_codec(prog)?;
    let roots = heap::root_values(&[codec]);
    let encoder = crate::core::methods::getattr(codec, b"encode".as_ptr(), 6);
    let text_value = value::str_alloc(text.to_string());
    let errors = value::str_alloc(mode_name(mode).to_string());
    let result = core_builtins::call(encoder, 2, [text_value, errors].as_ptr());
    let output = if exc::pending() {
        Err(result)
    } else {
        match value::as_tuple(result).and_then(|items| items.first().copied()) {
            Some(encoded) => match value::as_bytes(encoded) {
                Some(bytes) => Ok(bytes.to_vec()),
                None => Err(type_error("encoder did not return bytes")),
            },
            None => Err(type_error("encoder did not return a tuple")),
        }
    };
    heap::release_roots(roots);
    output
}

/// Decodes through a `codecs_native` codec object.
fn multibyte_decode(
    prog: &str,
    data: &[u8],
    mode: &ErrorMode,
    _final_: bool,
) -> Result<(Vec<u32>, usize), i64> {
    let codec = multibyte_codec(prog)?;
    let roots = heap::root_values(&[codec]);
    let decoder = crate::core::methods::getattr(codec, b"decode".as_ptr(), 6);
    let bytes = value::bytes_new(data.to_vec());
    let errors = value::str_alloc(mode_name(mode).to_string());
    let result = core_builtins::call(decoder, 2, [bytes, errors].as_ptr());
    let output = if exc::pending() {
        Err(result)
    } else {
        match value::as_tuple(result).and_then(|items| items.first().copied()) {
            Some(decoded) => match value::as_str(decoded) {
                Some(text) => Ok((value::str_codes(text).collect(), data.len())),
                None => Err(type_error("decoder did not return str")),
            },
            None => Err(type_error("decoder did not return a tuple")),
        }
    };
    heap::release_roots(roots);
    output
}

// ---------------------------------------------------------------------------
// iconv conversions (`utf-7` and the single-byte `Charset` codecs)
// ---------------------------------------------------------------------------

#[cfg(unix)]
mod iconv_ffi {
    use std::os::raw::{c_char, c_int, c_void};

    #[cfg_attr(target_vendor = "apple", link(name = "iconv"))]
    extern "C" {
        pub fn iconv_open(tocode: *const c_char, fromcode: *const c_char) -> *mut c_void;
        pub fn iconv(
            cd: *mut c_void,
            inbuf: *mut *mut c_char,
            inbytesleft: *mut usize,
            outbuf: *mut *mut c_char,
            outbytesleft: *mut usize,
        ) -> usize;
        pub fn iconv_close(cd: *mut c_void) -> c_int;
    }
}

/// Why a conversion stopped before consuming all input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConvFault {
    /// The bytes at this input offset do not form a valid character.
    Illegal(usize),
    /// The trailing bytes are a prefix of a character; the offset is the
    /// consumed prefix.
    Incomplete(usize),
    /// iconv failed for a reason other than input validity.
    Internal,
}

/// An open iconv descriptor, closed on drop.
struct Converter {
    #[cfg(unix)]
    cd: *mut std::ffi::c_void,
    #[cfg(not(unix))]
    _private: (),
}

impl Converter {
    fn open(from: &str, to: &str) -> Option<Converter> {
        #[cfg(unix)]
        {
            let from = std::ffi::CString::new(from).ok()?;
            let to = std::ffi::CString::new(to).ok()?;
            let cd = unsafe { iconv_ffi::iconv_open(to.as_ptr(), from.as_ptr()) };
            if cd.is_null() || cd as usize == usize::MAX {
                return None;
            }
            Some(Converter { cd })
        }
        #[cfg(not(unix))]
        {
            let _ = (from, to);
            None
        }
    }

    /// Converts `input`, appending the produced bytes to `out`.
    fn convert_into(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<(), ConvFault> {
        #[cfg(unix)]
        {
            let mut pos = 0usize;
            let mut chunk = vec![0u8; input.len().saturating_mul(2).saturating_add(64).max(256)];
            loop {
                let mut in_ptr = input[pos..].as_ptr() as *mut std::os::raw::c_char;
                let mut in_left = input.len() - pos;
                let mut out_ptr = chunk.as_mut_ptr() as *mut std::os::raw::c_char;
                let mut out_left = chunk.len();
                let result = unsafe {
                    iconv_ffi::iconv(
                        self.cd,
                        &mut in_ptr,
                        &mut in_left,
                        &mut out_ptr,
                        &mut out_left,
                    )
                };
                // Read errno before any allocation below can overwrite it.
                let errno = if result == usize::MAX {
                    std::io::Error::last_os_error()
                        .raw_os_error()
                        .unwrap_or(libc::EINVAL)
                } else {
                    0
                };
                let produced = chunk.len() - out_left;
                out.extend_from_slice(&chunk[..produced]);
                let consumed = (input.len() - pos) - in_left;
                pos += consumed;
                if result != usize::MAX {
                    if in_left == 0 {
                        return Ok(());
                    }
                    continue;
                }
                if errno == libc::E2BIG {
                    if chunk.len() >= (1 << 28) {
                        return Err(ConvFault::Internal);
                    }
                    chunk.resize(chunk.len().saturating_mul(2), 0);
                    continue;
                }
                if errno == libc::EILSEQ {
                    return Err(ConvFault::Illegal(pos));
                }
                if errno == libc::EINVAL {
                    return Err(ConvFault::Incomplete(pos));
                }
                return Err(ConvFault::Internal);
            }
        }
        #[cfg(not(unix))]
        {
            let _ = (input, out);
            Err(ConvFault::Internal)
        }
    }
}

impl Drop for Converter {
    fn drop(&mut self) {
        #[cfg(unix)]
        unsafe {
            iconv_ffi::iconv_close(self.cd);
        }
    }
}

/// One-shot conversion, used per code point by the encoder.
fn convert_oneshot(from: &str, to: &str, input: &[u8]) -> Option<Vec<u8>> {
    let mut converter = Converter::open(from, to)?;
    let mut out = Vec::new();
    converter.convert_into(input, &mut out).ok()?;
    Some(out)
}

/// Appends the UTF-8 characters in `bytes` to a code-point buffer.
fn push_utf8_codes(out: &mut Vec<u32>, bytes: &[u8]) {
    for character in String::from_utf8_lossy(bytes).chars() {
        out.push(value::storage_char_to_code(character));
    }
}

/// Encodes one code point through the iconv charset, if it is representable.
fn encode_codepoint(charset: &str, code: u32) -> Option<Vec<u8>> {
    let character = char::from_u32(code)?;
    let mut buffer = [0u8; 4];
    convert_oneshot(
        "UTF-8",
        charset,
        character.encode_utf8(&mut buffer).as_bytes(),
    )
}

/// Encodes `text` through an iconv charset, one code point at a time.
///
/// `surrogateescape` maps an escaped code point back to its byte; every other
/// unrepresentable code point goes through the active error mode.
fn iconv_encode(charset: &str, codec: Codec, text: &str, mode: &ErrorMode) -> Result<Vec<u8>, i64> {
    const REASON: &str = "illegal multibyte sequence";
    let codes: Vec<u32> = value::str_codes(text).collect();
    let mut out = Vec::with_capacity(text.len());
    let mut index = 0usize;
    while index < codes.len() {
        let code = codes[index];
        if matches!(mode, ErrorMode::SurrogateEscape) {
            if let Some(byte) = surrogate_escape_byte(code) {
                out.push(byte);
                index += 1;
                continue;
            }
        }
        if let Some(bytes) = encode_codepoint(charset, code) {
            out.extend_from_slice(&bytes);
            index += 1;
            continue;
        }
        let start = index;
        let end = index + 1;
        match mode {
            ErrorMode::Strict | ErrorMode::SurrogateEscape | ErrorMode::SurrogatePass => {
                return Err(unicode_encode_error(codec, text, start, end, REASON));
            }
            ErrorMode::Ignore => {}
            ErrorMode::Replace => out.push(b'?'),
            ErrorMode::BackslashReplace => out.extend_from_slice(escaped_code(code).as_bytes()),
            ErrorMode::NameReplace => out.extend_from_slice(namereplace_escape(code).as_bytes()),
            ErrorMode::XmlCharrefReplace => {
                out.extend_from_slice(format!("&#{code};").as_bytes());
            }
            ErrorMode::Custom(handler, _) => {
                let exception = encode_exception_value(codec, text, start, end, REASON);
                let result = core_builtins::call(*handler, 1, [exception].as_ptr());
                if exc::pending() {
                    return Err(result);
                }
                let (replacement, position) = encode_handler_result(result)?;
                if position < 0 || position > codes.len() as i64 {
                    return Err(exc::raise_with_message(
                        INDEX_ERROR,
                        &format!("position {position} from error handler out of bounds"),
                    ));
                }
                match replacement {
                    EncodeReplacement::Bytes(bytes) => out.extend_from_slice(bytes),
                    EncodeReplacement::Text(replacement_text) => {
                        for replacement_code in value::str_codes(replacement_text) {
                            match encode_codepoint(charset, replacement_code) {
                                Some(bytes) => out.extend_from_slice(&bytes),
                                None => {
                                    return Err(unicode_encode_error(
                                        codec, text, start, end, REASON,
                                    ))
                                }
                            }
                        }
                    }
                }
                index = position as usize;
                continue;
            }
        }
        index = end;
    }
    Ok(out)
}

/// Decodes an iconv charset into code points, applying `mode` to rejected
/// spans.
fn iconv_decode(
    charset: &str,
    codec: Codec,
    data: &[u8],
    mode: &ErrorMode,
    final_: bool,
) -> Result<(Vec<u32>, usize), i64> {
    let mut out: Vec<u32> = Vec::with_capacity(data.len());
    let mut offset = 0usize;
    while offset < data.len() {
        let Some(mut converter) = Converter::open(charset, "UTF-8") else {
            return Err(exc::raise_with_message(
                LOOKUP_ERROR,
                &format!("unknown encoding: {}", codec.name()),
            ));
        };
        let mut produced = Vec::new();
        match converter.convert_into(&data[offset..], &mut produced) {
            Ok(()) => {
                push_utf8_codes(&mut out, &produced);
                return Ok((out, data.len()));
            }
            Err(ConvFault::Illegal(position)) => {
                push_utf8_codes(&mut out, &produced);
                let start = offset + position.min(data.len() - offset);
                if start >= data.len() {
                    return Ok((out, data.len()));
                }
                let next = decode_error(
                    codec,
                    data,
                    start,
                    start + 1,
                    "illegal multibyte sequence",
                    mode,
                    final_,
                    &mut out,
                )?;
                offset = if next > start { next } else { start + 1 };
            }
            Err(ConvFault::Incomplete(position)) => {
                push_utf8_codes(&mut out, &produced);
                let consumed = (offset + position).min(data.len());
                if !final_ {
                    return Ok((out, consumed));
                }
                let next = decode_error(
                    codec,
                    data,
                    consumed,
                    data.len(),
                    "unexpected end of data",
                    mode,
                    final_,
                    &mut out,
                )?;
                if next <= consumed || next >= data.len() {
                    return Ok((out, data.len()));
                }
                offset = next;
            }
            Err(ConvFault::Internal) => {
                return Err(exc::raise_with_message(
                    RUNTIME_ERROR,
                    "codec conversion failed",
                ));
            }
        }
    }
    Ok((out, offset))
}

/// Encodes `text` with a single-byte codec (`ascii`, `latin-1` or `charmap`
/// with no mapping).
///
/// Consecutive unrepresentable code points share one error span, matching
/// CPython's report. `surrogateescape` examines each code point on its own:
/// `0xDC80..=0xDCFF` becomes the byte it stands for and anything else
/// unrepresentable raises.
fn encode_single_byte(text: &str, codec: Codec, mode: &ErrorMode) -> Result<Vec<u8>, i64> {
    if text.is_ascii() && matches!(codec, Codec::Ascii | Codec::Latin1) {
        return Ok(text.as_bytes().to_vec());
    }
    if codec == Codec::Latin1 {
        let mut out = Vec::with_capacity(text.len());
        let mut representable = true;
        for character in text.chars() {
            let code = character as u32;
            if code > 0xFF {
                representable = false;
                break;
            }
            out.push(code as u8);
        }
        if representable {
            return Ok(out);
        }
    }
    let limit = codec.limit();
    let reason = format!("ordinal not in range({})", limit + 1);
    let codes: Vec<u32> = value::str_codes(text).collect();
    let mut out = Vec::with_capacity(text.len());
    let mut index = 0usize;
    while index < codes.len() {
        let code = codes[index];
        if code <= limit {
            out.push(code as u8);
            index += 1;
            continue;
        }
        if matches!(mode, ErrorMode::SurrogateEscape) && (0xDC80..=0xDCFF).contains(&code) {
            out.push((code - 0xDC00) as u8);
            index += 1;
            continue;
        }
        let start = index;
        let mut end = index + 1;
        // `surrogateescape` treats every unrepresentable code point on its
        // own, so it must not lump the adjacent run into one span.
        if !matches!(mode, ErrorMode::SurrogateEscape | ErrorMode::Custom(_, _)) {
            while end < codes.len() && codes[end] > limit {
                end += 1;
            }
        }
        match mode {
            ErrorMode::Strict | ErrorMode::SurrogateEscape | ErrorMode::SurrogatePass => {
                return Err(unicode_encode_error(codec, text, start, end, &reason));
            }
            ErrorMode::Ignore => {}
            ErrorMode::Replace => {
                // One '?' per unrepresentable code point, like CPython.
                out.resize(out.len() + (end - start), b'?');
            }
            ErrorMode::BackslashReplace => {
                for &code in &codes[start..end] {
                    out.extend_from_slice(escaped_code(code).as_bytes());
                }
            }
            ErrorMode::NameReplace => {
                for &code in &codes[start..end] {
                    out.extend_from_slice(namereplace_escape(code).as_bytes());
                }
            }
            ErrorMode::XmlCharrefReplace => {
                for &code in &codes[start..end] {
                    out.extend_from_slice(format!("&#{code};").as_bytes());
                }
            }
            ErrorMode::Custom(handler, _) => {
                let exception = encode_exception_value(codec, text, start, end, &reason);
                let result = core_builtins::call(*handler, 1, [exception].as_ptr());
                if exc::pending() {
                    return Err(result);
                }
                let (replacement, position) = encode_handler_result(result)?;
                if position < 0 || position > codes.len() as i64 {
                    return Err(exc::raise_with_message(
                        INDEX_ERROR,
                        &format!("position {position} from error handler out of bounds"),
                    ));
                }
                match replacement {
                    EncodeReplacement::Bytes(bytes) => out.extend_from_slice(bytes),
                    EncodeReplacement::Text(replacement_text) => {
                        // A text replacement is encoded with the same codec; a
                        // code point it cannot represent raises for the
                        // original span, like CPython.
                        for replacement_code in value::str_codes(replacement_text) {
                            if replacement_code > limit {
                                return Err(unicode_encode_error(codec, text, start, end, &reason));
                            }
                            out.push(replacement_code as u8);
                        }
                    }
                }
                index = position as usize;
                continue;
            }
        }
        index = end;
    }
    Ok(out)
}

/// The `\N{...}` escape for `code`, falling back to `\uNNNN`/`\UNNNNNNNN`.
///
/// The runtime has no Unicode name database, so the numeric fallback is the
/// final answer for unknown names, exactly as CPython treats an unknown name.
fn namereplace_escape(code: u32) -> String {
    escaped_code(code)
}

/// Classifies the first byte of an invalid sequence like CPython's UTF-8
/// decoder.
fn decode_reason(byte: u8) -> &'static str {
    if (0x80..=0xBF).contains(&byte) || !(0xC2..=0xF4).contains(&byte) {
        "invalid start byte"
    } else {
        "invalid continuation byte"
    }
}

fn unicode_decode_error(codec: Codec, data: &[u8], start: usize, end: usize, reason: &str) -> i64 {
    let exception = decode_exception_value(codec, data, start, end, reason);
    exc::raise_value(exception)
}

/// Builds a non-pending `UnicodeDecodeError` value for a custom handler.
///
/// The args tuple mirrors CPython's shape as closely as this runtime's
/// string-only exception arguments allow: `(encoding, object_repr, start,
/// end, reason)`.
fn decode_exception_value(
    codec: Codec,
    data: &[u8],
    start: usize,
    end: usize,
    reason: &str,
) -> i64 {
    let message = format!(
        "'{}' codec can't decode byte 0x{:02x} in position {start}: {reason}",
        codec.name(),
        data.get(start).copied().unwrap_or(0)
    );
    let args = vec![
        codec.name().to_string(),
        // The undecodable object, one lone surrogate per byte, so a handler
        // can recover the rejected span exactly.
        value::str_from_codes(data.iter().map(|byte| 0xDC00 + u32::from(*byte))),
        start.to_string(),
        end.to_string(),
        reason.to_string(),
    ];
    exc::exception_value(UNICODE_DECODE_ERROR, &message, args)
}

/// `UnicodeEncodeError` for the code point run starting at `start`.
fn unicode_encode_error(codec: Codec, text: &str, start: usize, end: usize, reason: &str) -> i64 {
    let exception = encode_exception_value(codec, text, start, end, reason);
    exc::raise_value(exception)
}

/// Builds a non-pending `UnicodeEncodeError` value for a custom handler, with
/// the same `(encoding, object, start, end, reason)` shape CPython uses.
fn encode_exception_value(codec: Codec, text: &str, start: usize, end: usize, reason: &str) -> i64 {
    let code = value::str_codes(text).nth(start).unwrap_or(0);
    let message = format!(
        "'{}' codec can't encode character '{}' in position {start}: {reason}",
        codec.name(),
        escaped_code(code)
    );
    let args = vec![
        codec.name().to_string(),
        text.to_string(),
        start.to_string(),
        end.to_string(),
        reason.to_string(),
    ];
    exc::exception_value(UNICODE_ENCODE_ERROR, &message, args)
}

/// Renders a code point the way CPython's `UnicodeEncodeError` message does:
/// `\xNN`, `\uNNNN` or `\UNNNNNNNN`.
fn escaped_code(code: u32) -> String {
    if code <= 0xff {
        format!("\\x{code:02x}")
    } else if code <= 0xffff {
        format!("\\u{code:04x}")
    } else {
        format!("\\U{code:08x}")
    }
}

/// The `new_position` element of an error-handler result.
///
/// A value that is an integer but too large for a native position is out of
/// bounds (`IndexError`, like CPython), while a non-integer is a `TypeError`.
fn handler_position(value: i64) -> Result<i64, i64> {
    if let Some(position) = value::as_integer(value) {
        return Ok(position);
    }
    if value::as_bigint(value).is_some() {
        return Err(exc::raise_with_message(
            INDEX_ERROR,
            &format!(
                "position {} from error handler out of bounds",
                value::repr(value)
            ),
        ));
    }
    Err(type_error("error handler position must be an int"))
}

/// Validates a handler result: a `(replacement: str, new_position: int)`
/// tuple.
fn error_handler_result(result: i64) -> Result<(&'static str, i64), i64> {
    let Some(items) = value::as_tuple(result) else {
        return Err(type_error(
            "error handler must return a tuple of (str, int)",
        ));
    };
    if items.len() != 2 {
        return Err(type_error(
            "error handler must return a tuple of (str, int)",
        ));
    }
    let Some(replacement) = value::as_str(items[0]) else {
        return Err(type_error("error handler replacement must be a str"));
    };
    let position = handler_position(items[1])?;
    Ok((replacement, position))
}

/// The replacement of an encode error handler.
enum EncodeReplacement {
    /// Text encoded with the target codec (the shape the runtime's own
    /// handlers return).
    Text(&'static str),
    /// Raw bytes appended verbatim, as CPython's encoder protocol specifies.
    Bytes(&'static [u8]),
}

/// Validates an encode handler result: `(replacement: str | bytes,
/// new_position: int)`.
///
/// CPython's encoder handlers return bytes; accepting a `str` as well keeps
/// the handlers written against this runtime working.
fn encode_handler_result(result: i64) -> Result<(EncodeReplacement, i64), i64> {
    let Some(items) = value::as_tuple(result) else {
        return Err(type_error(
            "error handler must return a tuple of (str or bytes, int)",
        ));
    };
    if items.len() != 2 {
        return Err(type_error(
            "error handler must return a tuple of (str or bytes, int)",
        ));
    }
    let replacement = if let Some(text) = value::as_str(items[0]) {
        EncodeReplacement::Text(text)
    } else if let Some(bytes) = value::as_bytes(items[0]) {
        EncodeReplacement::Bytes(bytes)
    } else {
        return Err(type_error(
            "error handler replacement must be a str or bytes",
        ));
    };
    let position = handler_position(items[1])?;
    Ok((replacement, position))
}

// escape codec

fn escape_encode(args: &[i64]) -> i64 {
    let Some(data) = value::as_bytes(args[0]) else {
        return type_error(&format!(
            "escape_encode() argument 1 must be bytes, not {}",
            value::type_name(args[0])
        ));
    };
    if let Some(errors) = args.get(1).copied() {
        if errors != NONE && value::as_str(errors).is_none() {
            return type_error(&format!(
                "escape_encode() argument 2 must be str or None, not {}",
                value::type_name(errors)
            ));
        }
    }
    let mut out = Vec::with_capacity(data.len() * 2);
    for &byte in data {
        match byte {
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'\'' => out.extend_from_slice(b"\\'"),
            b'\t' => out.extend_from_slice(b"\\t"),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\r' => out.extend_from_slice(b"\\r"),
            0x20..=0x7e => out.push(byte),
            _ => out.extend_from_slice(format!("\\x{byte:02x}").as_bytes()),
        }
    }
    let escaped = value::bytes_new(out);
    let length = ops::int_result(data.len() as i64);
    value::tuple_new(vec![escaped, length])
}

fn escape_decode(args: &[i64]) -> i64 {
    // CPython's legacy `escape_decode` also accepts a `str`; interpret it as
    // its UTF-8 bytes.
    let owned;
    let data: &[u8] = if let Some(data) = value::as_bytes(args[0]) {
        data
    } else if let Some(text) = value::as_str(args[0]) {
        owned = text.as_bytes().to_vec();
        &owned
    } else {
        return type_error(&format!(
            "escape_decode() argument 1 must be bytes, not {}",
            value::type_name(args[0])
        ));
    };
    let errors = match args.get(1).copied() {
        None | Some(NONE) => "strict",
        Some(value) => match value::as_str(value) {
            Some(errors) => errors,
            None => {
                return type_error(&format!(
                    "escape_decode() argument 2 must be str or None, not {}",
                    value::type_name(value)
                ))
            }
        },
    };
    if !matches!(errors, "strict" | "ignore" | "replace") {
        return exc::raise_with_message(
            VALUE_ERROR,
            &format!("decoding error; unknown error handling code: {errors}"),
        );
    }
    let strict = errors == "strict";
    let replace = errors == "replace";
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0usize;
    while i < data.len() {
        let byte = data[i];
        if byte != b'\\' {
            out.push(byte);
            i += 1;
            continue;
        }
        if i + 1 >= data.len() {
            return exc::raise_with_message(VALUE_ERROR, "Trailing \\ in string");
        }
        let escape = data[i + 1];
        match escape {
            b'\\' | b'\'' | b'"' => {
                out.push(escape);
                i += 2;
            }
            b'a' => {
                out.push(0x07);
                i += 2;
            }
            b'b' => {
                out.push(0x08);
                i += 2;
            }
            b'f' => {
                out.push(0x0c);
                i += 2;
            }
            b'n' => {
                out.push(b'\n');
                i += 2;
            }
            b'r' => {
                out.push(b'\r');
                i += 2;
            }
            b't' => {
                out.push(b'\t');
                i += 2;
            }
            b'v' => {
                out.push(0x0b);
                i += 2;
            }
            b'0'..=b'7' => {
                let mut value: u32 = 0;
                let mut digits = 0usize;
                let mut j = i + 1;
                while digits < 3 && j < data.len() && (b'0'..=b'7').contains(&data[j]) {
                    value = value * 8 + u32::from(data[j] - b'0');
                    digits += 1;
                    j += 1;
                }
                out.push((value & 0xff) as u8);
                i = j;
            }
            b'x' => {
                let digits_start = i + 2;
                let mut j = digits_start;
                while j < data.len() && j < digits_start + 2 && data[j].is_ascii_hexdigit() {
                    j += 1;
                }
                let digits = j - digits_start;
                if digits == 2 {
                    let hex = std::str::from_utf8(&data[digits_start..j]).unwrap_or("00");
                    out.push(u8::from_str_radix(hex, 16).unwrap_or(0));
                    i = j;
                } else if strict {
                    return exc::raise_with_message(
                        VALUE_ERROR,
                        &format!("invalid \\x escape at position {i}"),
                    );
                } else {
                    if replace {
                        out.push(b'?');
                    }
                    i = j;
                }
            }
            _ => {
                out.push(b'\\');
                out.push(escape);
                i += 2;
            }
        }
    }
    let decoded = value::bytes_new(out);
    let length = ops::int_result(data.len() as i64);
    value::tuple_new(vec![decoded, length])
}

// registries

/// The stream/incremental codec base classes exposed by `codecs`.
///
/// `Codec`, the stream classes and `EncodedFile` are marker classes: Hydro's
/// streams are native objects, so an empty cached class is the faithful
/// identity used by `isinstance` checks and by `encodings.*` subclasses.
/// `IncrementalEncoder`/`IncrementalDecoder` and their buffered subclasses are
/// real: `encodings/idna.py` and `encodings/punycode.py` subclass them and
/// inherit `__init__`/`encode`/`decode`/`reset`/`getstate`/`setstate`.
pub(crate) fn stream_class(name: &str) -> i64 {
    let key = format!("codecs.class.{name}");
    if let Some(class) = crate::core::globals::registry_get(&key) {
        return class;
    }
    let methods: Vec<(String, i64, hydro_ir::MethodKind)> = match name {
        "IncrementalEncoder" => codec_base_methods(
            "IncrementalEncoder",
            &[
                ("__init__", usize::MAX),
                ("encode", usize::MAX),
                ("reset", 1),
                ("getstate", 1),
                ("setstate", 2),
            ],
        ),
        "IncrementalDecoder" => codec_base_methods(
            "IncrementalDecoder",
            &[
                ("__init__", usize::MAX),
                ("decode", usize::MAX),
                ("reset", 1),
                ("getstate", 1),
                ("setstate", 2),
            ],
        ),
        "BufferedIncrementalEncoder" => codec_base_methods(
            "BufferedIncrementalEncoder",
            &[
                ("__init__", usize::MAX),
                ("encode", usize::MAX),
                ("reset", 1),
                ("getstate", 1),
                ("setstate", 2),
            ],
        ),
        "BufferedIncrementalDecoder" => codec_base_methods(
            "BufferedIncrementalDecoder",
            &[
                ("__init__", usize::MAX),
                ("decode", usize::MAX),
                ("reset", 1),
                ("getstate", 1),
                ("setstate", 2),
            ],
        ),
        _ => Vec::new(),
    };
    let values: Vec<i64> = methods.iter().map(|(_, function, _)| *function).collect();
    let roots = heap::root_values(&values);
    let class = value::class_new_full(name.to_string(), NONE, methods, Vec::new());
    heap::release_roots(roots);
    crate::core::globals::registry_set(&key, class);
    class
}

/// The method table of one `codecs` base class. `native_function_new` needs a
/// `'static` name, so each entry spells its full dispatch name.
fn codec_base_methods(
    class: &'static str,
    methods: &[(&'static str, usize)],
) -> Vec<(String, i64, hydro_ir::MethodKind)> {
    methods
        .iter()
        .map(|(method, arity)| {
            let full: &'static str = match (class, *method) {
                ("IncrementalEncoder", "__init__") => "IncrementalEncoder.__init__",
                ("IncrementalEncoder", "encode") => "IncrementalEncoder.encode",
                ("IncrementalEncoder", "reset") => "IncrementalEncoder.reset",
                ("IncrementalEncoder", "getstate") => "IncrementalEncoder.getstate",
                ("IncrementalEncoder", "setstate") => "IncrementalEncoder.setstate",
                ("IncrementalDecoder", "__init__") => "IncrementalDecoder.__init__",
                ("IncrementalDecoder", "decode") => "IncrementalDecoder.decode",
                ("IncrementalDecoder", "reset") => "IncrementalDecoder.reset",
                ("IncrementalDecoder", "getstate") => "IncrementalDecoder.getstate",
                ("IncrementalDecoder", "setstate") => "IncrementalDecoder.setstate",
                ("BufferedIncrementalEncoder", "__init__") => {
                    "BufferedIncrementalEncoder.__init__"
                }
                ("BufferedIncrementalEncoder", "encode") => "BufferedIncrementalEncoder.encode",
                ("BufferedIncrementalEncoder", "reset") => "BufferedIncrementalEncoder.reset",
                ("BufferedIncrementalEncoder", "getstate") => {
                    "BufferedIncrementalEncoder.getstate"
                }
                ("BufferedIncrementalEncoder", "setstate") => {
                    "BufferedIncrementalEncoder.setstate"
                }
                ("BufferedIncrementalDecoder", "__init__") => {
                    "BufferedIncrementalDecoder.__init__"
                }
                ("BufferedIncrementalDecoder", "decode") => "BufferedIncrementalDecoder.decode",
                ("BufferedIncrementalDecoder", "reset") => "BufferedIncrementalDecoder.reset",
                ("BufferedIncrementalDecoder", "getstate") => {
                    "BufferedIncrementalDecoder.getstate"
                }
                ("BufferedIncrementalDecoder", "setstate") => {
                    "BufferedIncrementalDecoder.setstate"
                }
                _ => unreachable!("codec base method table is complete"),
            };
            (
                method.to_string(),
                value::native_function_new("codecs", full, *arity),
                hydro_ir::MethodKind::Normal,
            )
        })
        .collect()
}

/// `IncrementalEncoder`/`IncrementalDecoder` method dispatch.
///
/// The base class only holds the error handler; a concrete codec overrides
/// `encode`/`decode`. Calling the base implementation raises
/// `NotImplementedError`, like CPython's `codecs.IncrementalEncoder`.
fn incremental_base_method(method: &str, args: &[i64], encoder: bool) -> i64 {
    let Some(&instance) = args.first() else {
        return type_error("incremental codec method missing self");
    };
    match method {
        "__init__" => {
            let errors = args
                .get(1)
                .copied()
                .filter(|value| *value != NONE)
                .unwrap_or_else(|| value::str_alloc("strict".to_string()));
            codec_store(instance, "errors", errors);
            NONE
        }
        "reset" => NONE,
        // CPython's `(buffered_input, additional_state_info)` contract: the
        // base decoder buffers nothing and has no extra state; an incremental
        // encoder's `getstate` is the plain integer `0`.
        "getstate" => {
            if encoder {
                ops::int_result(0)
            } else {
                value::tuple_new(vec![value::bytes_new(Vec::new()), ops::int_result(0)])
            }
        }
        "setstate" => NONE,
        "encode" | "decode" => exc::raise_with_message(
            exc::NOT_IMPLEMENTED_ERROR,
            if encoder {
                "encode() must be implemented by a concrete codec"
            } else {
                "decode() must be implemented by a concrete codec"
            },
        ),
        _ => type_error(&format!("unknown incremental codec method '{method}'")),
    }
}

/// `BufferedIncrementalEncoder`/`BufferedIncrementalDecoder` method dispatch.
///
/// The subclass supplies `_buffer_encode`/`_buffer_decode(input, errors,
/// final)` returning `(result, consumed)`; the base keeps the unconsumed tail
/// so a split multibyte sequence is carried to the next call.
fn buffered_incremental_method(method: &str, args: &[i64], encoder: bool) -> i64 {
    let Some(&instance) = args.first() else {
        return type_error("buffered incremental codec method missing self");
    };
    match method {
        "__init__" => {
            let errors = args
                .get(1)
                .copied()
                .filter(|value| *value != NONE)
                .unwrap_or_else(|| value::str_alloc("strict".to_string()));
            codec_store(instance, "errors", errors);
            let empty = if encoder {
                value::str_alloc(String::new())
            } else {
                value::bytes_new(Vec::new())
            };
            codec_store(instance, "buffer", empty);
            NONE
        }
        "encode" | "decode" => {
            let Some(&input) = args.get(1) else {
                return type_error(&format!("{method}() missing required argument 'input'"));
            };
            let final_ = args.get(2).copied().map(value::truthy).unwrap_or(false);
            let buffer = value::instance_attr(instance, "buffer").unwrap_or(NONE);
            let buffer_empty = buffer == NONE
                || value::as_str(buffer).is_some_and(str::is_empty)
                || value::as_bytes(buffer).is_some_and(<[u8]>::is_empty);
            let combined = if buffer_empty {
                input
            } else {
                let combined = ops::add(buffer, input);
                if exc::pending() {
                    return NONE;
                }
                combined
            };
            let target = if encoder {
                "_buffer_encode"
            } else {
                "_buffer_decode"
            };
            // A Python function stored as the class attribute is a method and
            // receives the receiver implicitly. A builtin/native function is
            // not a descriptor (CPython's `utf_8_decode`), so `self._buffer_decode`
            // is the unbound function and must be called with exactly the
            // `(input, errors, final)` operands.
            let raw = value::instance_class_value(instance)
                .and_then(|class| value::class_lookup(class, target));
            let callback = match raw {
                Some(crate::core::value::ClassEntry::Attr(item))
                    if value::function_native_name(item).is_some() =>
                {
                    item
                }
                Some(crate::core::value::ClassEntry::Method(
                    hydro_ir::MethodKind::Normal,
                    function,
                )) if value::function_native_name(function).is_some() => function,
                _ => crate::core::methods::getattr(instance, target.as_ptr(), target.len()),
            };
            if exc::pending() {
                return NONE;
            }
            let errors = value::instance_attr(instance, "errors").unwrap_or(NONE);
            let call_args = [combined, errors, value::bool_value(final_)];
            let roots = heap::root_values(&[instance, combined, errors, callback]);
            let result = crate::core::builtins::call(callback, 3, call_args.as_ptr());
            heap::release_roots(roots);
            if exc::pending() {
                return NONE;
            }
            let Some(items) = value::as_tuple(result) else {
                return type_error(&format!(
                    "{target}() must return a (result, consumed) tuple, not {}",
                    value::type_name(result)
                ));
            };
            if items.len() != 2 {
                return type_error(&format!(
                    "{target}() must return a (result, consumed) tuple"
                ));
            }
            let consumed = value::as_integer(items[1]).unwrap_or(0);
            let rest = drop_codec_prefix(combined, consumed);
            if exc::pending() {
                return NONE;
            }
            codec_store(instance, "buffer", rest);
            items[0]
        }
        "reset" => {
            let empty = if encoder {
                value::str_alloc(String::new())
            } else {
                value::bytes_new(Vec::new())
            };
            codec_store(instance, "buffer", empty);
            NONE
        }
        // `(buffer, 0)` for a decoder (`BufferedIncrementalDecoder`); an
        // encoder reports its non-empty buffer or `0`.
        "getstate" => {
            let buffer = value::instance_attr(instance, "buffer").unwrap_or(NONE);
            if encoder {
                if value::truthy(buffer) {
                    buffer
                } else {
                    ops::int_result(0)
                }
            } else {
                value::tuple_new(vec![buffer, ops::int_result(0)])
            }
        }
        "setstate" => {
            let state = args.get(1).copied().unwrap_or(NONE);
            let buffer = if encoder {
                if value::truthy(state) {
                    state
                } else {
                    value::str_alloc(String::new())
                }
            } else {
                value::as_tuple(state)
                    .and_then(|items| items.first().copied())
                    .unwrap_or(state)
            };
            codec_store(instance, "buffer", buffer);
            NONE
        }
        _ => type_error(&format!("unknown buffered codec method '{method}'")),
    }
}

/// Stores an instance attribute, rooting `value` across the allocation.
fn codec_store(instance: i64, name: &str, value: i64) {
    let roots = heap::root_values(&[value]);
    value::instance_setattr(instance, name.to_string(), value);
    heap::release_roots(roots);
}

/// `input[consumed:]` for the str/bytes buffer of a buffered codec.
///
/// A `str` input is indexed by code point and a bytes input by byte, like
/// CPython's subclass protocol.
fn drop_codec_prefix(input: i64, consumed: i64) -> i64 {
    let start = usize::try_from(consumed.max(0)).unwrap_or(usize::MAX);
    if let Some(text) = value::as_str(input) {
        let rest: Vec<u32> = value::str_codes(text).skip(start).collect();
        return value::str_alloc(value::str_from_codes(rest));
    }
    if let Some(bytes) = value::as_bytes(input) {
        let start = start.min(bytes.len());
        return value::bytes_new(bytes[start..].to_vec());
    }
    NONE
}

/// `getdecoder(encoding)` / `getencoder(encoding)` / `getreader(encoding)` /
/// `getwriter(encoding)`: the matching member of the `CodecInfo` returned by
/// `lookup`.
///
/// The native single-byte `CodecInfo` is stateless: only `encode`/`decode` are
/// set, while `streamreader`/`streamwriter` are `None`. Their real stream
/// classes live in the vendored `encodings.<name>` module, so a missing member
/// is read from `getregentry()` instead of returning `None` (which would make
/// `codecs.getwriter("utf-8")` unusable).
fn codec_member(args: &[i64], member: &str) -> i64 {
    let info = lookup(args);
    if exc::pending() {
        return info;
    }
    let roots = crate::heap::root_values(&[info]);
    let result = crate::core::methods::getattr(info, member.as_ptr(), member.len());
    if exc::pending() {
        crate::heap::release_roots(roots);
        return result;
    }
    let output = if result == NONE {
        let encoding = args
            .first()
            .and_then(|argument| value::as_str(*argument))
            .unwrap_or("");
        encoding_incremental_member(encoding, member).unwrap_or(NONE)
    } else {
        result
    };
    crate::heap::release_roots(roots);
    output
}

/// `getincrementaldecoder(encoding)` / `getincrementalencoder(encoding)`.
///
/// `Lib/codecs.py` reads the matching `CodecInfo` member and raises
/// `LookupError(encoding)` when it is `None`; a codec without incremental
/// support is a lookup failure, not a stateless function.
fn incremental_member(args: &[i64], member: &str) -> i64 {
    let info = lookup(args);
    if exc::pending() {
        return info;
    }
    let roots = crate::heap::root_values(&[info]);
    let result = crate::core::methods::getattr(info, member.as_ptr(), member.len());
    if exc::pending() {
        crate::heap::release_roots(roots);
        return result;
    }
    let output = if result == NONE {
        let encoding = args
            .first()
            .and_then(|argument| value::as_str(*argument))
            .unwrap_or("");
        // The built-in fixed codecs answer `lookup` directly with a stateless
        // `CodecInfo`. Their incremental classes live in the vendored
        // `encodings.<name>` module, so import it and read the class from its
        // `getregentry()` result rather than reporting a spurious LookupError.
        match encoding_incremental_member(encoding, member) {
            Some(incremental) => incremental,
            None => exc::raise_with_message(LOOKUP_ERROR, encoding),
        }
    } else {
        result
    };
    crate::heap::release_roots(roots);
    output
}

/// Reads an incremental class from the vendored `encodings.<name>` module.
///
/// The fixed built-in codecs answer `lookup` with a stateless `CodecInfo`;
/// their `IncrementalEncoder`/`IncrementalDecoder` classes are only defined in
/// the pure-Python `encodings` modules. Importing the module and reading the
/// member from `getregentry()` keeps `getincrementaldecoder("utf-8")` working
/// without teaching the native fixed codec every incremental class.
fn encoding_incremental_member(encoding: &str, member: &str) -> Option<i64> {
    let normalized = normalize_encoding(encoding);
    if normalized.is_empty() {
        return None;
    }
    // The incremental classes live in the canonical `encodings.<program>`
    // module, so an alias (`latin9`, `sjis`, ...) must be mapped to its
    // programmatic name before the import; `encodings.latin9` does not exist.
    let program = CODEC_ALIASES
        .iter()
        .find(|entry| entry.0 == normalized.as_str())
        .map_or(normalized.as_str(), |entry| entry.1);
    let module_name = format!("encodings.{program}");
    let module_value = value::str_alloc(module_name.clone());
    let roots = heap::root_values(std::slice::from_ref(&module_value));
    crate::modules::importlib::import_module(module_value, NONE);
    heap::release_roots(roots);
    if exc::pending() {
        exc::clear();
        return None;
    }
    let getregentry = crate::modules::module_get_by_name(&module_name, "getregentry");
    if exc::pending() {
        exc::clear();
        return None;
    }
    if getregentry == NONE {
        return None;
    }
    let info = crate::builtins::call(getregentry, 0, std::ptr::null());
    if exc::pending() {
        exc::clear();
        return None;
    }
    let roots = heap::root_values(std::slice::from_ref(&info));
    let incremental = crate::core::methods::getattr(info, member.as_ptr(), member.len());
    heap::release_roots(roots);
    if exc::pending() {
        exc::clear();
        return None;
    }
    (incremental != NONE).then_some(incremental)
}

/// `lookup(name)`: the built-in codecs (and their aliases) are answered
/// first; other names consult the registered search functions.
///
/// The name is normalized the way `_codecs.lookup` normalizes it (lowercase
/// ASCII alphanumerics and dots, every other run becomes one underscore)
/// before the registry and the search functions see it, so `AAA-8` reaches a
/// search function as `aaa_8`. The error message keeps the caller's
/// spelling.
fn lookup(args: &[i64]) -> i64 {
    let Some(&argument) = args.first() else {
        return type_error("lookup() missing required argument 'encoding'");
    };
    let name = match value::as_str(argument) {
        Some(name) => name,
        None => {
            return type_error(&format!(
                "lookup() argument must be str, not {}",
                value::type_name(argument)
            ))
        }
    };
    // `_codecs.lookup` rejects embedded NULs before normalizing.
    if name.contains('\0') {
        return exc::raise_with_message(VALUE_ERROR, "embedded null character");
    }
    if let Some(codec) = codec_for_name(name) {
        // The multibyte codecs also have a pure-Python `encodings.*` module
        // whose `getregentry()` supplies the incremental codec classes (backed
        // by `_multibytecodec`). CPython's registry consults the search
        // functions first, so `codecs.lookup('gb2312').incrementalencoder` is
        // the Python class rather than `None`; the other built-in codecs keep
        // the native entry (the single-byte `encodings` stream classes are
        // markers here, so the native `CodecInfo` is the faithful one).
        if matches!(codec, Codec::Multibyte { .. }) {
            if let Some(info) = lookup_search_functions(name) {
                return info;
            }
        }
        return codec_info(codec);
    }
    if let Some(info) = lookup_search_functions(name) {
        return info;
    }
    lookup_error_message(&format!("unknown encoding: {name}"))
}

/// Consults the registered codec search functions (normally only
/// `encodings.search_function`), returning `None` when every one of them
/// declines and the caller should fall back to `LookupError`.
fn lookup_search_functions(name: &str) -> Option<i64> {
    ensure_encodings_registered();
    let search_functions: Vec<i64> = SEARCH_FUNCTIONS.with(|functions| functions.borrow().clone());
    // CPython passes the *normalized* name to every search function, and the
    // interned value must survive the Python calls below (they may collect).
    let name_value = value::str_alloc(normalize_encoding(name));
    let roots = crate::heap::root_values(&[name_value]);
    for function in search_functions {
        let result = core_builtins::call(function, 1, [name_value].as_ptr());
        if exc::pending() {
            crate::heap::release_roots(roots);
            return Some(result);
        }
        if result == NONE {
            continue;
        }
        // A search function may return a plain 4-tuple, which CPython
        // returns verbatim (all-`None` entries included), or the
        // `codecs.CodecInfo` entry `encodings.search_function` builds.
        if value::instance_class_value(result) == Some(codecs_codecinfo_class()) {
            crate::heap::release_roots(roots);
            return Some(result);
        }
        let Some(items) = value::as_tuple(result) else {
            crate::heap::release_roots(roots);
            return Some(type_error("codec search functions must return 4-tuples"));
        };
        if items.len() != 4 {
            crate::heap::release_roots(roots);
            return Some(type_error("codec search functions must return 4-tuples"));
        }
        crate::heap::release_roots(roots);
        return Some(result);
    }
    crate::heap::release_roots(roots);
    None
}

/// Cached `codecs.CodecInfo` class value.
///
/// CPython's `CodecInfo` is a `tuple` subclass carrying the first four codec
/// functions as its sequence and the remaining fields as attributes. Hydro
/// has one native instance representation, so the class stores every field as
/// an instance attribute; `isinstance(entry, codecs.CodecInfo)` and attribute
/// reads behave like CPython, and `codecs.lookup` accepts these entries from
/// registered search functions.
pub(crate) fn codecs_codecinfo_class() -> i64 {
    const KEY: &str = "codecs.CodecInfo.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let class = value::class_new_full(
        "CodecInfo".to_string(),
        NONE,
        Vec::new(),
        // CPython's class-level default: codecs are text encodings unless a
        // constructor argument overrides it.
        vec![
            ("_is_text_encoding".to_string(), value::TRUE),
            (value::NATIVE_CODECINFO_CLASS_MARKER.to_string(), value::TRUE),
        ],
    );
    globals::registry_set(KEY, class);
    class
}

/// `CodecInfo(encode, decode, streamreader=None, streamwriter=None,
/// incrementalencoder=None, incrementaldecoder=None, name=None,
/// *, _is_text_encoding=None)`.
///
/// Every argument is stored on the instance, including the defaulted `None`
/// slots; `_is_text_encoding` defaults to `True` like the class attribute in
/// CPython (`None` leaves it unset, so the class default applies).
pub(crate) fn codecs_codecinfo_new(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if args.len() > 7 {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "CodecInfo() takes at most 7 positional arguments ({} given)",
                args.len()
            ),
        );
    }
    let mut slots = args.to_vec();
    slots.resize(7, NONE);
    let mut encode_given = !args.is_empty();
    let mut decode_given = args.len() >= 2;
    let mut is_text = NONE;
    for (name, item) in keywords {
        let slot = match name.as_str() {
            "encode" => {
                encode_given = true;
                0
            }
            "decode" => {
                decode_given = true;
                1
            }
            "streamreader" => 2,
            "streamwriter" => 3,
            "incrementalencoder" => 4,
            "incrementaldecoder" => 5,
            "name" => 6,
            "_is_text_encoding" => {
                is_text = *item;
                continue;
            }
            _ => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("CodecInfo() got an unexpected keyword argument '{name}'"),
                )
            }
        };
        while slots.len() <= slot {
            slots.push(NONE);
        }
        if slot < args.len() {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!("CodecInfo() got multiple values for argument '{name}'"),
            );
        }
        slots[slot] = *item;
    }
    if !encode_given {
        return exc::raise_with_message(
            TYPE_ERROR,
            "CodecInfo() missing required argument 'encode' (pos 1)",
        );
    }
    if !decode_given {
        return exc::raise_with_message(
            TYPE_ERROR,
            "CodecInfo() missing required argument 'decode' (pos 2)",
        );
    }
    let instance = value::instance_new(codecs_codecinfo_class());
    let roots = heap::root_values(&[instance]);
    let mut values = slots.clone();
    if is_text != NONE {
        values.push(is_text);
    }
    let value_roots = heap::root_values(&values);
    for (name, item) in [
        ("encode", slots[0]),
        ("decode", slots[1]),
        ("streamreader", slots[2]),
        ("streamwriter", slots[3]),
        ("incrementalencoder", slots[4]),
        ("incrementaldecoder", slots[5]),
        ("name", slots[6]),
    ] {
        value::instance_setattr(instance, name.to_string(), item);
    }
    if is_text != NONE {
        value::instance_setattr(instance, "_is_text_encoding".to_string(), is_text);
    }
    heap::release_roots(value_roots);
    heap::release_roots(roots);
    instance
}

/// `CodecInfo[i]`, the named-tuple view of a codec entry.
///
/// CPython's `CodecInfo` is a `collections.namedtuple` subclass, so positional
/// indexing and slicing return the codec fields in declaration order. Hydro
/// stores them as instance attributes; this adapter rebuilds the tuple view so
/// `codecs.lookup(name)[3]` (the stream writer, used by `urllib3`) works like
/// CPython. Returns `None` when `obj` is not a `CodecInfo` instance.
pub(crate) fn codecinfo_subscript(obj: i64, index: i64) -> Option<i64> {
    if value::instance_class_value(obj) != Some(codecs_codecinfo_class()) {
        return None;
    }
    const FIELDS: [&str; 7] = [
        "encode",
        "decode",
        "streamreader",
        "streamwriter",
        "incrementalencoder",
        "incrementaldecoder",
        "name",
    ];
    let fields = FIELDS
        .iter()
        .map(|name| value::instance_attr(obj, name).unwrap_or(NONE))
        .collect();
    let tuple = value::tuple_new(fields);
    let roots = heap::root_values(&[tuple]);
    let item = crate::core::container::subscript(tuple, index);
    heap::release_roots(roots);
    Some(item)
}

/// Cached `CodecInfo` for a built-in codec.
///
/// `encode`/`decode` are the stateless per-codec functions, which take
/// `(input, errors='strict')`; `name` is the canonical spelling and
/// `_is_text_encoding` follows [`Codec::is_text`]. The stream and incremental
/// members are absent (`None`): this runtime has no incremental codec object
/// yet, and `CodecInfo` permits `None` (the incremental getters then raise
/// `LookupError`, exactly like a CPython codec that omits them).
fn codec_info(codec: Codec) -> i64 {
    let key = format!("_codecs.codec_info.{}", codec.name());
    if let Some(cached) = globals::registry_get(&key) {
        return cached;
    }
    let (encode_name, encode_arity, decode_name, decode_arity) = match codec {
        Codec::Utf8 => ("utf_8_encode", 1, "utf_8_decode", 3),
        Codec::Ascii => ("ascii_encode", 2, "ascii_decode", 2),
        Codec::Latin1 => ("latin_1_encode", 2, "latin_1_decode", 2),
        // Every other codec uses the generic `{prog}_encode`/`{prog}_decode`
        // entry points [`call`] dispatches back to this module's engines.
        other => {
            let encode: &'static str =
                Box::leak(format!("{}_encode", other.prog()).into_boxed_str());
            let decode: &'static str =
                Box::leak(format!("{}_decode", other.prog()).into_boxed_str());
            (encode, 2, decode, 3)
        }
    };
    let encode = value::native_function_new("_codecs", encode_name, encode_arity);
    let decode = value::native_function_new("_codecs", decode_name, decode_arity);
    let name_value = value::str_alloc(codec.name().to_string());
    let is_text = value::bool_value(codec.is_text());
    let roots = heap::root_values(&[encode, decode, name_value, is_text]);
    // `CodecInfo(encode, decode, streamreader=None, streamwriter=None,
    // incrementalencoder=None, incrementaldecoder=None, name=<canonical>,
    // _is_text_encoding=<flag>)`, the shape `Lib/codecs.py` documents.
    let info = codecs_codecinfo_new(
        &[encode, decode, NONE, NONE, NONE, NONE, name_value],
        &[("_is_text_encoding".to_string(), is_text)],
    );
    if !exc::pending() {
        let info_roots = heap::root_values(std::slice::from_ref(&info));
        globals::registry_set(&key, info);
        heap::release_roots(info_roots);
    }
    heap::release_roots(roots);
    info
}

fn register(args: &[i64]) -> i64 {
    let function = args[0];
    if !value::truthy(core_builtins::callable(function)) {
        return type_error("argument must be callable");
    }
    heap::add_thread_root(function);
    SEARCH_FUNCTIONS.with(|functions| functions.borrow_mut().push(function));
    NONE
}

fn unregister(args: &[i64]) -> i64 {
    // CPython's unregister never diagnoses its argument; it silently removes
    // matching callables.
    let function = args[0];
    SEARCH_FUNCTIONS.with(|functions| {
        functions
            .borrow_mut()
            .retain(|registered| *registered != function);
    });
    NONE
}

fn register_error(args: &[i64]) -> i64 {
    let name = match value::as_str(args[0]) {
        Some(name) => name.to_string(),
        None => {
            return type_error(&format!(
                "register_error() argument 1 must be str, not {}",
                value::type_name(args[0])
            ))
        }
    };
    let handler = args[1];
    if !value::truthy(core_builtins::callable(handler)) {
        return type_error("handler must be callable");
    }
    heap::add_thread_root(handler);
    ERROR_HANDLERS.with(|handlers| {
        let mut handlers = handlers.borrow_mut();
        handlers.retain(|(registered, _)| registered.as_str() != name);
        handlers.push((name, handler));
    });
    NONE
}

/// `_codecs._unregister_error(errors)`: removes a custom error handler.
///
/// CPython 3.14 semantics: built-in handler names raise `ValueError` (they
/// cannot be unregistered), a custom name returns `True` when removed and
/// `False` when no handler was registered under it.
fn unregister_error(args: &[i64]) -> i64 {
    const BUILTIN: [&str; 8] = [
        "strict",
        "ignore",
        "replace",
        "xmlcharrefreplace",
        "backslashreplace",
        "namereplace",
        "surrogatepass",
        "surrogateescape",
    ];
    let name = match value::as_str(args[0]) {
        Some(name) => name.to_string(),
        None => {
            return type_error(&format!(
                "_unregister_error() argument 1 must be str, not {}",
                value::type_name(args[0])
            ))
        }
    };
    if BUILTIN.contains(&name.as_str()) {
        return exc::raise_with_message(
            VALUE_ERROR,
            &format!("cannot un-register built-in error handler '{name}'"),
        );
    }
    let removed = ERROR_HANDLERS.with(|handlers| {
        let mut handlers = handlers.borrow_mut();
        match handlers
            .iter()
            .rposition(|(registered, _)| registered == &name)
        {
            Some(index) => {
                handlers.remove(index);
                true
            }
            None => false,
        }
    });
    value::bool_value(removed)
}

fn lookup_error(args: &[i64]) -> i64 {
    let name = match value::as_str(args[0]) {
        Some(name) => name,
        None => {
            return type_error(&format!(
                "lookup_error() argument 1 must be str, not {}",
                value::type_name(args[0])
            ))
        }
    };
    if let Some(handler) = registered_error(name) {
        return handler;
    }
    if let Some(handler) = builtin_error_handler(name) {
        return handler;
    }
    lookup_error_message(&format!("unknown error handler name '{name}'"))
}

/// Native function value for a built-in error handler, cached for identity.
fn builtin_error_handler(name: &str) -> Option<i64> {
    let cache_key = match name {
        "strict" => "_codecs.strict_errors",
        "ignore" => "_codecs.ignore_errors",
        "replace" => "_codecs.replace_errors",
        "surrogateescape" => "_codecs.surrogateescape_errors",
        "surrogatepass" => "_codecs.surrogatepass_errors",
        "backslashreplace" => "_codecs.backslashreplace_errors",
        "xmlcharrefreplace" => "_codecs.xmlcharrefreplace_errors",
        _ => return None,
    };
    if let Some(cached) = globals::registry_get(cache_key) {
        return Some(cached);
    }
    // The central `codecs` module spec declares these handler bodies (the
    // accelerator module's spec does not), and `native_function_new` resolves
    // a call through the module it names. Both modules dispatch to this
    // module's implementation.
    let function = value::native_function_new("codecs", leak_handler_name(name), 1);
    globals::registry_set(cache_key, function);
    Some(function)
}

/// `native_function_new` stores `&'static str` names. The four handler names
/// are fixed, so interning them once is enough.
fn leak_handler_name(name: &str) -> &'static str {
    match name {
        "strict" => "strict_errors",
        "ignore" => "ignore_errors",
        "surrogateescape" => "surrogateescape_errors",
        "surrogatepass" => "surrogatepass_errors",
        "backslashreplace" => "backslashreplace_errors",
        "xmlcharrefreplace" => "xmlcharrefreplace_errors",
        _ => "replace_errors",
    }
}

// Built-in error handlers

/// Extracts the `end` position from a `UnicodeDecodeError`/`UnicodeEncodeError`
/// created by this module (`args[3]`).
fn error_handler_end(exception: i64) -> Result<i64, i64> {
    let Some(data) = value::exception_data(exception) else {
        return Err(type_error(
            "error handler expects a UnicodeDecodeError or UnicodeEncodeError",
        ));
    };
    let Some(text) = data.args.get(3) else {
        return Err(type_error(
            "error handler expects a Unicode error with start/end args",
        ));
    };
    match text.parse::<i64>() {
        Ok(end) => Ok(end),
        Err(_) => Err(type_error(
            "error handler expects a Unicode error with start/end args",
        )),
    }
}

fn strict_errors(args: &[i64]) -> i64 {
    if value::exception_data(args[0]).is_none() {
        return type_error("strict_errors() argument must be an exception");
    }
    exc::raise_value(args[0])
}

fn ignore_errors(args: &[i64]) -> i64 {
    let end = match error_handler_end(args[0]) {
        Ok(end) => end,
        Err(error) => return error,
    };
    let replacement = value::str_alloc(String::new());
    let position = ops::int_result(end);
    value::tuple_new(vec![replacement, position])
}

fn replace_errors(args: &[i64]) -> i64 {
    let end = match error_handler_end(args[0]) {
        Ok(end) => end,
        Err(error) => return error,
    };
    // CPython uses U+FFFD for undecodable bytes and '?' for characters the
    // target codec cannot encode.
    let replacement_text = match value::exception_data(args[0]).map(|data| data.tag) {
        Some(UNICODE_DECODE_ERROR) => "\u{FFFD}",
        _ => "?",
    };
    let replacement = value::str_alloc(replacement_text.to_string());
    let position = ops::int_result(end);
    value::tuple_new(vec![replacement, position])
}

/// Extracts the `start` position from a `UnicodeDecodeError`/
/// `UnicodeEncodeError` created by this module (`args[2]`).
fn error_handler_start(exception: i64) -> Result<i64, i64> {
    let Some(data) = value::exception_data(exception) else {
        return Err(type_error(
            "error handler expects a UnicodeDecodeError or UnicodeEncodeError",
        ));
    };
    let Some(text) = data.args.get(2) else {
        return Err(type_error(
            "error handler expects a Unicode error with start/end args",
        ));
    };
    text.parse::<i64>()
        .map_err(|_| type_error("error handler expects a Unicode error with start/end args"))
}

/// `surrogateescape_errors(exception)`: the PEP 383 handler returned by
/// `lookup_error('surrogateescape')`.
///
/// Decoding escapes up to four consecutive non-ASCII bytes of the rejected
/// span, one lone surrogate `0xDC00 + b` per byte. CPython refuses to escape
/// an ASCII byte: when the span starts with one (a UTF-16/UTF-32 error
/// usually does), the original exception is re-raised. Encoding maps
/// `0xDC80..=0xDCFF` back to its byte and re-raises for a code point outside
/// that range.
fn surrogateescape_errors(args: &[i64]) -> i64 {
    let Some(data) = value::exception_data(args[0]) else {
        return wrong_exception_type(args[0]);
    };
    let tag = data.tag;
    if tag == UNICODE_DECODE_ERROR {
        let start = match error_handler_start(args[0]) {
            Ok(start) => start,
            Err(error) => return error,
        };
        let Some(bytes) = decode_error_bytes(args[0]) else {
            return exc::raise_value(args[0]);
        };
        let start = start.max(0) as usize;
        let mut codes = Vec::new();
        let mut consumed = 0usize;
        while consumed < 4 && start + consumed < bytes.len() {
            let byte = bytes[start + consumed];
            // CPython refuses to escape ASCII bytes.
            if byte < 0x80 {
                break;
            }
            codes.push(0xDC00 + u32::from(byte));
            consumed += 1;
        }
        if consumed == 0 {
            // The codec complained about an ASCII byte; leave the error
            // untouched, like CPython.
            return exc::raise_value(args[0]);
        }
        let replacement = value::str_from_codes(codes);
        return value::tuple_new(vec![
            value::str_alloc(replacement),
            ops::int_result(start as i64 + consumed as i64),
        ]);
    }
    if tag == UNICODE_ENCODE_ERROR {
        let start = match error_handler_start(args[0]) {
            Ok(start) => start,
            Err(error) => return error,
        };
        let end = match error_handler_end(args[0]) {
            Ok(end) => end,
            Err(error) => return error,
        };
        let count = (end - start).max(0) as usize;
        // Encode errors carry the source text in `args[1]`, so the rejected
        // characters are recoverable. Collect the replacement bytes before
        // allocating anything (the exception payload borrow ends there).
        let Some(text) = error_text_argument(args[0], 1) else {
            return type_error("error handler expects a Unicode error with start/end args");
        };
        let mut bytes = Vec::with_capacity(count);
        for code in value::str_codes(text)
            .skip(start.max(0) as usize)
            .take(count)
        {
            match surrogate_escape_byte(code) {
                Some(byte) => bytes.push(byte),
                None => return exc::raise_value(args[0]),
            }
        }
        let encoded = value::bytes_new(bytes);
        return value::tuple_new(vec![encoded, ops::int_result(end)]);
    }
    wrong_exception_type(args[0])
}

/// `surrogatepass_errors(exception)`: CPython's `surrogatepass` handler.
///
/// It only understands the standard UTF encodings (`utf-8`, `utf-16[-le|be]`,
/// `utf-32[-le|be]`); for any other codec the original exception is re-raised
/// unchanged, which is why `shift_jis`/`gb18030` reject `surrogatepass`
/// exactly like CPython. Decoding consumes one generalized surrogate unit
/// (`ED A0..BF ..` for UTF-8, one code unit for UTF-16/32); encoding writes
/// the surrogate in the codec's endianness.
fn surrogatepass_errors(args: &[i64]) -> i64 {
    let Some(data) = value::exception_data(args[0]) else {
        return wrong_exception_type(args[0]);
    };
    let tag = data.tag;
    if tag != UNICODE_ENCODE_ERROR && tag != UNICODE_DECODE_ERROR {
        return wrong_exception_type(args[0]);
    }
    let start = match error_handler_start(args[0]) {
        Ok(start) => start,
        Err(error) => return error,
    };
    let end = match error_handler_end(args[0]) {
        Ok(end) => end,
        Err(error) => return error,
    };
    let Some(encoding) = error_text_argument(args[0], 0) else {
        return type_error("error handler expects a Unicode error with start/end args");
    };
    let Some((unit, width)) = standard_utf_encoding(encoding) else {
        // Not a standard UTF encoding: CPython bails with the original error.
        return exc::raise_value(args[0]);
    };
    if tag == UNICODE_ENCODE_ERROR {
        let Some(text) = error_text_argument(args[0], 1) else {
            return type_error("error handler expects a Unicode error with start/end args");
        };
        let count = (end - start).max(0) as usize;
        let mut bytes = Vec::with_capacity(count.saturating_mul(width));
        for code in value::str_codes(text)
            .skip(start.max(0) as usize)
            .take(count)
        {
            // A non-surrogate character is not something this handler can
            // replace; CPython re-raises the original exception.
            if !value::is_surrogate_code(code) {
                return exc::raise_value(args[0]);
            }
            match unit {
                StandardUtf::Utf8 => {
                    let (first, second, third) = surrogate_utf8_bytes(code);
                    bytes.extend_from_slice(&[first, second, third]);
                }
                StandardUtf::Utf16Le => bytes.extend_from_slice(&(code as u16).to_le_bytes()),
                StandardUtf::Utf16Be => bytes.extend_from_slice(&(code as u16).to_be_bytes()),
                StandardUtf::Utf32Le => bytes.extend_from_slice(&code.to_le_bytes()),
                StandardUtf::Utf32Be => bytes.extend_from_slice(&code.to_be_bytes()),
            }
        }
        let encoded = value::bytes_new(bytes);
        return value::tuple_new(vec![encoded, ops::int_result(end)]);
    }
    if tag == UNICODE_DECODE_ERROR {
        let Some(bytes) = decode_error_bytes(args[0]) else {
            return exc::raise_value(args[0]);
        };
        let Some(span) = bytes.get(start.max(0) as usize..) else {
            return exc::raise_value(args[0]);
        };
        if span.len() < width {
            return exc::raise_value(args[0]);
        }
        let code = match unit {
            StandardUtf::Utf8 => {
                // The generalized UTF-8 form of a surrogate: `ed a0..bf 80..bf`.
                if span[0] & 0xF0 != 0xE0 || span[1] & 0xC0 != 0x80 || span[2] & 0xC0 != 0x80 {
                    return exc::raise_value(args[0]);
                }
                (u32::from(span[0] & 0x0F) << 12)
                    | (u32::from(span[1] & 0x3F) << 6)
                    | u32::from(span[2] & 0x3F)
            }
            StandardUtf::Utf16Le => u32::from(u16::from_le_bytes([span[0], span[1]])),
            StandardUtf::Utf16Be => u32::from(u16::from_be_bytes([span[0], span[1]])),
            StandardUtf::Utf32Le => u32::from_le_bytes([span[0], span[1], span[2], span[3]]),
            StandardUtf::Utf32Be => u32::from_be_bytes([span[0], span[1], span[2], span[3]]),
        };
        if !value::is_surrogate_code(code) {
            return exc::raise_value(args[0]);
        }
        let replacement = value::str_from_codes(std::iter::once(code));
        return value::tuple_new(vec![
            value::str_alloc(replacement),
            ops::int_result(start + width as i64),
        ]);
    }
    wrong_exception_type(args[0])
}

/// `backslashreplace_errors(exception)`: `\xNN` for rejected bytes,
/// `\xNN`/`\uNNNN`/`\UNNNNNNNN` for rejected code points.
fn backslashreplace_errors(args: &[i64]) -> i64 {
    let Some(data) = value::exception_data(args[0]) else {
        return wrong_exception_type(args[0]);
    };
    if data.tag != UNICODE_DECODE_ERROR && data.tag != UNICODE_ENCODE_ERROR {
        return wrong_exception_type(args[0]);
    }
    let start = match error_handler_start(args[0]) {
        Ok(start) => start.max(0) as usize,
        Err(error) => return error,
    };
    let end = match error_handler_end(args[0]) {
        Ok(end) => end.max(0) as usize,
        Err(error) => return error,
    };
    let mut escaped = String::new();
    let next = match data.tag {
        UNICODE_DECODE_ERROR => {
            let Some(bytes) = decode_error_bytes(args[0]) else {
                return exc::raise_value(args[0]);
            };
            if start > bytes.len() {
                return exc::raise_value(args[0]);
            }
            let end = end.min(bytes.len()).max(start);
            for byte in &bytes[start..end] {
                escaped.push_str(&format!("\\x{byte:02x}"));
            }
            end
        }
        _ => {
            let Some(text) = error_text_argument(args[0], 1) else {
                return type_error("error handler expects a Unicode error with start/end args");
            };
            let codes: Vec<u32> = value::str_codes(text).collect();
            if start > codes.len() {
                return exc::raise_value(args[0]);
            }
            let end = end.min(codes.len()).max(start);
            for &code in &codes[start..end] {
                escaped.push_str(&escaped_code(code));
            }
            end
        }
    };
    let replacement = value::str_alloc(escaped);
    value::tuple_new(vec![replacement, ops::int_result(next as i64)])
}

/// `xmlcharrefreplace_errors(exception)`: encoding-only `&#NN;` escapes.
fn xmlcharrefreplace_errors(args: &[i64]) -> i64 {
    let Some(data) = value::exception_data(args[0]) else {
        return wrong_exception_type(args[0]);
    };
    if data.tag == UNICODE_DECODE_ERROR {
        return type_error("don't know how to handle UnicodeDecodeError in error callback");
    }
    if data.tag != UNICODE_ENCODE_ERROR {
        return wrong_exception_type(args[0]);
    }
    let start = match error_handler_start(args[0]) {
        Ok(start) => start.max(0) as usize,
        Err(error) => return error,
    };
    let end = match error_handler_end(args[0]) {
        Ok(end) => end.max(0) as usize,
        Err(error) => return error,
    };
    let Some(text) = error_text_argument(args[0], 1) else {
        return type_error("error handler expects a Unicode error with start/end args");
    };
    let codes: Vec<u32> = value::str_codes(text).collect();
    if start > codes.len() {
        return exc::raise_value(args[0]);
    }
    let mut escaped = String::new();
    let end = end.min(codes.len()).max(start);
    for &code in &codes[start..end] {
        escaped.push_str(&format!("&#{code};"));
    }
    let replacement = value::str_alloc(escaped);
    value::tuple_new(vec![replacement, ops::int_result(end as i64)])
}

/// The standard UTF encodings `surrogatepass` understands, with the width of
/// one surrogate unit. Mirrors CPython's `get_standard_encoding_impl`.
#[derive(Clone, Copy)]
enum StandardUtf {
    Utf8,
    Utf16Le,
    Utf16Be,
    Utf32Le,
    Utf32Be,
}

fn standard_utf_encoding(name: &str) -> Option<(StandardUtf, usize)> {
    match normalize_encoding(name).as_str() {
        "utf8" | "utf_8" => Some((StandardUtf::Utf8, 3)),
        "utf16" | "utf_16" if NATIVE_BIG_ENDIAN => Some((StandardUtf::Utf16Be, 2)),
        "utf16" | "utf_16" => Some((StandardUtf::Utf16Le, 2)),
        "utf16_le" | "utf_16_le" | "utf16le" | "utf_16le" => Some((StandardUtf::Utf16Le, 2)),
        "utf16_be" | "utf_16_be" | "utf16be" | "utf_16be" => Some((StandardUtf::Utf16Be, 2)),
        "utf32" | "utf_32" if NATIVE_BIG_ENDIAN => Some((StandardUtf::Utf32Be, 4)),
        "utf32" | "utf_32" => Some((StandardUtf::Utf32Le, 4)),
        "utf32_le" | "utf_32_le" | "utf32le" | "utf_32le" => Some((StandardUtf::Utf32Le, 4)),
        "utf32_be" | "utf_32_be" | "utf32be" | "utf_32be" => Some((StandardUtf::Utf32Be, 4)),
        _ => None,
    }
}

/// The TypeError CPython's error handlers raise for a non-Unicode exception.
fn wrong_exception_type(exception: i64) -> i64 {
    type_error(&format!(
        "don't know how to handle {} in error callback",
        value::type_name(exception)
    ))
}

/// One string argument of an exception created by this module.
fn error_text_argument(exception: i64, index: usize) -> Option<&'static str> {
    value::exception_data(exception)?
        .args
        .get(index)
        .map(String::as_str)
}

/// Recovers the rejected byte string from a decode exception created by
/// [`decode_exception_value`]: every byte is stored as `0xDC00 + b` so lone
/// surrogates and arbitrary bytes survive the runtime's string-only exception
/// arguments. `None` when the object does not use that representation (a
/// user-constructed `UnicodeDecodeError`, for example).
fn decode_error_bytes(exception: i64) -> Option<Vec<u8>> {
    let escaped = error_text_argument(exception, 1)?;
    let mut bytes = Vec::with_capacity(escaped.chars().count());
    for code in value::str_codes(escaped) {
        if (0xDC00..=0xDCFF).contains(&code) {
            bytes.push((code - 0xDC00) as u8);
        } else {
            return None;
        }
    }
    Some(bytes)
}

/// `constant_value`'s `codecs` block: the byte-order marks, the
/// `CodecInfo` class and the stream/incremental base classes. `_codecs`
/// declares only `CodecInfo`, so the other names stay `codecs`-only.
fn constant_module(module: &str, name: &str) -> Option<i64> {
    if module == "codecs" {
        match name {
            "BOM_UTF8" => return Some(value::bytes_new(vec![0xEF, 0xBB, 0xBF])),
            "BOM_UTF16_LE" | "BOM_LE" => return Some(value::bytes_new(vec![0xFF, 0xFE])),
            "BOM_UTF16_BE" | "BOM_BE" => return Some(value::bytes_new(vec![0xFE, 0xFF])),
            "BOM_UTF32_LE" => return Some(value::bytes_new(vec![0xFF, 0xFE, 0x00, 0x00])),
            "BOM_UTF32_BE" => return Some(value::bytes_new(vec![0x00, 0x00, 0xFE, 0xFF])),
            "BOM" => {
                return Some(if cfg!(target_endian = "little") {
                    value::bytes_new(vec![0xFF, 0xFE])
                } else {
                    value::bytes_new(vec![0xFE, 0xFF])
                })
            }
            "Codec" | "StreamReader" | "StreamWriter" | "StreamReaderWriter" | "StreamRecoder"
            | "IncrementalEncoder" | "IncrementalDecoder" | "BufferedIncrementalEncoder"
            | "BufferedIncrementalDecoder" => return Some(stream_class(name)),
            _ => {}
        }
    }
    if name == "CodecInfo" {
        return Some(codecs_codecinfo_class());
    }
    None
}

/// `runtime_extra_constant`'s `codecs`/`_codecs` member: the cached
/// `CodecInfo` class value.
fn getattr_module(module: &str, name: &str) -> Option<i64> {
    if name == "CodecInfo" {
        return Some(codecs_codecinfo_class());
    }
    // `_codecs`/`codecs` expose a `{codec}_encode`/`{codec}_decode` value for
    // every registered codec (`latin_1_decode`, `gb2312_encode`, ...).
    let spec = generic_codec_spec(name)?;
    let spelling: &'static str = if module == "_codecs" { "_codecs" } else { "codecs" };
    Some(value::native_function_cached(
        spelling,
        spec.name,
        spec.max_args,
    ))
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(call),
    constant_module: Some(constant_module),
    getattr_module: Some(getattr_module),
    // The generic `{codec}_encode`/`{codec}_decode` entry points are not
    // enumerated in the central specs; resolve them dynamically.
    function_spec: Some(generic_codec_spec),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;
