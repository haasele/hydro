//! Archive writers for `shutil.make_archive`.
//!
//! CPython's `shutil` delegates to the `tarfile` and `zipfile` modules; Hydro
//! implements neither, so both containers are written here: POSIX `ustar`
//! headers (with a PAX `path`/`linkpath` record when a name does not fit the
//! fixed fields) for tar, and the local-header/central-directory layout for
//! zip. Compression reuses the primitives the runtime already links — `libz`
//! through the native `zlib` module for gzip and ZIP deflate, and the native
//! `bz2`/`lzma` codec objects — so every format CPython registers is
//! produced.
//!
//! Both writers build the archive in memory and write it once: `make_archive`
//! targets tree-sized inputs, and a single buffer keeps a failed run from
//! leaving a half-written archive behind.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::exc;
use crate::value::{self, NONE};

use super::io_error;

/// One member of the archive: the on-disk path plus the name it is stored
/// under. Directory names carry no trailing `/`; the writers add it.
pub(super) struct Entry {
    pub(super) path: PathBuf,
    pub(super) name: String,
}

/// `owner`/`group` overrides for a tar archive (CPython's `_set_uid_gid`).
///
/// A `None` field keeps the owner of the file on disk. `uname`/`gname` are
/// stored only when `pwd`/`grp` resolved the name, matching the identity
/// `tarfile` records next to the numeric id.
#[derive(Default)]
pub(super) struct Ownership {
    pub(super) uid: Option<u32>,
    pub(super) gid: Option<u32>,
    pub(super) uname: Option<String>,
    pub(super) gname: Option<String>,
}

/// The compression wrapper applied to a tar stream.
#[derive(Clone, Copy)]
pub(super) enum Compression {
    None,
    Gzip,
    Bzip2,
    Xz,
}

/// Creates `archive` holding `entries` as a ZIP file.
///
/// A member is deflated when that makes it smaller and stored otherwise, the
/// choice `zipfile` makes for `ZIP_DEFLATED` members. Directory entries end
/// with `/` and carry no data, like `zipfile.write` on a directory.
pub(super) fn write_zip(archive: &Path, entries: &[Entry]) -> Result<(), i64> {
    let mut file: Vec<u8> = Vec::new();
    let mut records: Vec<ZipRecord> = Vec::new();
    for entry in entries {
        let metadata = fs::metadata(&entry.path).map_err(|error| io_error(error, &entry.path))?;
        let is_dir = metadata.is_dir();
        let (mode, _, _, _) = unix_metadata(&metadata);
        let (time, date) = dos_timestamp(metadata.modified().ok());
        let mut name = zip_name(&entry.name);
        let mut data = Vec::new();
        if is_dir {
            name.push('/');
        } else {
            data = fs::read(&entry.path).map_err(|error| io_error(error, &entry.path))?;
        }
        let uncompressed_size = data.len() as u64;
        let crc = crc32(&data);
        let (payload, method) = if data.is_empty() {
            (data, ZIP_STORED)
        } else {
            let deflated = deflate_zlib(&data, ZIP_DEFLATE_WBITS)?;
            if deflated.len() < data.len() {
                (deflated, ZIP_DEFLATED)
            } else {
                (data, ZIP_STORED)
            }
        };
        let name_bytes = name.into_bytes();
        let name_len = u16::try_from(name_bytes.len()).map_err(|_| archive_too_large("a name"))?;
        // A non-ASCII name is declared UTF-8 (general-purpose bit 11).
        let flags = if name_bytes.is_ascii() { 0 } else { 0x0800 };
        let external_attr = if is_dir {
            ((S_IFDIR | mode) << 16) | 0x10
        } else {
            (S_IFREG | mode) << 16
        };
        let offset = file.len() as u64;
        let compressed_size = zip_field(payload.len() as u64)?;
        let uncompressed_size = zip_field(uncompressed_size)?;
        push_u32(&mut file, 0x0403_4b50);
        push_u16(&mut file, 20);
        push_u16(&mut file, flags);
        push_u16(&mut file, method);
        push_u16(&mut file, time);
        push_u16(&mut file, date);
        push_u32(&mut file, crc);
        push_u32(&mut file, compressed_size);
        push_u32(&mut file, uncompressed_size);
        push_u16(&mut file, name_len);
        push_u16(&mut file, 0);
        file.extend_from_slice(&name_bytes);
        file.extend_from_slice(&payload);
        records.push(ZipRecord {
            name: name_bytes,
            flags,
            method,
            time,
            date,
            crc,
            compressed_size,
            uncompressed_size,
            external_attr,
            offset,
        });
    }
    let central_offset = file.len() as u64;
    for record in &records {
        let offset = zip_field(record.offset)?;
        let length = u16::try_from(record.name.len()).map_err(|_| archive_too_large("a name"))?;
        push_u32(&mut file, 0x0201_4b50);
        // Version made by: Unix (3), so the external attributes carry the mode.
        push_u16(&mut file, 20 | (3 << 8));
        push_u16(&mut file, 20);
        push_u16(&mut file, record.flags);
        push_u16(&mut file, record.method);
        push_u16(&mut file, record.time);
        push_u16(&mut file, record.date);
        push_u32(&mut file, record.crc);
        push_u32(&mut file, record.compressed_size);
        push_u32(&mut file, record.uncompressed_size);
        push_u16(&mut file, length);
        push_u16(&mut file, 0);
        push_u16(&mut file, 0);
        push_u16(&mut file, 0);
        push_u16(&mut file, 0);
        push_u32(&mut file, record.external_attr);
        push_u32(&mut file, offset);
        file.extend_from_slice(&record.name);
    }
    let central_size = zip_field(file.len() as u64 - central_offset)?;
    let count = u16::try_from(records.len()).map_err(|_| archive_too_large("a member count"))?;
    push_u32(&mut file, 0x0605_4b50);
    push_u16(&mut file, 0);
    push_u16(&mut file, 0);
    push_u16(&mut file, count);
    push_u16(&mut file, count);
    push_u32(&mut file, central_size);
    push_u32(&mut file, zip_field(central_offset)?);
    push_u16(&mut file, 0);
    write_archive(archive, &file)
}

/// Creates `archive` holding `entries` as a (possibly compressed) tar file.
pub(super) fn write_tar(
    archive: &Path,
    entries: &[Entry],
    compression: Compression,
    ownership: &Ownership,
) -> Result<(), i64> {
    let mut tar = Vec::new();
    for entry in entries {
        append_tar_entry(&mut tar, entry, ownership)?;
    }
    // `tarfile` terminates the archive with two zero blocks.
    tar.resize(tar.len() + 2 * TAR_BLOCK, 0);
    let bytes = match compression {
        Compression::None => tar,
        Compression::Gzip => deflate_zlib(&tar, GZIP_WBITS)?,
        Compression::Bzip2 => codec_compress("_bz2", "BZ2Compressor", &tar)?,
        Compression::Xz => codec_compress("_lzma", "LZMACompressor", &tar)?,
    };
    write_archive(archive, &bytes)
}

/// Writes the finished archive, creating its parent directory first the way
/// CPython's archive functions do before they open the output file.
fn write_archive(archive: &Path, bytes: &[u8]) -> Result<(), i64> {
    if let Some(parent) = archive.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|error| io_error(error, parent))?;
        }
    }
    fs::write(archive, bytes).map_err(|error| io_error(error, archive))
}

// tar

/// One `ustar` header: `name`/`prefix` already split to fit the fixed fields.
struct TarHeader<'a> {
    name: &'a str,
    prefix: &'a str,
    mode: u32,
    uid: u32,
    gid: u32,
    size: u64,
    mtime: i64,
    typeflag: u8,
    linkname: &'a str,
    uname: &'a str,
    gname: &'a str,
}

/// Appends one member (header, optional PAX record, payload) to `out`.
///
/// The payload is read before the header is written so the recorded size is
/// the number of bytes that follow it even if the file changes underneath.
fn append_tar_entry(out: &mut Vec<u8>, entry: &Entry, ownership: &Ownership) -> Result<(), i64> {
    let metadata =
        fs::symlink_metadata(&entry.path).map_err(|error| io_error(error, &entry.path))?;
    let (mode, uid, gid, mtime) = unix_metadata(&metadata);
    let is_dir = metadata.is_dir();
    let is_link = metadata.file_type().is_symlink();
    let typeflag = if is_dir {
        b'5'
    } else if is_link {
        b'2'
    } else {
        b'0'
    };
    let payload = if typeflag == b'0' {
        fs::read(&entry.path).map_err(|error| io_error(error, &entry.path))?
    } else {
        Vec::new()
    };
    let linkname = if is_link {
        fs::read_link(&entry.path)
            .map(|target| target.to_string_lossy().into_owned())
            .unwrap_or_default()
    } else {
        String::new()
    };
    // A directory stores its name with the trailing `/` `tarfile` writes.
    let name = if is_dir && !entry.name.ends_with('/') {
        format!("{}/", entry.name)
    } else {
        entry.name.clone()
    };
    // `ustar` cannot carry a name longer than 100 bytes or a prefix longer
    // than 155; a PAX extended header records the full spelling instead.
    let mut records = String::new();
    let (header_name, header_prefix) = match split_ustar_name(&name) {
        Some((prefix, tail)) => (tail.to_string(), prefix.to_string()),
        None => {
            records.push_str(&pax_record("path", &name));
            (truncate_field(&name, TAR_NAME_LEN), String::new())
        }
    };
    if linkname.len() > TAR_NAME_LEN {
        records.push_str(&pax_record("linkpath", &linkname));
    }
    if !records.is_empty() {
        out.extend_from_slice(&tar_header(&TarHeader {
            name: "././@PaxHeader",
            prefix: "",
            mode: 0o644,
            uid: 0,
            gid: 0,
            size: records.len() as u64,
            mtime: 0,
            typeflag: b'x',
            linkname: "",
            uname: "",
            gname: "",
        }));
        out.extend_from_slice(records.as_bytes());
        tar_align(out);
    }
    let header_linkname = truncate_field(&linkname, TAR_NAME_LEN);
    out.extend_from_slice(&tar_header(&TarHeader {
        name: header_name.as_str(),
        prefix: header_prefix.as_str(),
        mode,
        uid: ownership.uid.unwrap_or(uid),
        gid: ownership.gid.unwrap_or(gid),
        size: payload.len() as u64,
        mtime,
        typeflag,
        linkname: header_linkname.as_str(),
        uname: ownership.uname.as_deref().unwrap_or(""),
        gname: ownership.gname.as_deref().unwrap_or(""),
    }));
    out.extend_from_slice(&payload);
    tar_align(out);
    Ok(())
}

/// Pads `out` to the next 512-byte block boundary.
fn tar_align(out: &mut Vec<u8>) {
    let remainder = out.len() % TAR_BLOCK;
    if remainder != 0 {
        out.resize(out.len() + (TAR_BLOCK - remainder), 0);
    }
}

/// Splits an archive name into the `ustar` `prefix`/`name` pair: the split
/// happens at a `/` with a head of at most 155 bytes and a tail of at most
/// 100. `None` means the name does not fit and needs a PAX record.
fn split_ustar_name(name: &str) -> Option<(&str, &str)> {
    if name.len() <= TAR_NAME_LEN {
        return Some(("", name));
    }
    let bytes = name.as_bytes();
    let mut split = None;
    for index in 0..bytes.len() {
        if bytes[index] == b'/' && index <= TAR_PREFIX_LEN && bytes.len() - index - 1 <= TAR_NAME_LEN
        {
            split = Some(index);
        }
    }
    let index = split?;
    let (prefix, tail) = name.split_at(index);
    Some((prefix, &tail[1..]))
}

/// Truncates `text` to at most `limit` bytes on a `char` boundary.
fn truncate_field(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

/// One PAX extended record: `"<len> <key>=<value>\n"`, where `len` counts the
/// whole record including its own digits.
fn pax_record(key: &str, value: &str) -> String {
    let body = format!(" {key}={value}\n");
    let mut length = body.len() + 1;
    loop {
        let record = format!("{length}{body}");
        if record.len() == length {
            return record;
        }
        length = record.len();
    }
}

/// Renders one 512-byte `ustar` header block.
fn tar_header(header: &TarHeader<'_>) -> Vec<u8> {
    let mut block = vec![0u8; TAR_BLOCK];
    copy_field(&mut block[..TAR_NAME_LEN], header.name);
    write_octal(&mut block[100..108], u64::from(header.mode));
    write_octal(&mut block[108..116], u64::from(header.uid));
    write_octal(&mut block[116..124], u64::from(header.gid));
    write_octal(&mut block[124..136], header.size);
    write_octal(&mut block[136..148], u64::try_from(header.mtime).unwrap_or(0));
    // The checksum is taken with its own field filled with spaces.
    block[148..156].fill(b' ');
    block[156] = header.typeflag;
    copy_field(&mut block[157..257], header.linkname);
    block[257..263].copy_from_slice(b"ustar\0");
    block[263..265].copy_from_slice(b"00");
    copy_field(&mut block[265..297], header.uname);
    copy_field(&mut block[297..329], header.gname);
    write_octal(&mut block[329..337], 0);
    write_octal(&mut block[337..345], 0);
    copy_field(&mut block[345..500], header.prefix);
    let checksum: u32 = block.iter().map(|byte| u32::from(*byte)).sum();
    write_checksum(&mut block[148..156], checksum);
    block
}

/// Copies `text` into a NUL-padded header field.
fn copy_field(field: &mut [u8], text: &str) {
    let bytes = text.as_bytes();
    let take = bytes.len().min(field.len());
    field[..take].copy_from_slice(&bytes[..take]);
}

/// Writes a zero-padded octal number into a header field, leaving the last
/// byte as the NUL terminator.
fn write_octal(field: &mut [u8], number: u64) {
    let width = field.len().saturating_sub(1);
    let text = format!("{number:0>width$o}");
    let bytes = text.as_bytes();
    let start = bytes.len().saturating_sub(width);
    field[..width].copy_from_slice(&bytes[start..]);
    field[width] = 0;
}

/// Writes the `chksum` field: six octal digits, a NUL and a space.
fn write_checksum(field: &mut [u8], checksum: u32) {
    let text = format!("{checksum:06o}");
    let bytes = text.as_bytes();
    let take = bytes.len().min(6);
    field[..take].copy_from_slice(&bytes[..take]);
    field[6] = 0;
    field[7] = b' ';
}

// zip

/// One central-directory record of the ZIP file being written.
struct ZipRecord {
    name: Vec<u8>,
    flags: u16,
    method: u16,
    time: u16,
    date: u16,
    crc: u32,
    compressed_size: u32,
    uncompressed_size: u32,
    external_attr: u32,
    offset: u64,
}

/// The ZIP `store`/`deflate` compression methods.
const ZIP_STORED: u16 = 0;
const ZIP_DEFLATED: u16 = 8;

/// Converts a size or offset to the 32 bits a ZIP field holds.
fn zip_field(number: u64) -> Result<u32, i64> {
    u32::try_from(number).map_err(|_| archive_too_large("an archive"))
}

/// The error a ZIP field cannot express: the format's 32-bit offsets and
/// 16-bit lengths have no ZIP64 fallback here.
fn archive_too_large(what: &str) -> i64 {
    exc::raise_with_message(
        exc::RUNTIME_ERROR,
        &format!("shutil.make_archive: {what} exceeds the ZIP format limit"),
    )
}

/// The name `zipfile` stores: `normpath`-ed with the leading `./` and `/`
/// separators removed, so `base_dir="."` yields `dist/...` and not
/// `./dist/...`.
pub(super) fn zip_name(name: &str) -> String {
    let parts: Vec<&str> = name
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    parts.join("/")
}

fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

/// CRC-32 (the ZIP and gzip polynomial), computed bitwise: archive members
/// are small, and this keeps a table out of the runtime.
fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

/// The MS-DOS `(time, date)` pair a ZIP entry stores for `modified`.
///
/// The DOS fields hold two-second resolution in local time; the runtime has no
/// time-zone database, so the timestamp is encoded in UTC.
fn dos_timestamp(modified: Option<SystemTime>) -> (u16, u16) {
    let seconds = modified
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0);
    let days = seconds.div_euclid(86_400);
    let rest = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = rest / 3_600;
    let minute = (rest % 3_600) / 60;
    let second = rest % 60;
    let date = (((year - 1980).clamp(0, 127) as u16) << 9) | ((month as u16) << 5) | day as u16;
    let time =
        (((hour as u16) & 0x1f) << 11) | (((minute as u16) & 0x3f) << 5) | ((second / 2) as u16);
    (time, date)
}

/// `(year, month, day)` of a day count since 1970-01-01 (Howard Hinnant's
/// `civil_from_days`, the calendar arithmetic timestamp libraries share).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = (if shifted >= 0 {
        shifted
    } else {
        shifted - 146_096
    }) / 146_097;
    let day_of_era = shifted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_position = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_position + 2) / 5 + 1) as u32;
    let month = if month_position < 10 {
        month_position + 3
    } else {
        month_position - 9
    };
    let month = month as u32;
    let year = if month <= 2 { year + 1 } else { year };
    (year, month, day)
}

// metadata

/// The `ustar`/ZIP block and header sizes.
const TAR_BLOCK: usize = 512;
const TAR_NAME_LEN: usize = 100;
const TAR_PREFIX_LEN: usize = 155;

/// Permission bits, owner ids and modification time of one member.
#[cfg(unix)]
fn unix_metadata(metadata: &fs::Metadata) -> (u32, u32, u32, i64) {
    use std::os::unix::fs::MetadataExt;
    (
        metadata.mode() & 0o7777,
        metadata.uid(),
        metadata.gid(),
        metadata.mtime(),
    )
}

/// Non-Unix metadata: a plain file mode, no ownership and no timestamp.
#[cfg(not(unix))]
fn unix_metadata(_metadata: &fs::Metadata) -> (u32, u32, u32, i64) {
    (0o644, 0, 0, 0)
}

/// The `S_IFDIR`/`S_IFREG` bits a ZIP external attribute records.
const S_IFDIR: u32 = 0o040000;
const S_IFREG: u32 = 0o100000;

// compression

/// Raw-deflate window (`-15`) for a ZIP member, and the gzip wrapper (`31`)
/// for `.tar.gz`.
const ZIP_DEFLATE_WBITS: i64 = -15;
const GZIP_WBITS: i64 = 31;

/// Compresses `data` through the native `zlib` module: `zlib.compress` is the
/// real `libz` `deflateInit2` stream, and `wbits` selects raw deflate or the
/// gzip wrapper.
fn deflate_zlib(data: &[u8], wbits: i64) -> Result<Vec<u8>, i64> {
    let input = value::bytes_from_slice(data);
    let roots = crate::heap::root_values(&[input]);
    let level = value::encode_int(-1).unwrap_or(NONE);
    let window = value::encode_int(wbits).unwrap_or(NONE);
    let result = crate::modules::zlib_mod::call("compress", &[input, level, window]);
    let output = if exc::pending() {
        None
    } else {
        value::as_bytes(result).map(<[u8]>::to_vec)
    };
    crate::heap::release_roots(roots);
    match output {
        Some(bytes) => Ok(bytes),
        None if exc::pending() => Err(NONE),
        None => Err(exc::raise_with_message(
            exc::RUNTIME_ERROR,
            "shutil.make_archive: zlib produced no output",
        )),
    }
}

/// Compresses `data` with one of the native `bz2`/`lzma` codecs: the module's
/// compressor class plus its `compress`/`flush` methods, which stream into the
/// same `libbz2`/`liblzma` encoders the Python-level modules expose.
fn codec_compress(module: &str, class: &str, data: &[u8]) -> Result<Vec<u8>, i64> {
    let compressor = crate::modules::compression_native::call(module, class, &[]);
    if exc::pending() {
        return Err(compressor);
    }
    // The instance and everything `compress`/`flush` return stay reachable
    // through the roots stack while the codec allocates.
    let roots = crate::heap::root_values(&[compressor]);
    let result = codec_compress_into(compressor, data);
    crate::heap::release_roots(roots);
    result
}

/// Runs `compress`/`flush` on one codec instance, collecting the encoded
/// bytes.
fn codec_compress_into(compressor: i64, data: &[u8]) -> Result<Vec<u8>, i64> {
    let mut output = Vec::new();
    let chunk = compress_with(compressor, data)?;
    if let Some(bytes) = value::as_bytes(chunk) {
        output.extend_from_slice(bytes);
    }
    // `flush()` emits the final block and closes the stream.
    let flushed = crate::methods::call(compressor, b"flush".as_ptr(), 5, 0, std::ptr::null());
    if exc::pending() {
        return Err(flushed);
    }
    if let Some(bytes) = value::as_bytes(flushed) {
        output.extend_from_slice(bytes);
    }
    Ok(output)
}

/// Feeds one buffer to a codec instance's `compress(data)` method.
fn compress_with(compressor: i64, data: &[u8]) -> Result<i64, i64> {
    let input = value::bytes_from_slice(data);
    let roots = crate::heap::root_values(&[input]);
    let result = crate::methods::call(compressor, b"compress".as_ptr(), 8, 1, [input].as_ptr());
    crate::heap::release_roots(roots);
    if exc::pending() {
        return Err(result);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pax_records_count_their_own_length() {
        let record = pax_record("path", "x");
        assert_eq!(record, "9 path=x\n");
        assert_eq!(record.len(), 9);
    }

    #[test]
    fn ustar_names_split_at_a_separator() {
        assert_eq!(split_ustar_name("short"), Some(("", "short")));
        let long = format!("{}/{}", "a".repeat(120), "b".repeat(60));
        let (prefix, tail) = split_ustar_name(&long).expect("splits at the separator");
        assert_eq!((prefix.len(), tail.len()), (120, 60));
        assert_eq!(split_ustar_name(&"a".repeat(120)), None);
    }

    #[test]
    fn tar_headers_carry_a_valid_checksum() {
        let block = tar_header(&TarHeader {
            name: "dist/file",
            prefix: "",
            mode: 0o644,
            uid: 0,
            gid: 0,
            size: 3,
            mtime: 0,
            typeflag: b'0',
            linkname: "",
            uname: "",
            gname: "",
        });
        let stored =
            u32::from_str_radix(std::str::from_utf8(&block[148..154]).expect("octal"), 8)
                .expect("checksum");
        let mut unsigned = block.clone();
        unsigned[148..156].fill(b' ');
        let expected: u32 = unsigned.iter().map(|byte| u32::from(*byte)).sum();
        assert_eq!(stored, expected);
        assert_eq!(&block[257..263], b"ustar\0");
    }

    #[test]
    fn zip_crc32_matches_the_reference_value() {
        // `zlib.crc32(b"123456789")`.
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }

    #[test]
    fn dos_timestamps_use_the_ms_dos_encoding() {
        let (time, date) = dos_timestamp(Some(UNIX_EPOCH));
        assert_eq!((time, date), (0, (1 << 5) | 1));
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_000), (2022, 1, 8));
    }

    #[test]
    fn zip_names_drop_the_leading_current_directory() {
        assert_eq!(zip_name("./dist/file1"), "dist/file1");
        assert_eq!(zip_name("dist"), "dist");
        assert_eq!(zip_name("./dist"), "dist");
    }
}
