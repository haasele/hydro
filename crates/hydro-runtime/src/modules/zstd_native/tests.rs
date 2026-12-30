#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

fn bytes(data: &[u8]) -> i64 {
    value::bytes_new(data.to_vec())
}

fn text(data: &str) -> i64 {
    value::str_alloc(data.to_string())
}

fn as_int(value_arg: i64) -> i64 {
    value::as_integer(value_arg).expect("int result")
}

fn data_of(value_arg: i64) -> Vec<u8> {
    value::as_bytes(value_arg).expect("bytes result").to_vec()
}

fn clear_error() -> u32 {
    let tag = exc::pending_tag() as u32;
    exc::clear();
    tag
}

fn compressor(level: i64) -> i64 {
    let instance = call("ZstdCompressor", &[level, NONE, NONE]);
    assert!(!exc::pending(), "compressor construction raised");
    instance
}

fn decompressor() -> i64 {
    let instance = call("ZstdDecompressor", &[NONE, NONE]);
    assert!(!exc::pending(), "decompressor construction raised");
    instance
}

fn compress_frame(comp: i64, payload: &[u8]) -> Vec<u8> {
    let out = call(
        "_zstd_compress",
        &[comp, bytes(payload), int_constant(MODE_FLUSH_FRAME as i64)],
    );
    assert!(!exc::pending(), "compress raised");
    data_of(out)
}

fn decompress_all(dec: i64, frame: &[u8]) -> Vec<u8> {
    let out = call("_zstd_decompress", &[dec, bytes(frame), int_constant(-1)]);
    assert!(!exc::pending(), "decompress raised");
    data_of(out)
}

fn trained_dictionary() -> Vec<u8> {
    let samples: Vec<Vec<u8>> = (0..120)
        .map(|index| format!("hello world sample number {index}").into_bytes())
        .collect();
    let concatenated: Vec<u8> = samples.iter().flatten().copied().collect();
    let sizes: Vec<i64> = samples.iter().map(|sample| sample.len() as i64).collect();
    let sizes_tuple = value::tuple_new(sizes.iter().copied().map(int_constant).collect());
    let result = call(
        "train_dict",
        &[bytes(&concatenated), sizes_tuple, int_constant(256)],
    );
    assert!(!exc::pending(), "train_dict raised");
    data_of(result)
}

#[test]
fn constants_match_libzstd() {
    assert_eq!(as_int(constant("ZSTD_CLEVEL_DEFAULT")), 3);
    assert_eq!(as_int(constant("ZSTD_c_compressionLevel")), 100);
    assert_eq!(as_int(constant("ZSTD_c_windowLog")), 101);
    assert_eq!(as_int(constant("ZSTD_c_strategy")), 107);
    assert_eq!(as_int(constant("ZSTD_c_enableLongDistanceMatching")), 160);
    assert_eq!(as_int(constant("ZSTD_c_contentSizeFlag")), 200);
    assert_eq!(as_int(constant("ZSTD_c_checksumFlag")), 201);
    assert_eq!(as_int(constant("ZSTD_c_nbWorkers")), 400);
    assert_eq!(as_int(constant("ZSTD_c_overlapLog")), 402);
    assert_eq!(as_int(constant("ZSTD_d_windowLogMax")), 100);
    assert_eq!(as_int(constant("ZSTD_fast")), 1);
    assert_eq!(as_int(constant("ZSTD_btultra2")), 9);
    assert_eq!(as_int(constant("ZSTD_DStreamOutSize")), 131_072);
    let version = value::as_str(constant("zstd_version")).unwrap();
    assert!(
        version.starts_with(|c: char| c.is_ascii_digit()),
        "{version}"
    );
    let number = as_int(constant("zstd_version_number"));
    assert_eq!(
        format!(
            "{}.{}.{}",
            number / 10_000,
            (number / 100) % 100,
            number % 100
        ),
        version
    );
}

#[test]
fn one_shot_frame_round_trip() {
    exc::init();
    // `ZSTD_compress` itself is exercised through the streaming class;
    // both paths produce frames this module then decodes.
    let comp = compressor(NONE);
    let mut payload = Vec::new();
    for index in 0..20_000u32 {
        payload.extend_from_slice(format!("record {index}: {}\n", index * 7).as_bytes());
    }
    let frame = compress_frame(comp, &payload);
    assert!(frame.len() < payload.len(), "frame should compress text");

    assert_eq!(
        as_int(call("get_frame_size", &[bytes(&frame)])),
        frame.len() as i64
    );
    let info = call("get_frame_info", &[bytes(&frame)]);
    let (size, dict_id) = (
        value::as_tuple(info).unwrap()[0],
        value::as_tuple(info).unwrap()[1],
    );
    assert_eq!(as_int(size), payload.len() as i64);
    assert_eq!(as_int(dict_id), 0);

    let dec = decompressor();
    assert_eq!(&decompress_all(dec, &frame)[..], &payload[..]);
    assert!(value::truthy(value::instance_attr(dec, "eof").unwrap()));
    assert!(!value::truthy(
        value::instance_attr(dec, "needs_input").unwrap()
    ));
    assert_eq!(
        data_of(value::instance_attr(dec, "unused_data").unwrap()).len(),
        0
    );
}

#[test]
fn streaming_modes_and_max_length() {
    exc::init();
    let comp = compressor(NONE);
    // CONTINUE keeps data buffered, FLUSH_BLOCK emits a decodable block,
    // FLUSH_FRAME ends the frame.
    let first = call(
        "_zstd_compress",
        &[comp, bytes(b"alpha"), int_constant(MODE_CONTINUE as i64)],
    );
    assert!(!exc::pending());
    let second = call(
        "_zstd_compress",
        &[comp, bytes(b"beta"), int_constant(MODE_FLUSH_BLOCK as i64)],
    );
    assert!(!exc::pending());
    let tail = call(
        "_zstd_flush",
        &[comp, int_constant(MODE_FLUSH_FRAME as i64)],
    );
    assert!(!exc::pending());
    assert_eq!(
        as_int(value::instance_attr(comp, "last_mode").unwrap()),
        MODE_FLUSH_FRAME as i64
    );
    let mut frame = data_of(first);
    frame.extend_from_slice(&data_of(second));
    frame.extend_from_slice(&data_of(tail));

    let dec = decompressor();
    let out = call("_zstd_decompress", &[dec, bytes(&frame), int_constant(4)]);
    assert!(!exc::pending());
    assert_eq!(&data_of(out)[..], b"alph");
    assert!(!value::truthy(value::instance_attr(dec, "eof").unwrap()));
    assert!(!value::truthy(
        value::instance_attr(dec, "needs_input").unwrap()
    ));
    let rest = call("_zstd_decompress", &[dec, bytes(b""), int_constant(-1)]);
    assert!(!exc::pending());
    assert_eq!(&data_of(rest)[..], b"abeta");
    assert!(value::truthy(value::instance_attr(dec, "eof").unwrap()));

    // A second frame in the same buffer is reported through unused_data.
    let frame = compress_frame(compressor(1), b"payload");
    let two_frames = [frame.clone(), frame.clone()].concat();
    let dec = decompressor();
    let out = call(
        "_zstd_decompress",
        &[dec, bytes(&two_frames), int_constant(-1)],
    );
    assert!(!exc::pending());
    assert_eq!(&data_of(out)[..], b"payload");
    let unused = data_of(value::instance_attr(dec, "unused_data").unwrap());
    assert_eq!(unused.len(), two_frames.len() - frame.len());

    // Calling decompress after the frame ended raises EOFError.
    let bad = call("_zstd_decompress", &[dec, bytes(b""), int_constant(-1)]);
    assert_eq!(clear_error(), EOF_ERROR);
    assert_eq!(bad, NONE);
}

#[test]
fn dictionary_round_trip_and_views() {
    exc::init();
    let raw = trained_dictionary();
    let dict = call("ZstdDict", &[bytes(&raw), NONE]);
    assert!(!exc::pending(), "ZstdDict raised");
    let dict_id = as_int(value::instance_attr(dict, DICT_ID_ATTR).unwrap());
    assert_ne!(dict_id, 0);
    assert_eq!(
        value::as_str(call("_zstd_dict_repr", &[dict])).unwrap(),
        format!("<ZstdDict dict_id={dict_id} dict_size={}>", raw.len())
    );

    let payload = b"hello world sample number 42";
    let comp = call("ZstdCompressor", &[NONE, NONE, dict]);
    assert!(!exc::pending());
    let frame = compress_frame(comp, payload);
    let info = call("get_frame_info", &[bytes(&frame)]);
    assert_eq!(as_int(value::as_tuple(info).unwrap()[1]), dict_id);

    let dec = call("ZstdDecompressor", &[dict, NONE]);
    assert!(!exc::pending());
    assert_eq!(&decompress_all(dec, &frame)[..], &payload[..]);

    // The three views pair the dictionary with its load mode; each one is
    // accepted by both codecs.
    for (view_getter, expected_mode) in [
        ("_zstd_dict_digested", 0i64),
        ("_zstd_dict_undigested", 1),
        ("_zstd_dict_prefix", 2),
    ] {
        let pair = call(view_getter, &[dict]);
        let items = value::as_tuple(pair).unwrap();
        assert_eq!(items[0], dict);
        assert_eq!(as_int(items[1]), expected_mode);
        let comp = call("ZstdCompressor", &[NONE, NONE, pair]);
        assert!(!exc::pending(), "{view_getter} compressor");
        let frame = compress_frame(comp, payload);
        let info = call("get_frame_info", &[bytes(&frame)]);
        let frame_dict_id = as_int(value::as_tuple(info).unwrap()[1]);
        if expected_mode == 2 {
            // A prefix is not recorded in the frame header.
            assert_eq!(frame_dict_id, 0, "{view_getter}");
        } else {
            assert_eq!(frame_dict_id, dict_id, "{view_getter}");
        }
        let dec = call("ZstdDecompressor", &[pair, NONE]);
        assert!(!exc::pending(), "{view_getter} decompressor");
        assert_eq!(
            &decompress_all(dec, &frame)[..],
            &payload[..],
            "{view_getter}"
        );
    }
}

#[test]
fn training_and_finalize_validation() {
    exc::init();
    let raw = trained_dictionary();
    assert_eq!(raw.len(), 256);
    // A raw dictionary needs at least eight bytes.
    let short = call("ZstdDict", &[bytes(b"abc"), value::TRUE]);
    assert_eq!(clear_error(), VALUE_ERROR);
    assert_eq!(short, NONE);
    // A non-raw dictionary must carry the format header.
    let invalid = call("ZstdDict", &[bytes(b"abcdefgh"), NONE]);
    assert_eq!(clear_error(), VALUE_ERROR);
    assert_eq!(invalid, NONE);
    // Mismatched sample sizes are rejected before libzstd runs.
    let sizes = value::tuple_new(vec![int_constant(3)]);
    let bad = call("train_dict", &[bytes(b"abcdef"), sizes, int_constant(64)]);
    assert_eq!(clear_error(), VALUE_ERROR);
    assert_eq!(bad, NONE);
    let empty = call("ZstdDict", &[bytes(&raw), NONE]);
    assert!(!exc::pending());

    let custom = data_of(value::instance_attr(empty, DICT_CONTENT_ATTR).unwrap());
    let samples: Vec<Vec<u8>> = (0..120)
        .map(|index| format!("hello world sample number {index}").into_bytes())
        .collect();
    let concatenated: Vec<u8> = samples.iter().flatten().copied().collect();
    let sizes = value::tuple_new(
        samples
            .iter()
            .map(|sample| int_constant(sample.len() as i64))
            .collect(),
    );
    let finalized = call(
        "finalize_dict",
        &[
            bytes(&custom),
            bytes(&concatenated),
            sizes,
            int_constant(256),
            int_constant(3),
        ],
    );
    assert!(!exc::pending(), "finalize_dict raised");
    let finalized = data_of(finalized);
    let dict = call("ZstdDict", &[bytes(&finalized), NONE]);
    assert!(!exc::pending());
    assert_ne!(as_int(value::instance_attr(dict, DICT_ID_ATTR).unwrap()), 0);
}

#[test]
fn argument_and_error_surface() {
    exc::init();
    // level and options are mutually exclusive.
    let bad = call(
        "ZstdCompressor",
        &[int_constant(1), value::dict_new(Vec::new()), NONE],
    );
    assert_eq!(clear_error(), TYPE_ERROR);
    assert_eq!(bad, NONE);
    // Out-of-range level.
    let bad = call("ZstdCompressor", &[int_constant(100), NONE, NONE]);
    assert_eq!(clear_error(), VALUE_ERROR);
    assert_eq!(bad, NONE);
    // Unknown compression parameter.
    let options = value::dict_new(vec![(int_constant(9_999), int_constant(1))]);
    let bad = call("ZstdCompressor", &[NONE, options, NONE]);
    assert_eq!(clear_error(), VALUE_ERROR);
    assert_eq!(bad, NONE);
    // Decompression parameter bounds.
    let options = value::dict_new(vec![(
        int_constant(i64::from(ZSTD_D_WINDOW_LOG_MAX)),
        int_constant(1),
    )]);
    let bad = call("ZstdDecompressor", &[NONE, options]);
    assert_eq!(clear_error(), VALUE_ERROR);
    assert_eq!(bad, NONE);
    // Bad compression mode.
    let comp = compressor(NONE);
    let bad = call("_zstd_compress", &[comp, bytes(b"x"), int_constant(7)]);
    assert_eq!(clear_error(), VALUE_ERROR);
    assert_eq!(bad, NONE);
    // flush only accepts BLOCK/FRAME.
    let bad = call("_zstd_flush", &[comp, int_constant(MODE_CONTINUE as i64)]);
    assert_eq!(clear_error(), VALUE_ERROR);
    assert_eq!(bad, NONE);
    // Pledging is only legal right after a frame boundary.
    call(
        "_zstd_compress",
        &[comp, bytes(b"x"), int_constant(MODE_CONTINUE as i64)],
    );
    let bad = call("_zstd_set_pledged_input_size", &[comp, int_constant(4)]);
    assert_eq!(clear_error(), VALUE_ERROR);
    assert_eq!(bad, NONE);
    // Invalid frame bytes raise ZstdError.
    let bad = call("get_frame_size", &[bytes(b"not a frame")]);
    assert_eq!(clear_error(), EXCEPTION);
    assert_eq!(bad, NONE);
    let bad = call("get_frame_info", &[bytes(b"no")]);
    assert_eq!(clear_error(), EXCEPTION);
    assert_eq!(bad, NONE);
    // Parameter bounds for a known and an unknown parameter.
    let bounds = call(
        "get_param_bounds",
        &[
            int_constant(i64::from(ZSTD_C_COMPRESSION_LEVEL)),
            value::TRUE,
        ],
    );
    assert!(!exc::pending());
    let items = value::as_tuple(bounds).unwrap();
    assert_eq!(as_int(items[0]), -131_072);
    assert_eq!(as_int(items[1]), 22);
    let bad = call("get_param_bounds", &[int_constant(9_999), value::TRUE]);
    assert_eq!(clear_error(), EXCEPTION);
    assert_eq!(bad, NONE);
    // `set_parameter_types` is the import-time registration hook.
    assert_eq!(call("set_parameter_types", &[text("a"), text("b")]), NONE);
    assert!(!exc::pending());
}
