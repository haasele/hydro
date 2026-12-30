#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

fn render_instance(instance: i64) -> String {
    value::to_string(call(STR, &[instance]))
}

#[test]
fn from_float_is_exact_and_rejects_non_numbers() {
    exc::init();
    let class = decimal_class();

    let instance = call(FROM_FLOAT, &[class, value::float_new(0.1)]);
    assert_eq!(
        render_instance(instance),
        "0.1000000000000000055511151231257827021181583404541015625"
    );
    assert_eq!(
        render_instance(call(FROM_FLOAT, &[class, value::float_new(-0.0)])),
        "-0"
    );
    assert_eq!(
        render_instance(call(FROM_FLOAT, &[class, encode(12345)])),
        "12345"
    );
    assert!(!exc::pending());

    let big =
        value::bigint_new(BigInt::parse_bytes(b"12345678901234567890123456789", 10).unwrap());
    assert_eq!(
        render_instance(call(FROM_FLOAT, &[class, big])),
        "12345678901234567890123456789"
    );

    assert_eq!(
        call(FROM_FLOAT, &[class, value::str_alloc("abc".to_string())]),
        NONE
    );
    assert!(exc::pending());
    exc::clear();
}

fn decimal_from(raw: i64) -> i64 {
    let instance = value::instance_new(decimal_class());
    call(INIT, &[instance, raw]);
    assert!(!exc::pending(), "constructing Decimal failed");
    instance
}

fn hash_of(instance: i64) -> Option<i64> {
    value::as_integer(call(HASH, &[instance]))
}

#[test]
fn from_float_is_reachable_as_a_classmethod() {
    match value::class_lookup(decimal_class(), "from_float") {
        Some(value::ClassEntry::Method(hydro_ir::MethodKind::Classmethod, _)) => {}
        _ => panic!("from_float must be a classmethod attribute of Decimal"),
    }
}

#[test]
fn hash_matches_equal_float_and_integer_values() {
    exc::init();
    let class = decimal_class();
    // `Decimal.from_float` is exact, so its hash must equal the float's.
    for f in [0.1, 0.5, -2.25, 1e300, f64::MIN_POSITIVE, 5e-324, -0.0, f64::INFINITY] {
        let instance = call(FROM_FLOAT, &[class, value::float_new(f)]);
        assert_eq!(
            hash_of(instance),
            Some(container::py_hash_f64(f, 0)),
            "hash of Decimal.from_float({f:?})"
        );
    }
    for n in [-2i64, -1, 0, 1, 7, 12300] {
        let instance = decimal_from(encode(n));
        assert_eq!(
            hash_of(instance),
            Some(container::py_hash_int(n)),
            "hash of Decimal({n})"
        );
    }
    // Arbitrary-precision integer values reduce modulo the hash modulus.
    let big: BigInt = BigInt::from(1) << 100;
    let instance = decimal_from(value::bigint_new(big.clone()));
    assert_eq!(hash_of(instance), Some(container::py_hash_bigint(&big)));
    let negative = -big;
    let instance = decimal_from(value::bigint_new(negative.clone()));
    assert_eq!(hash_of(instance), Some(container::py_hash_bigint(&negative)));

    // Different spellings of one value share a hash.
    let representations = ["1.00", "1.00000", "123e2", "1230e1", "12300.000"];
    let expected: [Option<i64>; 5] = [Some(1), Some(1), Some(12300), Some(12300), Some(12300)];
    for (text, expected) in representations.into_iter().zip(expected) {
        let instance = decimal_from(value::str_alloc(text.to_string()));
        assert_eq!(hash_of(instance), expected, "hash of Decimal({text})");
    }
    for zero in ["0", "-0", "0.0", "-0.0e10", "000e-10"] {
        let instance = decimal_from(value::str_alloc(zero.to_string()));
        assert_eq!(hash_of(instance), Some(0), "hash of Decimal({zero})");
    }
}
