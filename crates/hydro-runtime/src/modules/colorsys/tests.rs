#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::value::NONE;

fn triple(v: i64) -> (f64, f64, f64) {
    let items = value::as_tuple(v).expect("tuple result");
    assert_eq!(items.len(), 3);
    (
        value::as_float(items[0]).expect("float component"),
        value::as_float(items[1]).expect("float component"),
        value::as_float(items[2]).expect("float component"),
    )
}

fn convert(function: &str, a: f64, b: f64, c: f64) -> (f64, f64, f64) {
    triple(call(
        function,
        &[
            value::float_new(a),
            value::float_new(b),
            value::float_new(c),
        ],
    ))
}

fn close(actual: (f64, f64, f64), expected: (f64, f64, f64)) {
    let pairs = [
        (actual.0, expected.0),
        (actual.1, expected.1),
        (actual.2, expected.2),
    ];
    for (a, e) in pairs {
        assert!(
            (a - e).abs() < 1e-12,
            "expected {expected:?}, got {actual:?}"
        );
    }
}

#[test]
fn known_values() {
    exc::init();
    close(convert("rgb_to_yiq", 0.0, 0.0, 0.0), (0.0, 0.0, 0.0));
    close(convert("rgb_to_yiq", 1.0, 0.0, 0.0), (0.3, 0.599, 0.213));
    close(convert("rgb_to_hsv", 1.0, 0.0, 0.0), (0.0, 1.0, 1.0));
    close(convert("rgb_to_hsv", 0.0, 0.0, 1.0), (2.0 / 3.0, 1.0, 1.0));
    close(convert("rgb_to_hsv", 0.0, 0.0, 0.0), (0.0, 0.0, 0.0));
    close(convert("rgb_to_hls", 1.0, 0.0, 0.0), (0.0, 0.5, 1.0));
    close(convert("rgb_to_hls", 0.0, 0.0, 1.0), (2.0 / 3.0, 0.5, 1.0));
    close(convert("rgb_to_hls", 0.0, 0.0, 0.0), (0.0, 0.0, 0.0));
}

#[test]
fn hls_near_white_uses_the_lightness_branch() {
    exc::init();
    let (h, l, s) = convert("rgb_to_hls", 1.0, 0.99, 1.0);
    close((h, l, s), (5.0 / 6.0, 0.995, 1.0));
    close(convert("hls_to_rgb", h, l, s), (1.0, 0.99, 1.0));
}

#[test]
fn round_trips_recover_the_input() {
    exc::init();
    for color @ (r, g, b) in [
        (0.2, 0.4, 0.6),
        (0.1, 0.9, 0.3),
        (1.0, 0.99, 1.0),
        (0.0, 0.5, 1.0),
    ] {
        let (h, l, s) = convert("rgb_to_hls", r, g, b);
        close(convert("hls_to_rgb", h, l, s), color);
        let (h, s, v) = convert("rgb_to_hsv", r, g, b);
        close(convert("hsv_to_rgb", h, s, v), color);
        let (y, i, q) = convert("rgb_to_yiq", r, g, b);
        close(convert("yiq_to_rgb", y, i, q), color);
    }
    assert!(!exc::pending());
}

#[test]
fn yiq_output_is_clamped() {
    exc::init();
    let (r, g, b) = convert("yiq_to_rgb", 0.0, 1.0, 1.0);
    assert!((0.0..=1.0).contains(&r));
    assert!((0.0..=1.0).contains(&g));
    assert!((0.0..=1.0).contains(&b));
}

#[test]
fn non_numeric_components_raise_type_error() {
    exc::init();
    let result = call(
        "rgb_to_hsv",
        &[
            value::str_alloc("red".to_string()),
            value::float_new(0.0),
            value::float_new(0.0),
        ],
    );
    assert_eq!(result, NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    assert_eq!(
        value::to_string(exc::pending_value()),
        "must be real number, not str"
    );
}
