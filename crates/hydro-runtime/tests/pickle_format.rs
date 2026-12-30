//! Native pickle format tests driven through the public runtime ABI.
//!
//! The checked-in fixtures under `tests/fixtures/pickle/` were produced by
//! CPython 3.14.9 with `pickle.dumps(..., protocol=N)`. Hydro loads them,
//! renders the expected CPython repr, and re-dumps byte-identically.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;

use hydro_runtime::abi::*;

const OP_EQ: u32 = 7;
const OP_IS: u32 = 15;

fn text(value: &str) -> i64 {
    hydro_str_new(value.as_ptr(), value.len())
}

fn bytes(value: &[u8]) -> i64 {
    hydro_bytes_new(value.as_ptr(), value.len())
}

fn int(n: i64) -> i64 {
    n << 3
}

fn module(module: &str, function: &str, args: &[i64]) -> i64 {
    hydro_module_call(
        module.as_ptr(),
        module.len(),
        function.as_ptr(),
        function.len(),
        args.len(),
        args.as_ptr(),
    )
}

fn no_error() {
    assert_eq!(hydro_exc_pending(), 0, "unexpected pending exception");
}

fn bytes_of(value: i64) -> Vec<u8> {
    let mut needed = 0u64;
    let status = hydro_bytes_copy(value, std::ptr::null_mut(), 0, &mut needed);
    assert_ne!(status, 0, "bytes copy size query failed");
    let mut buffer = vec![0u8; needed as usize];
    let mut written = 0u64;
    let status = hydro_bytes_copy(value, buffer.as_mut_ptr(), needed, &mut written);
    assert_ne!(status, 0, "bytes copy failed");
    assert_eq!(written, needed);
    buffer
}

fn assert_same_bytes(actual: &[u8], expected: &[u8], what: &str) {
    if actual == expected {
        return;
    }
    let index = actual
        .iter()
        .zip(expected)
        .position(|(a, b)| a != b)
        .unwrap_or(actual.len().min(expected.len()));
    panic!(
        "{what}: len {} vs {}, first diff at {}: actual {:?} expected {:?}",
        actual.len(),
        expected.len(),
        index,
        &actual[index.min(actual.len())..(index + 24).min(actual.len())],
        &expected[index.min(expected.len())..(index + 24).min(expected.len())]
    );
}

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("tests")
        .join("fixtures")
        .join("pickle")
}

#[test]
fn fixtures_generated_by_cpython_are_decoded_and_redumped_identically() {
    hydro_runtime_init();
    let dir = fixture_dir();
    let expected = include_str!("../../../tests/fixtures/pickle/types.expected");
    for protocol in 0..=5 {
        let path = dir.join(format!("types_proto{protocol}.pkl"));
        let data = std::fs::read(&path).expect("fixture file");
        let loaded = module("_pickle", "loads", &[bytes(&data)]);
        no_error();
        assert_eq!(
            hydro_binop(OP_EQ, hydro_to_str(loaded), text(expected)),
            hydro_true(),
            "decoded fixture mismatch for protocol {protocol}"
        );
        let dumped = module("_pickle", "dumps", &[loaded, int(protocol)]);
        no_error();
        assert_same_bytes(
            &bytes_of(dumped),
            &data,
            &format!("re-dumped fixture differs from CPython for protocol {protocol}"),
        );
    }
}

#[test]
fn recursive_fixtures_preserve_cycles_and_shared_identity() {
    hydro_runtime_init();
    let dir = fixture_dir();
    for protocol in [0, 2, 4, 5] {
        let path = dir.join(format!("recursive_proto{protocol}.pkl"));
        let data = std::fs::read(&path).expect("fixture file");
        let loaded = module("_pickle", "loads", &[bytes(&data)]);
        no_error();
        let first = hydro_subscript(loaded, int(0));
        no_error();
        let third = hydro_subscript(loaded, int(2));
        no_error();
        assert_eq!(hydro_binop(OP_IS, first, third), hydro_true());
        let self_ref = hydro_subscript(first, int(0));
        no_error();
        assert_eq!(hydro_binop(OP_IS, self_ref, first), hydro_true());
        let dumped = module("_pickle", "dumps", &[loaded, int(protocol)]);
        no_error();
        assert_eq!(
            bytes_of(dumped),
            data,
            "recursive re-dump differs from CPython for protocol {protocol}"
        );
    }
}
