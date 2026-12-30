#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

fn text(value_arg: &str) -> i64 {
    value::str_alloc(value_arg.to_string())
}

fn bytes(value_arg: &[u8]) -> i64 {
    value::bytes_new(value_arg.to_vec())
}

fn as_int(value_arg: i64) -> i64 {
    value::as_integer(value_arg).expect("int result")
}

fn digest_hex(algo: Algo, data: &[u8]) -> String {
    let mut state = DigestState::new(algo);
    state.update(data);
    to_hex(&state.finalize())
}

fn hmac_hex(algo: Algo, key: &[u8], msg: &[u8]) -> String {
    let (mut inner, outer) = hmac_states(algo, key);
    inner.update(msg);
    to_hex(&hmac_finish(&inner, &outer))
}

fn clear_error() -> u32 {
    let tag = exc::pending_tag() as u32;
    exc::clear();
    tag
}

#[test]
fn known_digest_vectors() {
    assert_eq!(
        digest_hex(Algo::Md5, b""),
        "d41d8cd98f00b204e9800998ecf8427e"
    );
    assert_eq!(
        digest_hex(Algo::Md5, b"abc"),
        "900150983cd24fb0d6963f7d28e17f72"
    );
    assert_eq!(
        digest_hex(Algo::Sha1, b"abc"),
        "a9993e364706816aba3e25717850c26c9cd0d89d"
    );
    assert_eq!(
        digest_hex(Algo::Sha1, b""),
        "da39a3ee5e6b4b0d3255bfef95601890afd80709"
    );
    assert_eq!(
        digest_hex(Algo::Sha224, b"abc"),
        "23097d223405d8228642a477bda255b32aadbce4bda0b3f7e36c9da7"
    );
    assert_eq!(
        digest_hex(Algo::Sha224, b""),
        "d14a028c2a3a2bc9476102bb288234c415a2b01f828ea62ac5b3e42f"
    );
    assert_eq!(
        digest_hex(Algo::Sha256, b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        digest_hex(Algo::Sha256, b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        digest_hex(Algo::Sha384, b"abc"),
        "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed\
8086072ba1e7cc2358baeca134c825a7"
    );
    assert_eq!(
        digest_hex(Algo::Sha384, b""),
        "38b060a751ac96384cd9327eb1b1e36a21fdb71114be07434c0cc7bf63f6e1da\
274edebfe76f65fbd51ad2f14898b95b"
    );
    assert_eq!(
        digest_hex(Algo::Sha512, b"abc"),
        "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
    );
    assert_eq!(
        digest_hex(Algo::Sha512, b""),
        "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce\
47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e"
    );
    assert_eq!(
        digest_hex(Algo::Blake2b, b""),
        "786a02f742015903c6c6fd852552d272912f4740e15847618a86e217f71f5419\
d25e1031afee585313896444934eb04b903a685b1448b755d56f701afe9be2ce"
    );
    assert_eq!(
        digest_hex(Algo::Blake2b, b"abc"),
        "ba80a53f981c4d0d6a2797b69f12f6e94c212f14685ac4b74b12bb6fdbffa2d1\
7d87c5392aab792dc252d5de4533cc9518d38aa8dbf1925ab92386edd4009923"
    );
    assert_eq!(
        digest_hex(Algo::Blake2s, b""),
        "69217a3079908094e11121d042354a7c1f55b6482ca1a51e1b250dfd1ed0eef9"
    );
    assert_eq!(
        digest_hex(Algo::Blake2s, b"abc"),
        "508c5e8c327c14e2e1a72ba34eeb452f37458b209ed63a294d999b4c86675982"
    );
}

#[test]
fn multi_block_vectors() {
    let long = vec![b'a'; 200];
    assert_eq!(
        digest_hex(Algo::Md5, &long),
        "887f30b43b2867f4a9accceee7d16e6c"
    );
    assert_eq!(
        digest_hex(Algo::Sha1, &long),
        "e61cfffe0d9195a525fc6cf06ca2d77119c24a40"
    );
    assert_eq!(
        digest_hex(Algo::Sha256, &long),
        "c2a908d98f5df987ade41b5fce213067efbcc21ef2240212a41e54b5e7c28ae5"
    );
    assert_eq!(
        digest_hex(Algo::Sha384, &long),
        "0691b6e978614b67d60557b2a2cddd53406508522efa21c624dbbfa8ab6e726d\
5c586b489c7c09f24109a64c10211d48"
    );
    assert_eq!(
        digest_hex(Algo::Sha512, &long),
        "4b11459c33f52a22ee8236782714c150a3b2c60994e9acee17fe68947a3e6789\
f31e7668394592da7bef827cddca88c4e6f86e4df7ed1ae6cba71f3e98faee9f"
    );
    assert_eq!(
        digest_hex(Algo::Blake2b, &vec![b'a'; 300]),
        "a2ff3040eda405b929c2fc2fd93e8add6ac3bb5369b679bae170ac6956863ca0\
06285f132a868000fc3fae5bc696e5d17fe3fddfb4a342876c40451184742986"
    );
    assert_eq!(
        digest_hex(Algo::Blake2s, &[b'a'; 100]),
        "214f24fe1118eb854450238e11bebe22d2e3937ed85c7c96c6c010106b752ad3"
    );
}

#[test]
fn streaming_and_copy_round_trip() {
    for algo in [
        Algo::Md5,
        Algo::Sha1,
        Algo::Sha224,
        Algo::Sha256,
        Algo::Sha384,
        Algo::Sha512,
        Algo::Blake2b,
        Algo::Blake2s,
    ] {
        let whole = digest_hex(algo, b"abcdefghijklmnopqrstuvwxyz0123456789");
        let mut state = DigestState::new(algo);
        for chunk in [
            &b"abcdefghijklm"[..],
            &b"nopqrstuvwxyz"[..],
            &b"0123456789"[..],
        ] {
            state.update(chunk);
        }
        assert_eq!(to_hex(&state.finalize()), whole, "{algo:?} streaming");

        // The serialized form resumes to the same digest.
        let mut resumed = DigestState::deserialize(&state.serialize()).expect("state");
        resumed.update(b"!");
        let mut expected = state.clone();
        expected.update(b"!");
        assert_eq!(resumed.finalize(), expected.finalize());

        // Finalizing does not mutate the state; a subsequent update still
        // extends the original stream.
        let first = state.finalize();
        state.update(b"!");
        assert_ne!(first, state.finalize());
    }
}

#[test]
fn blake2_key_and_tree_parameters() {
    let mut state =
        DigestState::new_blake2(Algo::Blake2b, 64, b"key", b"", b"", 1, 1, 0, 0, 0, 0, false);
    state.update(b"abc");
    assert_eq!(
        to_hex(&state.finalize()),
        "5c6a9a4ae911c02fb7e71a991eb9aea371ae993d4842d206e6020d46f5e41358\
c6d5c277c110ef86c959ed63e6ecaaaceaaff38019a43264ae06acf73b9550b1"
    );

    let mut state = DigestState::new_blake2(
        Algo::Blake2s,
        32,
        b"",
        b"saltsalt",
        b"personpe",
        1,
        1,
        0,
        0,
        0,
        0,
        false,
    );
    state.update(b"abc");
    assert_eq!(
        to_hex(&state.finalize()),
        "a39282cabcad2b066089589094f538465370e8a0750f8f9955b286c0545e5804"
    );

    let mut state =
        DigestState::new_blake2(Algo::Blake2b, 64, b"", b"", b"", 2, 2, 4096, 1, 1, 32, true);
    state.update(b"abc");
    assert_eq!(
        to_hex(&state.finalize()),
        "82d2c82dd177bd3b777908e4d48615f219de2509927cf931af6981416006fe78\
3dde461232cb06ec8570fb7dd6d5674fc3f653ac3233861dc8133ae3771f5d29"
    );
}

#[test]
fn hmac_vectors() {
    assert_eq!(
        hmac_hex(Algo::Sha256, &[0x0b; 20], b"Hi There"),
        "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
    );
    assert_eq!(
        hmac_hex(Algo::Md5, &[0x0b; 16], b"Hi There"),
        "9294727a3638bb1c13f48ef8158bfc9d"
    );
    assert_eq!(
        hmac_hex(Algo::Sha1, &[0x0b; 20], b"Hi There"),
        "b617318655057264e28bc0b6fb378c8ef146be00"
    );
    assert_eq!(
        hmac_hex(Algo::Blake2b, b"key", b"msg"),
        "87e0b1bf02148b65ea0184887d84f6a601a07c1deef251ab2593ea43a93a4478\
3aa640a1faeb6897811544b07ee2af0efa705d21ec27b3b33a1aac53e0d1f49f"
    );
}

#[test]
fn pbkdf2_vectors() {
    assert_eq!(
        to_hex(&pbkdf2_hmac(Algo::Sha256, b"password", b"salt", 1, 32)),
        "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
    );
    assert_eq!(
        to_hex(&pbkdf2_hmac(Algo::Sha256, b"password", b"salt", 2, 32)),
        "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"
    );
    assert_eq!(
        to_hex(&pbkdf2_hmac(Algo::Sha1, b"password", b"salt", 1, 20)),
        "0c60c80f961f0e71f3a9b524af6012062fe037a6"
    );
    assert_eq!(
        to_hex(&pbkdf2_hmac(Algo::Sha256, b"password", b"salt", 1, 40)),
        "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b\
4dbf3a2f3dad3377"
    );
}

#[test]
fn uuid5_namespace_vector() {
    let bytes = uuid5_bytes(&NAMESPACE_DNS, b"python.org");
    assert_eq!(uuid_display(&bytes), "886313e1-3b8a-5372-9b90-0c9aee199e5d");
    assert_eq!(bytes[6] >> 4, 5);
    assert_eq!(bytes[8] >> 6, 2);
}

#[test]
fn uuid_helpers_return_canonical_strings() {
    exc::init();
    let namespace = text("6ba7b810-9dad-11d1-80b4-00c04fd430c8");
    let generated = call("uuid5", &[namespace, text("python.org")]);
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(generated),
        Some("886313e1-3b8a-5372-9b90-0c9aee199e5d")
    );
    let generated = call("uuid4", &[]);
    assert!(!exc::pending());
    let text_form = value::as_str(generated).expect("uuid4 string");
    assert_eq!(text_form.len(), 36);
    assert_eq!(&text_form[14..15], "4");
    assert!(matches!(&text_form[19..20], "8" | "9" | "a" | "b"));
    assert_eq!(value::as_str(call("uuid1", &[])).map(str::len), Some(36));
}

#[test]
fn uuid4_version_and_variant_bits() {
    for _ in 0..4 {
        let bytes = uuid4_bytes().expect("entropy");
        assert_eq!(bytes[6] >> 4, 4);
        assert_eq!(bytes[8] >> 6, 2);
    }
}

#[test]
fn compare_digest_semantics() {
    exc::init();
    let a = bytes(b"secret");
    let b = bytes(b"secret");
    assert!(value::truthy(call("compare_digest", &[a, b])));
    assert!(!value::truthy(call(
        "compare_digest",
        &[a, bytes(b"secreu")]
    )));
    let left = text("abc");
    let right = text("abc");
    assert!(value::truthy(call("compare_digest", &[left, right])));
    let mixed = call("compare_digest", &[a, text("secret")]);
    assert_eq!(clear_error(), TYPE_ERROR);
    assert_eq!(mixed, NONE);
}

#[test]
fn runtime_hash_object_surface() {
    exc::init();
    let hash = call("sha256", &[bytes(b"abc")]);
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(call("hashlib.hexdigest", &[hash])).expect("hexdigest"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        as_int(value::instance_attr(hash, "digest_size").unwrap()),
        32
    );
    assert_eq!(
        as_int(value::instance_attr(hash, "block_size").unwrap()),
        64
    );
    assert_eq!(
        value::as_str(value::instance_attr(hash, "name").unwrap()).unwrap(),
        "sha256"
    );

    let clone = call("hashlib.copy", &[hash]);
    call(
        "hashlib.update",
        &[clone, value::bytearray_new(b"def".to_vec())],
    );
    assert_eq!(
        value::as_str(call("hashlib.hexdigest", &[clone])).unwrap(),
        "bef57ec7f53a6d40beb640a780a639c83bc29ac8a9816f1fc6c5c6dcd93c4721"
    );
    // The original is unaffected by the clone.
    assert_eq!(
        value::as_str(call("hashlib.hexdigest", &[hash])).unwrap(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn module_keywords_and_errors() {
    exc::init();
    let name = text("blake2b");
    let key = bytes(b"key");
    let data = bytes(b"abc");
    let hash = call_kw(
        "new",
        &[name],
        &[("data".to_string(), data), ("key".to_string(), key)],
    );
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(call("hashlib.hexdigest", &[hash])).unwrap(),
        "5c6a9a4ae911c02fb7e71a991eb9aea371ae993d4842d206e6020d46f5e41358\
c6d5c277c110ef86c959ed63e6ecaaaceaaff38019a43264ae06acf73b9550b1"
    );

    let bad = call("sha256", &[text("not bytes")]);
    assert_eq!(clear_error(), TYPE_ERROR);
    assert_eq!(bad, NONE);

    let bad = call("new", &[text("shake_64")]);
    assert_eq!(clear_error(), VALUE_ERROR);
    assert_eq!(bad, NONE);

    let bad = call("new", &[bytes(b"sha256")]);
    assert_eq!(clear_error(), TYPE_ERROR);
    assert_eq!(bad, NONE);

    let hash = call_kw("sha256", &[], &[("data".to_string(), bytes(b"abc"))]);
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(call("hashlib.hexdigest", &[hash])).unwrap(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );

    let name = text("blake2s");
    let bad = call_kw("new", &[name], &[("bogus".to_string(), value::TRUE)]);
    assert_eq!(clear_error(), TYPE_ERROR);
    assert_eq!(bad, NONE);
}

/// `usedforsecurity` is keyword-only metadata on every digest constructor:
/// any object is accepted (CPython's `bool` converter takes truthiness of
/// anything) and the selected algorithm never changes.
#[test]
fn usedforsecurity_keyword_is_ignored() {
    exc::init();
    let data = bytes(b"abc");
    let md5_abc = "900150983cd24fb0d6963f7d28e17f72";
    let sha256_abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    for flag in [value::TRUE, value::FALSE, bytes(b"yes")] {
        let hash = call_kw(
            "new",
            &[text("sha256"), data],
            &[("usedforsecurity".to_string(), flag)],
        );
        assert!(!exc::pending());
        assert_eq!(
            value::as_str(call("hashlib.hexdigest", &[hash])).unwrap(),
            sha256_abc
        );

        for function in ["md5", "openssl_md5", "blake2b"] {
            let module = if function == "openssl_md5" {
                "_hashlib"
            } else {
                "hashlib"
            };
            let hash = call_named_kw(
                module,
                function,
                &[data],
                &[("usedforsecurity".to_string(), flag)],
            );
            assert!(!exc::pending(), "{function}");
            let digest = value::as_str(call("hashlib.hexdigest", &[hash])).unwrap();
            match function {
                "md5" | "openssl_md5" => assert_eq!(digest, md5_abc),
                _ => assert_eq!(
                    digest,
                    "ba80a53f981c4d0d6a2797b69f12f6e94c212f14685ac4b74b12bb6fdbffa2d1\
7d87c5392aab792dc252d5de4533cc9518d38aa8dbf1925ab92386edd4009923"
                ),
            }
        }
    }
}

/// `string` is CPython 3.14's deprecated alias for `data`; giving both is
/// an error, and the alias never reaches the data converter twice.
#[test]
fn string_keyword_is_a_data_alias() {
    exc::init();
    let sha256_abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    let hash = call_kw("sha256", &[], &[("string".to_string(), bytes(b"abc"))]);
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(call("hashlib.hexdigest", &[hash])).unwrap(),
        sha256_abc
    );

    let hash = call_kw(
        "new",
        &[text("sha256")],
        &[("string".to_string(), bytes(b"abc"))],
    );
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(call("hashlib.hexdigest", &[hash])).unwrap(),
        sha256_abc
    );

    let bad = call_kw(
        "new",
        &[text("sha256")],
        &[
            ("data".to_string(), bytes(b"abc")),
            ("string".to_string(), bytes(b"def")),
        ],
    );
    assert_eq!(clear_error(), TYPE_ERROR);
    assert_eq!(bad, NONE);

    let bad = call_kw(
        "sha256",
        &[bytes(b"abc")],
        &[("string".to_string(), bytes(b"def"))],
    );
    assert_eq!(clear_error(), TYPE_ERROR);
    assert_eq!(bad, NONE);
}

/// The constructor tail is bound at runtime with CPython's clinic
/// precedence: positional arity, then duplicate/unknown keywords, then the
/// `data`/`string` conflict.
#[test]
fn constructor_tail_binding_errors() {
    exc::init();
    // A second positional argument is rejected instead of ignored.
    let bad = call("md5", &[bytes(b"abc"), bytes(b"def")]);
    assert_eq!(clear_error(), TYPE_ERROR);
    assert_eq!(bad, NONE);

    let bad = call("new", &[text("sha256"), bytes(b"abc"), bytes(b"def")]);
    assert_eq!(clear_error(), TYPE_ERROR);
    assert_eq!(bad, NONE);

    let bad = call("blake2b", &[bytes(b"abc"), bytes(b"def")]);
    assert_eq!(clear_error(), TYPE_ERROR);
    assert_eq!(bad, NONE);

    // `data` given by name and by position.
    let bad = call_kw(
        "sha256",
        &[bytes(b"abc")],
        &[("data".to_string(), bytes(b"def"))],
    );
    assert_eq!(clear_error(), TYPE_ERROR);
    assert_eq!(bad, NONE);

    let bad = call_kw(
        "new",
        &[text("md5"), bytes(b"abc")],
        &[("data".to_string(), bytes(b"def"))],
    );
    assert_eq!(clear_error(), TYPE_ERROR);
    assert_eq!(bad, NONE);

    // Unknown keyword names are reported even next to a valid tail name,
    // and `name` follows the same collision rule.
    let bad = call_kw(
        "sha256",
        &[],
        &[
            ("string".to_string(), bytes(b"abc")),
            ("bogus".to_string(), value::TRUE),
        ],
    );
    assert_eq!(clear_error(), TYPE_ERROR);
    assert_eq!(bad, NONE);

    let bad = call_kw(
        "new",
        &[text("md5")],
        &[("name".to_string(), text("sha256"))],
    );
    assert_eq!(clear_error(), TYPE_ERROR);
    assert_eq!(bad, NONE);
}

#[test]
fn runtime_blake2_round_trip() {
    exc::init();
    let hash = call("blake2b", &[bytes(b"abc")]);
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(call("hashlib.hexdigest", &[hash])).unwrap(),
        "ba80a53f981c4d0d6a2797b69f12f6e94c212f14685ac4b74b12bb6fdbffa2d1\
7d87c5392aab792dc252d5de4533cc9518d38aa8dbf1925ab92386edd4009923"
    );
    let key = bytes(b"key");
    let keyed = call_kw("blake2b", &[bytes(b"abc")], &[("key".to_string(), key)]);
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(call("hashlib.hexdigest", &[keyed])).unwrap(),
        "5c6a9a4ae911c02fb7e71a991eb9aea371ae993d4842d206e6020d46f5e41358\
c6d5c277c110ef86c959ed63e6ecaaaceaaff38019a43264ae06acf73b9550b1"
    );
    let hash = call("blake2s", &[bytes(b"abc")]);
    assert_eq!(
        value::as_str(call("hashlib.hexdigest", &[hash])).unwrap(),
        "508c5e8c327c14e2e1a72ba34eeb452f37458b209ed63a294d999b4c86675982"
    );
}

#[test]
fn hmac_compute_digest_alias() {
    exc::init();
    let digest = call_named(
        "_hmac",
        "compute_digest",
        &[bytes(&[0x0b; 20]), bytes(b"Hi There"), text("sha256")],
    );
    assert!(!exc::pending());
    assert_eq!(
        to_hex(value::as_bytes(digest).unwrap()),
        "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
    );
}

#[test]
fn hmac_runtime_object() {
    exc::init();
    let digest = call(
        "hmac_new",
        &[bytes(&[0x0b; 20]), bytes(b"Hi There"), text("sha256")],
    );
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(value::instance_attr(digest, "name").unwrap()).unwrap(),
        "hmac-sha256"
    );
    assert_eq!(
        value::as_str(call("hashlib.HMAC.hexdigest", &[digest])).unwrap(),
        "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
    );
    let copy = call("hashlib.HMAC.copy", &[digest]);
    call("hashlib.HMAC.update", &[copy, bytes(b"x")]);
    assert_eq!(
        value::as_str(call("hashlib.HMAC.hexdigest", &[digest])).unwrap(),
        "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
    );
}

#[test]
fn pbkdf2_runtime_validation() {
    exc::init();
    let bad = call(
        "pbkdf2_hmac",
        &[text("sha256"), bytes(b""), bytes(b""), int_result(0)],
    );
    assert_eq!(clear_error(), VALUE_ERROR);
    assert_eq!(bad, NONE);
    let good = call(
        "pbkdf2_hmac",
        &[
            text("sha256"),
            bytes(b"password"),
            bytes(b"salt"),
            int_result(1),
            int_result(20),
        ],
    );
    assert!(!exc::pending());
    assert_eq!(
        to_hex(value::as_bytes(good).unwrap()),
        "120fb6cffcf8b32c43e7225256c4f837a86548c9"
    );
}

fn shake_hex(algo: Algo, data: &[u8], outlen: usize) -> String {
    let mut state = DigestState::new(algo);
    state.update(data);
    to_hex(&state.finalize_keccak(outlen))
}

#[test]
fn sha3_known_vectors() {
    assert_eq!(
        digest_hex(Algo::Sha3_224, b""),
        "6b4e03423667dbb73b6e15454f0eb1abd4597f9a1b078e3f5b5a6bc7"
    );
    assert_eq!(
        digest_hex(Algo::Sha3_224, b"abc"),
        "e642824c3f8cf24ad09234ee7d3c766fc9a3a5168d0c94ad73b46fdf"
    );
    assert_eq!(
        digest_hex(
            Algo::Sha3_224,
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
        ),
        "8a24108b154ada21c9fd5574494479ba5c7e7ab76ef264ead0fcce33"
    );
    assert_eq!(
        digest_hex(Algo::Sha3_256, b""),
        "a7ffc6f8bf1ed76651c14756a061d662f580ff4de43b49fa82d80a4b80f8434a"
    );
    assert_eq!(
        digest_hex(Algo::Sha3_256, b"abc"),
        "3a985da74fe225b2045c172d6bd390bd855f086e3e9d525b46bfe24511431532"
    );
    assert_eq!(
        digest_hex(
            Algo::Sha3_256,
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
        ),
        "41c0dba2a9d6240849100376a8235e2c82e1b9998a999e21db32dd97496d3376"
    );
    assert_eq!(
        digest_hex(Algo::Sha3_384, b""),
        "0c63a75b845e4f7d01107d852e4c2485c51a50aaaa94fc61995e71bbee983a2a\
c3713831264adb47fb6bd1e058d5f004"
    );
    assert_eq!(
        digest_hex(Algo::Sha3_384, b"abc"),
        "ec01498288516fc926459f58e2c6ad8df9b473cb0fc08c2596da7cf0e49be4b2\
98d88cea927ac7f539f1edf228376d25"
    );
    assert_eq!(
        digest_hex(
            Algo::Sha3_384,
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
        ),
        "991c665755eb3a4b6bbdfb75c78a492e8c56a22c5c4d7e429bfdbc32b9d4ad5a\
a04a1f076e62fea19eef51acd0657c22"
    );
    assert_eq!(
        digest_hex(Algo::Sha3_512, b""),
        "a69f73cca23a9ac5c8b567dc185a756e97c982164fe25859e0d1dcc1475c80a6\
15b2123af1f5f94c11e3e9402c3ac558f500199d95b6d3e301758586281dcd26"
    );
    assert_eq!(
        digest_hex(Algo::Sha3_512, b"abc"),
        "b751850b1a57168a5693cd924b6b096e08f621827444f70d884f5d0240d2712e\
10e116e9192af3c91a7ec57647e3934057340b4cf408d5a56592f8274eec53f0"
    );
    assert_eq!(
        digest_hex(
            Algo::Sha3_512,
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
        ),
        "04a371e84ecfb5b8b77cb48610fca8182dd457ce6f326a0fd3d7ec2f1e91636d\
ee691fbe0c985302ba1b0d8dc78c086346b533b49c030d99a27daf1139d6e75e"
    );

    // Multi-block inputs: 200 bytes crosses every sponge rate, and 168 /
    // 169 bytes straddle a full 136-byte SHA3-256 block.
    assert_eq!(
        digest_hex(Algo::Sha3_224, &[b'a'; 200]),
        "455e0ccfc6010738ed93a793dffd79aff36debbd1a7eb6621bd6c722"
    );
    assert_eq!(
        digest_hex(Algo::Sha3_256, &[b'a'; 200]),
        "cce34485baf2bf2aca99b94833892a4f52896d3d153f7b840cc4f9fe695f1387"
    );
    assert_eq!(
        digest_hex(Algo::Sha3_384, &[b'a'; 200]),
        "f97756776c1874724c94a8008f7f155553b4bf00fbf8fbeac246624ad59c258a\
3c0977d9f2543d7cbd75b9ac8fdc0d40"
    );
    assert_eq!(
        digest_hex(Algo::Sha3_512, &[b'a'; 200]),
        "eae6c85c6904f11075de9f9d5e1064371d000510fa3d2d79d40cf9be34892fb0\
1859d0a0234e138bcb0ad5c84f6c0dca226a414b0c9a2897cb695f5185fe36ec"
    );
    assert_eq!(
        digest_hex(Algo::Sha3_256, &[b'x'; 168]),
        "c4fecd1bae7eb8e8a1faddc88c33027cc09dbbbcdd42182880940407e7a56f9b"
    );
    assert_eq!(
        digest_hex(Algo::Sha3_256, &[b'x'; 169]),
        "3f72c3684c1997c4d61fff78adfe9ad5f57a71220453ca5f03f2b80ee0694831"
    );
}

#[test]
fn shake_known_vectors() {
    assert_eq!(
        shake_hex(Algo::Shake128, b"", 32),
        "7f9c2ba4e88f827d616045507605853ed73b8093f6efbc88eb1a6eacfa66ef26"
    );
    assert_eq!(
        shake_hex(Algo::Shake128, b"abc", 32),
        "5881092dd818bf5cf8a3ddb793fbcba74097d5c526a6d35f97b83351940f2cc8"
    );
    assert_eq!(
        shake_hex(Algo::Shake256, b"", 64),
        "46b9dd2b0ba88d13233b3feb743eeb243fcd52ea62b81b82b50c27646ed5762f\
d75dc4ddd8c0f200cb05019d67b592f6fc821c49479ab48640292eacb3b7c4be"
    );
    assert_eq!(
        shake_hex(Algo::Shake256, b"abc", 64),
        "483366601360a8771c6863080cc4114d8db44530f8f1e1ee4f94ea37e78b5739\
d5a15bef186a5386c75744c0527e1faa9f8726e462a12a4feb06bd8801e751e4"
    );
    // 200 bytes of output crosses SHAKE-128's 168-byte rate.
    assert_eq!(
        shake_hex(Algo::Shake128, b"abc", 200),
        "5881092dd818bf5cf8a3ddb793fbcba74097d5c526a6d35f97b83351940f2cc8\
44c50af32acd3f2cdd066568706f509bc1bdde58295dae3f891a9a0fca578378\
9a41f8611214ce612394df286a62d1a2252aa94db9c538956c717dc2bed4f232\
a0294c857c730aa16067ac1062f1201fb0d377cfb9cde4c63599b27f3462bba4\
a0ed296c801f9ff7f57302bb3076ee145f97a32ae68e76ab66c48d51675bd49a\
cc29082f5647584e6aa01b3f5af057805f973ff8ecb8b226ac32ada6f01c1fcd\
4818cb006aa5b4cd"
    );
    assert_eq!(
        shake_hex(Algo::Shake256, b"abc", 200),
        "483366601360a8771c6863080cc4114d8db44530f8f1e1ee4f94ea37e78b5739\
d5a15bef186a5386c75744c0527e1faa9f8726e462a12a4feb06bd8801e751e4\
1385141204f329979fd3047a13c5657724ada64d2470157b3cdc288620944d78\
dbcddbd912993f0913f164fb2ce95131a2d09a3e6d51cbfc622720d7a75c6334\
e8a2d7ec71a7cc29cf0ea610eeff1a588290a53000faa79932becec0bd3cd0b3\
3a7e5d397fed1ada9442b99903f4dcfd8559ed3950faf40fe6f3b5d710ed3b67\
7513771af6bfe119"
    );
    // A zero-length squeeze is legal and empty.
    assert_eq!(shake_hex(Algo::Shake128, b"abc", 0), "");
}

#[test]
fn sha3_streaming_and_serialized_states() {
    let data: Vec<u8> = (0..500u32).map(|index| (index % 251) as u8).collect();
    for algo in [
        Algo::Sha3_224,
        Algo::Sha3_256,
        Algo::Sha3_384,
        Algo::Sha3_512,
        Algo::Shake128,
        Algo::Shake256,
    ] {
        let outlen = if algo.is_shake() {
            72
        } else {
            algo.digest_size()
        };
        let mut whole = DigestState::new(algo);
        whole.update(&data);
        let expected = whole.finalize_keccak(outlen);
        assert_eq!(
            to_hex(&whole.finalize_keccak(outlen)),
            to_hex(&expected),
            "{algo:?} finalize is repeatable"
        );

        let mut chunked = DigestState::new(algo);
        for chunk in data.chunks(7) {
            chunked.update(chunk);
        }
        assert_eq!(
            to_hex(&chunked.finalize_keccak(outlen)),
            to_hex(&expected),
            "{algo:?} streaming"
        );

        let mut resumed = DigestState::deserialize(&chunked.serialize()).expect("state");
        resumed.update(b"tail");
        let mut direct = chunked.clone();
        direct.update(b"tail");
        assert_eq!(
            resumed.finalize_keccak(outlen),
            direct.finalize_keccak(outlen),
            "{algo:?} serialized resume"
        );
    }
}

#[test]
fn sha3_feeds_hmac_and_pbkdf2() {
    // RFC 2104 construction over the native SHA3-256 compression.
    assert_eq!(
        hmac_hex(Algo::Sha3_256, &[0x0b; 20], b"Hi There"),
        "ba85192310dffa96e2a3a40e69774351140bb7185e1202cdcc917589f95e16bb"
    );
    assert_eq!(
        to_hex(&pbkdf2_hmac(Algo::Sha3_256, b"password", b"salt", 1, 20)),
        "94613f3ee2ea730e0b06754f3fc816d4f87c9be9"
    );
}

#[test]
fn sha3_algorithm_names_and_sizes() {
    for (name, algo) in [
        ("sha3_224", Algo::Sha3_224),
        ("sha3-256", Algo::Sha3_256),
        ("sha3_384", Algo::Sha3_384),
        ("sha3-512", Algo::Sha3_512),
        ("shake_128", Algo::Shake128),
        ("shake128", Algo::Shake128),
        ("shake_256", Algo::Shake256),
    ] {
        assert_eq!(Algo::from_name(name), Some(algo), "{name}");
        assert_eq!(Algo::from_tag(algo.tag()), Some(algo));
    }
    assert_eq!(Algo::from_name("sha4_256"), None);
    assert_eq!(Algo::Sha3_224.block_size(), 144);
    assert_eq!(Algo::Sha3_256.block_size(), 136);
    assert_eq!(Algo::Sha3_384.block_size(), 104);
    assert_eq!(Algo::Sha3_512.block_size(), 72);
    assert_eq!(Algo::Shake128.block_size(), 168);
    assert_eq!(Algo::Shake256.block_size(), 136);
    assert_eq!(Algo::Sha3_512.digest_size(), 64);
    assert_eq!(Algo::Shake128.digest_size(), 0);
    assert!(Algo::Shake256.is_shake() && Algo::Shake256.is_keccak());
    assert!(!Algo::Sha3_256.is_shake() && Algo::Sha3_256.is_keccak());
}

#[test]
fn sha3_runtime_surface() {
    exc::init();
    let hash = call("sha3_256", &[bytes(b"abc")]);
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(value::instance_attr(hash, "name").unwrap()).unwrap(),
        "sha3_256"
    );
    assert_eq!(
        as_int(value::instance_attr(hash, "digest_size").unwrap()),
        32
    );
    assert_eq!(
        as_int(value::instance_attr(hash, "block_size").unwrap()),
        136
    );
    assert_eq!(
        value::as_str(call("hashlib.hexdigest", &[hash])).unwrap(),
        "3a985da74fe225b2045c172d6bd390bd855f086e3e9d525b46bfe24511431532"
    );

    // `new` and the `_hashlib` OpenSSL alias build the same object.
    let via_new = call("new", &[text("sha3-384"), bytes(b"abc")]);
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(call("hashlib.hexdigest", &[via_new])).unwrap(),
        "ec01498288516fc926459f58e2c6ad8df9b473cb0fc08c2596da7cf0e49be4b2\
98d88cea927ac7f539f1edf228376d25"
    );
    let via_openssl = call("openssl_sha3_512", &[bytes(b"abc")]);
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(call("hashlib.hexdigest", &[via_openssl])).unwrap(),
        "b751850b1a57168a5693cd924b6b096e08f621827444f70d884f5d0240d2712e\
10e116e9192af3c91a7ec57647e3934057340b4cf408d5a56592f8274eec53f0"
    );

    let shake = call("shake_128", &[bytes(b"abc")]);
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(value::instance_attr(shake, "name").unwrap()).unwrap(),
        "shake_128"
    );
    assert_eq!(
        as_int(value::instance_attr(shake, "digest_size").unwrap()),
        0
    );
    assert_eq!(
        as_int(value::instance_attr(shake, "block_size").unwrap()),
        168
    );
    assert_eq!(
        value::as_str(call("hashlib.hexdigest", &[shake, int_result(4)])).unwrap(),
        "5881092d"
    );
    assert!(
        value::as_bytes(call("hashlib.digest", &[shake, int_result(0)]))
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        value::as_str(call_kw(
            "hashlib.hexdigest",
            &[shake],
            &[("length".to_string(), int_result(4))],
        ))
        .unwrap(),
        "5881092d"
    );

    // `copy()` is independent of the original sponge.
    let copy = call("hashlib.copy", &[shake]);
    call("hashlib.update", &[copy, bytes(b"more")]);
    assert_eq!(
        value::as_str(call("hashlib.hexdigest", &[shake, int_result(4)])).unwrap(),
        "5881092d"
    );

    // SHAKE needs an explicit length; a negative or non-integer one is an
    // error, and non-SHAKE hashes reject the keyword.
    let bad = call("hashlib.digest", &[shake]);
    assert_eq!(clear_error(), TYPE_ERROR);
    assert_eq!(bad, NONE);
    let bad = call("hashlib.digest", &[shake, int_result(-1)]);
    assert_eq!(clear_error(), VALUE_ERROR);
    assert_eq!(bad, NONE);
    let bad = call("hashlib.digest", &[shake, text("4")]);
    assert_eq!(clear_error(), TYPE_ERROR);
    assert_eq!(bad, NONE);
    let bad = call_kw(
        "hashlib.hexdigest",
        &[hash],
        &[("length".to_string(), int_result(4))],
    );
    assert_eq!(clear_error(), TYPE_ERROR);
    assert_eq!(bad, NONE);
    let bad = call("shake_128", &[bytes(b"abc"), int_result(4)]);
    assert_eq!(clear_error(), TYPE_ERROR);
    assert_eq!(bad, NONE);

    // Both algorithm sets name every implemented digest.
    for constant in ["algorithms_guaranteed", "algorithms_available"] {
        let set = constant_named("hashlib", constant).unwrap();
        let names: Vec<&str> = value::as_set(set)
            .unwrap()
            .iter()
            .filter_map(|&item| value::as_str(item))
            .collect();
        for name in [
            "sha3_224",
            "sha3_256",
            "sha3_384",
            "sha3_512",
            "shake_128",
            "shake_256",
        ] {
            assert!(names.contains(&name), "{constant} missing {name}");
        }
    }
}
