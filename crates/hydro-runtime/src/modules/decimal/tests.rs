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
