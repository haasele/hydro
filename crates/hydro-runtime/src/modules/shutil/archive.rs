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
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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

// unpacking

/// Decompresses `data` through the native `zlib` module.
///
/// `wbits` selects the wrapper: `31` is the gzip container `.tar.gz` uses and
/// `-15` the raw deflate stream a ZIP member carries.
fn inflate_zlib(data: &[u8], wbits: i64) -> Result<Vec<u8>, i64> {
    let input = value::bytes_from_slice(data);
    let roots = crate::heap::root_values(&[input]);
    let window = value::encode_int(wbits).unwrap_or(NONE);
    let result = crate::modules::zlib_mod::call("decompress", &[input, window]);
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
            "shutil.unpack_archive: zlib produced no output",
        )),
    }
}

/// Decompresses `data` with one of the native `bz2`/`lzma` codec classes.
fn codec_decompress(module: &str, class: &str, data: &[u8]) -> Result<Vec<u8>, i64> {
    let decompressor = crate::modules::compression_native::call(module, class, &[]);
    if exc::pending() {
        return Err(decompressor);
    }
    let roots = crate::heap::root_values(&[decompressor]);
    let result = codec_decompress_into(decompressor, data);
    crate::heap::release_roots(roots);
    result
}

/// Feeds the whole stream to a decompressor instance's `decompress(data)`.
///
/// The default `max_length=-1` makes the codec return every byte it can
/// produce, which is a one-shot decompression of the member payload.
fn codec_decompress_into(decompressor: i64, data: &[u8]) -> Result<Vec<u8>, i64> {
    let input = value::bytes_from_slice(data);
    let roots = crate::heap::root_values(&[input]);
    let result = crate::methods::call(
        decompressor,
        b"decompress".as_ptr(),
        10,
        1,
        [input].as_ptr(),
    );
    let output = if exc::pending() {
        None
    } else {
        value::as_bytes(result).map(<[u8]>::to_vec)
    };
    crate::heap::release_roots(roots);
    match output {
        Some(bytes) => Ok(bytes),
        None => Err(result),
    }
}

/// Creates `path` as a directory, including its parents.
fn write_directory(path: &Path) -> Result<(), i64> {
    fs::create_dir_all(path).map_err(|error| io_error(error, path))
}

/// Writes `data` to `path`, creating its parents first the way
/// `zipfile._extract_member` and `tarfile.extract` do.
fn write_member_file(path: &Path, data: &[u8]) -> Result<(), i64> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|error| io_error(error, parent))?;
        }
    }
    fs::write(path, data).map_err(|error| io_error(error, path))
}

// unpacking: zip

/// One central-directory record of a ZIP file being read.
struct ZipMember {
    /// The stored name, with `/` separators.
    name: String,
    /// The compression method (`0` stored, `8` deflate).
    method: u16,
    /// The compressed payload length.
    compressed_size: usize,
    /// The offset of the member's local header.
    header_offset: usize,
    /// Whether the record describes a directory.
    is_dir: bool,
}

/// Why a byte string cannot be read as a ZIP archive.
enum ZipReadError {
    /// The bytes are not a ZIP file (`zipfile.is_zipfile` answers `False`).
    NotZip,
    /// The archive is damaged: a member the directory describes is missing or
    /// its payload does not decompress.
    Corrupt(String),
    /// The archive uses a feature this reader does not implement.
    Unsupported(String),
}

/// Extracts the ZIP file at `archive` into `extract_dir`.
///
/// This is `zipfile.ZipFile.extractall` with `_ignore_invalid_names = True`,
/// the flag `shutil._unpack_zipfile` sets: a member whose name is absolute, has
/// a `..` component or is empty after sanitising is skipped instead of being
/// written, so an archive cannot plant files outside `extract_dir`. `stored`
/// and `deflate` members are supported, which is everything `make_archive`
/// writes and everything `zipfile` produces by default.
pub(super) fn unpack_zip(archive: &Path, extract_dir: &Path) -> Result<(), i64> {
    // `zipfile.is_zipfile` answers `False` for a file it cannot read either, so
    // an unreadable archive is a read error and not the `open` failure the tar
    // branch reports.
    let bytes = match fs::read(archive) {
        Ok(bytes) => bytes,
        Err(_) => {
            return Err(super::read_error(&format!(
                "{} is not a zip file",
                archive.to_string_lossy()
            )))
        }
    };
    let members = zip_members(&bytes).map_err(|problem| zip_problem(archive, problem))?;
    for member in members {
        let Some(target) = zip_member_path(extract_dir, &member.name, member.is_dir) else {
            continue;
        };
        if member.is_dir {
            write_directory(&target)?;
            continue;
        }
        let payload =
            zip_payload(&bytes, &member).map_err(|problem| zip_problem(archive, problem))?;
        write_member_file(&target, &payload)?;
    }
    Ok(())
}

/// Raises the exception `zipfile` raises for `problem`.
fn zip_problem(archive: &Path, problem: ZipReadError) -> i64 {
    match problem {
        // `shutil._unpack_zipfile` reports a file `zipfile.is_zipfile` rejects
        // as a `ReadError`.
        ZipReadError::NotZip => super::read_error(&format!(
            "{} is not a zip file",
            archive.to_string_lossy()
        )),
        // `zipfile` reports a damaged member through `BadZipFile`; the runtime
        // has no `zipfile` module, so the archive reader's own error carries
        // the detail.
        ZipReadError::Corrupt(detail) => {
            super::read_error(&format!("{}: {detail}", archive.to_string_lossy()))
        }
        // `zipfile` reports an implementation gap as `NotImplementedError`.
        ZipReadError::Unsupported(detail) => exc::raise_with_message(
            exc::NOT_IMPLEMENTED_ERROR,
            &format!("shutil.unpack_archive: {detail} is not supported"),
        ),
    }
}

/// The destination of a ZIP member, or `None` when the member must be skipped.
///
/// `zipfile._extract_member` interprets the name as a relative path and, with
/// `_ignore_invalid_names` set, drops a member whose name has a drive/root or a
/// `..` component. Empty and `.` components are dropped for the remaining
/// names, and a directory keeps an empty name (it names the destination
/// itself).
fn zip_member_path(extract_dir: &Path, name: &str, is_dir: bool) -> Option<PathBuf> {
    if name.starts_with('/') {
        return None;
    }
    let mut target = extract_dir.to_path_buf();
    let mut parts = 0usize;
    for part in name.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            other => {
                target.push(other);
                parts += 1;
            }
        }
    }
    if parts == 0 && !is_dir {
        return None;
    }
    Some(target)
}

/// Parses the central directory of a ZIP file.
///
/// The end-of-central-directory record locates the directory; every record then
/// supplies the member's name, method, sizes and local-header offset. ZIP64
/// archives (whose counts and offsets overflow the 32-bit fields) are reported
/// as unsupported rather than mis-read.
fn zip_members(bytes: &[u8]) -> Result<Vec<ZipMember>, ZipReadError> {
    let end = find_end_of_directory(bytes).ok_or(ZipReadError::NotZip)?;
    let count = read_u16(bytes, end + 10).ok_or(ZipReadError::NotZip)?;
    let directory_offset = read_u32(bytes, end + 16).ok_or(ZipReadError::NotZip)?;
    if count == u16::MAX || directory_offset == u32::MAX {
        return Err(ZipReadError::Unsupported(
            "a ZIP64 archive".to_string(),
        ));
    }
    let mut members = Vec::with_capacity(usize::from(count));
    let mut offset = usize::try_from(directory_offset).map_err(|_| ZipReadError::NotZip)?;
    for _ in 0..count {
        if bytes.get(offset..offset.saturating_add(4)) != Some(ZIP_CENTRAL_HEADER.as_slice()) {
            return Err(ZipReadError::NotZip);
        }
        let method = read_u16(bytes, offset + 10).ok_or(ZipReadError::NotZip)?;
        let compressed_size = read_u32(bytes, offset + 20).ok_or(ZipReadError::NotZip)?;
        let name_len = usize::from(read_u16(bytes, offset + 28).ok_or(ZipReadError::NotZip)?);
        let extra_len = usize::from(read_u16(bytes, offset + 30).ok_or(ZipReadError::NotZip)?);
        let comment_len = usize::from(read_u16(bytes, offset + 32).ok_or(ZipReadError::NotZip)?);
        let external = read_u32(bytes, offset + 38).ok_or(ZipReadError::NotZip)?;
        let header_offset = read_u32(bytes, offset + 42).ok_or(ZipReadError::NotZip)?;
        let name_start = offset.saturating_add(46);
        let name_bytes = bytes
            .get(name_start..name_start.saturating_add(name_len))
            .ok_or(ZipReadError::NotZip)?;
        let name = String::from_utf8_lossy(name_bytes).into_owned();
        members.push(ZipMember {
            // A directory entry ends with `/`, carries the MS-DOS directory
            // attribute or a Unix `S_IFDIR` mode in its external attributes.
            is_dir: name.ends_with('/')
                || (external & 0x10) != 0
                || ((external >> 16) & 0o170000) == S_IFDIR,
            compressed_size: usize::try_from(compressed_size)
                .map_err(|_| ZipReadError::NotZip)?,
            header_offset: usize::try_from(header_offset).map_err(|_| ZipReadError::NotZip)?,
            method,
            name,
        });
        offset = name_start
            .saturating_add(name_len)
            .saturating_add(extra_len)
            .saturating_add(comment_len);
    }
    Ok(members)
}

/// The offset of the end-of-central-directory record, searched the way
/// `zipfile` searches it: backwards from the end, within the reach its 16-bit
/// comment length allows.
fn find_end_of_directory(bytes: &[u8]) -> Option<usize> {
    const RECORD: usize = 22;
    if bytes.len() < RECORD {
        return None;
    }
    let start = bytes.len().saturating_sub(RECORD + usize::from(u16::MAX));
    (start..=bytes.len() - RECORD)
        .rev()
        .find(|offset| bytes.get(*offset..*offset + 4) == Some(ZIP_END_OF_DIRECTORY.as_slice()))
}

/// Reads one member's payload, decompressing a deflated member.
fn zip_payload(bytes: &[u8], member: &ZipMember) -> Result<Vec<u8>, ZipReadError> {
    let header = member.header_offset;
    if bytes.get(header..header.saturating_add(4)) != Some(ZIP_LOCAL_HEADER.as_slice()) {
        return Err(ZipReadError::NotZip);
    }
    let name_len = usize::from(read_u16(bytes, header + 26).ok_or(ZipReadError::NotZip)?);
    let extra_len = usize::from(read_u16(bytes, header + 28).ok_or(ZipReadError::NotZip)?);
    let start = header
        .saturating_add(30)
        .saturating_add(name_len)
        .saturating_add(extra_len);
    let payload = bytes
        .get(start..start.saturating_add(member.compressed_size))
        .ok_or(ZipReadError::NotZip)?;
    match member.method {
        ZIP_STORED => Ok(payload.to_vec()),
        ZIP_DEFLATED => match inflate_zlib(payload, ZIP_DEFLATE_WBITS) {
            Ok(plain) => Ok(plain),
            Err(_) => {
                // A deflate stream `zlib` rejects is damaged data, not a
                // container `zipfile` would refuse to open.
                if exc::pending() {
                    exc::clear();
                }
                Err(ZipReadError::Corrupt(format!(
                    "bad compressed data in member '{}'",
                    member.name
                )))
            }
        },
        other => Err(ZipReadError::Unsupported(format!(
            "compression type {other}"
        ))),
    }
}

/// The ZIP signatures the reader matches.
const ZIP_LOCAL_HEADER: [u8; 4] = [0x50, 0x4b, 0x03, 0x04];
const ZIP_CENTRAL_HEADER: [u8; 4] = [0x50, 0x4b, 0x01, 0x02];
const ZIP_END_OF_DIRECTORY: [u8; 4] = [0x50, 0x4b, 0x05, 0x06];

/// Reads a little-endian 16-bit field.
fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let field = bytes.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_le_bytes([field[0], field[1]]))
}

/// Reads a little-endian 32-bit field.
fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let field = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_le_bytes([field[0], field[1], field[2], field[3]]))
}

// unpacking: tar

/// One tar member header.
struct TarMember {
    /// The archive name (after `prefix` and any PAX/GNU override).
    name: String,
    /// The link target of a symbolic or hard link member.
    linkname: String,
    /// The permission bits stored in the header.
    mode: u32,
    /// The payload length.
    size: u64,
    /// The modification time in seconds since the epoch.
    mtime: u64,
    /// The member type (`'0'`/`'\0'` file, `'5'` directory, `'2'` symlink,
    /// `'1'` hard link, ...).
    typeflag: u8,
}

/// The attribute overrides an extended header applies to the member that
/// follows it: PAX records (`x`) and GNU long names (`L`/`K`).
#[derive(Default)]
struct TarOverrides {
    path: Option<String>,
    linkpath: Option<String>,
    size: Option<u64>,
}

/// Extracts the tar file at `archive` into `extract_dir`.
///
/// The container is sniffed from the stream the way `tarfile.open(filename)`
/// does, so the same reader serves `tar`, `gztar`, `bztar` and `xztar`. Members
/// are unpacked with the policy CPython 3.14 applies by default (the `data`
/// filter): a leading separator is stripped from a name, permission bits are
/// limited to `0o755` with owner read/write added, ownership is not applied,
/// and a member that would land outside `extract_dir` — an escaping name, an
/// absolute symbolic link, a device node or a fifo — is skipped instead of
/// being created.
pub(super) fn unpack_tar(archive: &Path, extract_dir: &Path) -> Result<(), i64> {
    let raw = fs::read(archive).map_err(|error| io_error(error, archive))?;
    // `_unpack_tarfile` reports a stream `tarfile.open` rejects as a
    // `ReadError`; a container that does not decompress is one of those.
    let not_a_tar = format!(
        "{} is not a compressed or uncompressed tar file",
        archive.to_string_lossy()
    );
    let plain = match inflate_container(&raw) {
        Ok(plain) => plain,
        Err(_) => {
            if exc::pending() {
                exc::clear();
            }
            return Err(super::read_error(&not_a_tar));
        }
    };
    let mut offset = 0usize;
    let mut overrides = TarOverrides::default();
    while let Some(header) = plain.get(offset..offset + TAR_BLOCK) {
        // Two zero blocks (or any run of them) end the archive.
        if header.iter().all(|byte| *byte == 0) {
            break;
        }
        if !tar_checksum_matches(header) {
            return Err(super::read_error(&not_a_tar));
        }
        let member = tar_member(header, &overrides);
        let data_start = offset + TAR_BLOCK;
        let size = usize::try_from(member.size).unwrap_or(usize::MAX);
        let Some(data_end) = data_start.checked_add(size) else {
            return Err(super::read_error(&not_a_tar));
        };
        let Some(data) = plain.get(data_start..data_end) else {
            // A header that promises more data than the archive holds is a
            // truncated archive.
            return Err(super::read_error(&not_a_tar));
        };
        match member.typeflag {
            // PAX extended header for the next member.
            b'x' => overrides = pax_overrides(data),
            // GNU long name / long link target.
            b'L' => overrides.path = Some(tar_text(data)),
            b'K' => overrides.linkpath = Some(tar_text(data)),
            // A global extended header applies to every following member;
            // `make_archive` never writes one, so it is read and dropped.
            b'g' => {}
            _ => {
                extract_tar_member(&member, data, extract_dir)?;
                overrides = TarOverrides::default();
            }
        }
        let remainder = data_end % TAR_BLOCK;
        offset = if remainder == 0 {
            data_end
        } else {
            data_end + (TAR_BLOCK - remainder)
        };
    }
    Ok(())
}

/// Decompresses a tar stream, sniffing the container the way `tarfile.open`
/// does.
fn inflate_container(data: &[u8]) -> Result<Vec<u8>, i64> {
    if data.starts_with(&[0x1f, 0x8b]) {
        return inflate_zlib(data, GZIP_WBITS);
    }
    if data.starts_with(b"BZh") {
        return codec_decompress("_bz2", "BZ2Decompressor", data);
    }
    if data.starts_with(&[0xfd, b'7', b'z', b'X', b'Z', 0x00]) {
        return codec_decompress("_lzma", "LZMADecompressor", data);
    }
    Ok(data.to_vec())
}

/// Extracts one member below `extract_dir`.
fn extract_tar_member(member: &TarMember, data: &[u8], extract_dir: &Path) -> Result<(), i64> {
    let Some(target) = tar_member_path(extract_dir, &member.name) else {
        return Ok(());
    };
    match member.typeflag {
        b'0' | b'\0' | b'7' => {
            write_member_file(&target, data)?;
            apply_file_mode(&target, member.mode);
            apply_mtime(&target, member.mtime);
            Ok(())
        }
        b'5' => write_directory(&target),
        b'2' => {
            let Some(link) = tar_link_target(extract_dir, &target, &member.linkname) else {
                return Ok(());
            };
            if let Some(parent) = target.parent() {
                if !parent.as_os_str().is_empty() {
                    fs::create_dir_all(parent).map_err(|error| io_error(error, parent))?;
                }
            }
            let _ = fs::remove_file(&target);
            create_symlink(&link, &target)
        }
        b'1' => {
            let Some(link) = tar_member_path(extract_dir, &member.linkname) else {
                return Ok(());
            };
            if let Some(parent) = target.parent() {
                if !parent.as_os_str().is_empty() {
                    fs::create_dir_all(parent).map_err(|error| io_error(error, parent))?;
                }
            }
            let _ = fs::remove_file(&target);
            fs::hard_link(&link, &target).map_err(|error| io_error(error, &target))
        }
        // Device nodes, fifos and any other special member are what the `data`
        // filter rejects; the runtime has no equivalent of
        // `tarfile.SpecialFileError`, so the member is skipped.
        _ => Ok(()),
    }
}

/// The destination of a tar member under the `data` filter, or `None` when the
/// member must be skipped.
///
/// A leading separator is stripped (tar itself writes absolute names for an
/// absolute source), and a name with a `..` component is skipped rather than
/// normalised: `tarfile` compares the resolved path against the destination,
/// and skipping is the policy that cannot escape it.
fn tar_member_path(extract_dir: &Path, name: &str) -> Option<PathBuf> {
    let trimmed = name.trim_start_matches(['/', std::path::MAIN_SEPARATOR]);
    let mut target = extract_dir.to_path_buf();
    for part in trimmed.split(['/', std::path::MAIN_SEPARATOR]) {
        match part {
            "" | "." => {}
            ".." => return None,
            other => target.push(other),
        }
    }
    Some(target)
}

/// The validated target of a symbolic link member, or `None` when the link must
/// be skipped: an absolute target, or one whose resolution leaves
/// `extract_dir`.
fn tar_link_target(extract_dir: &Path, target: &Path, linkname: &str) -> Option<String> {
    if Path::new(linkname).is_absolute() || linkname.starts_with('/') {
        return None;
    }
    let directory = target.parent()?;
    let inside = directory.strip_prefix(extract_dir).ok()?;
    // The link is resolved from its own directory, so climbing `..` counts
    // down from that depth and must never leave the destination.
    let mut depth = inside.components().count();
    for part in linkname.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if depth == 0 {
                    return None;
                }
                depth -= 1;
            }
            _ => depth += 1,
        }
    }
    Some(linkname.to_string())
}

/// Creates the symbolic link `path` pointing at `linkname`.
#[cfg(unix)]
fn create_symlink(linkname: &str, path: &Path) -> Result<(), i64> {
    std::os::unix::fs::symlink(linkname, path).map_err(|error| io_error(error, path))
}

/// Windows fallback: the member's type is not known here, so the link is
/// created as a file link. Linux x86_64 is the verified target; a directory
/// link member on Windows needs the directory variant.
#[cfg(windows)]
fn create_symlink(linkname: &str, path: &Path) -> Result<(), i64> {
    std::os::windows::fs::symlink_file(linkname, path).map_err(|error| io_error(error, path))
}

#[cfg(not(any(unix, windows)))]
fn create_symlink(_linkname: &str, path: &Path) -> Result<(), i64> {
    Err(exc::raise_with_message(
        exc::RUNTIME_ERROR,
        &format!(
            "shutil.unpack_archive: symlinks are not supported on this platform '{}'",
            path.to_string_lossy()
        ),
    ))
}

/// Applies the `data` filter's permission bits to an extracted file.
///
/// The filter limits a mode to `0o755`, clears the execute bits of a file the
/// owner may not execute and guarantees owner read/write access.
#[cfg(unix)]
fn apply_file_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let mut mode = mode & 0o755;
    if mode & 0o100 == 0 {
        mode &= !0o111;
    }
    mode |= 0o600;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
}

#[cfg(not(unix))]
fn apply_file_mode(_path: &Path, _mode: u32) {}

/// Restores a member's modification time, the `utime` `tarfile.extract`
/// performs.
///
/// Best effort: an unreadable destination still keeps its extracted contents,
/// which is also what the `data` filter's "ignore metadata" policy implies.
fn apply_mtime(path: &Path, mtime: u64) {
    let Some(when) = UNIX_EPOCH.checked_add(Duration::from_secs(mtime)) else {
        return;
    };
    if let Ok(file) = fs::File::open(path) {
        let _ = file.set_times(fs::FileTimes::new().set_modified(when));
    }
}

/// Reads a tar header attribute: the bytes up to the first NUL.
fn tar_text(field: &[u8]) -> String {
    let end = field
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

/// Reads a tar numeric field: zero-padded octal, or GNU's base-256 form when
/// the high bit of the first byte is set.
fn tar_number(field: &[u8]) -> u64 {
    if field.first().is_some_and(|byte| byte & 0x80 != 0) {
        let mut number: u64 = 0;
        for byte in &field[1..] {
            number = (number << 8) | u64::from(*byte);
        }
        return number;
    }
    let end = field
        .iter()
        .position(|byte| *byte == 0 || *byte == b' ')
        .unwrap_or(field.len());
    let text = String::from_utf8_lossy(&field[..end]);
    u64::from_str_radix(text.trim(), 8).unwrap_or(0)
}

/// Verifies a header's `chksum` field: the sum of the header's bytes with the
/// checksum field itself read as spaces.
fn tar_checksum_matches(header: &[u8]) -> bool {
    let stored = tar_number(&header[148..156]);
    let mut sum: u64 = 0;
    for (index, byte) in header.iter().enumerate() {
        sum += if (148..156).contains(&index) {
            u64::from(b' ')
        } else {
            u64::from(*byte)
        };
    }
    stored == sum
}

/// Reads one member header, applying the overrides of the extended header that
/// preceded it.
fn tar_member(header: &[u8], overrides: &TarOverrides) -> TarMember {
    let name = tar_text(&header[..TAR_NAME_LEN]);
    let prefix = tar_text(&header[345..500]);
    let name = match (prefix.is_empty(), overrides.path.as_deref()) {
        (_, Some(path)) => path.to_string(),
        (false, None) => format!("{prefix}/{name}"),
        (true, None) => name,
    };
    let linkname = overrides
        .linkpath
        .clone()
        .unwrap_or_else(|| tar_text(&header[157..257]));
    TarMember {
        name,
        linkname,
        mode: tar_number(&header[100..108]) as u32,
        size: overrides.size.unwrap_or_else(|| tar_number(&header[124..136])),
        mtime: tar_number(&header[136..148]),
        typeflag: header[156],
    }
}

/// Parses the records of a PAX extended header into member overrides.
///
/// A record is `<length> <key>=<value>\n`, where `<length>` counts the whole
/// record including its own digits.
fn pax_overrides(data: &[u8]) -> TarOverrides {
    let mut overrides = TarOverrides::default();
    let mut offset = 0usize;
    while offset < data.len() {
        let rest = &data[offset..];
        let Some(space) = rest.iter().position(|byte| *byte == b' ') else {
            break;
        };
        let length = std::str::from_utf8(&rest[..space])
            .ok()
            .and_then(|text| text.parse::<usize>().ok());
        let Some(length) = length.filter(|length| *length > space) else {
            break;
        };
        let Some(end) = offset.checked_add(length).filter(|end| *end <= data.len()) else {
            break;
        };
        let record = &data[offset + space + 1..end];
        let record = if record.last() == Some(&b'\n') {
            &record[..record.len() - 1]
        } else {
            record
        };
        if let Some((key, value)) = std::str::from_utf8(record)
            .ok()
            .and_then(|text| text.split_once('='))
        {
            match key {
                "path" => overrides.path = Some(value.to_string()),
                "linkpath" => overrides.linkpath = Some(value.to_string()),
                "size" => overrides.size = value.parse::<u64>().ok(),
                // `mtime`, `uid`, `gid` and the rest only refine metadata the
                // extraction does not apply.
                _ => {}
            }
        }
        offset = end;
    }
    overrides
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
