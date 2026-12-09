//! `colorsys` stdlib module spec.

use super::super::prelude::*;

/// `colorsys`: conversions between RGB and the YIQ/HLS/HSV colour spaces.
/// Every entry takes three components and returns a three-tuple.
pub static COLORSYS: ModuleSpec = ModuleSpec {
    name: "colorsys",
    functions: &[
        f("rgb_to_yiq", 3, 3, Type::Tuple),
        f("yiq_to_rgb", 3, 3, Type::Tuple),
        f("rgb_to_hls", 3, 3, Type::Tuple),
        f("hls_to_rgb", 3, 3, Type::Tuple),
        f("rgb_to_hsv", 3, 3, Type::Tuple),
        f("hsv_to_rgb", 3, 3, Type::Tuple),
    ],
    constants: &[
        // The rational factors CPython's `colorsys` keeps at module scope.
        c("ONE_THIRD", Type::Float),
        c("ONE_SIXTH", Type::Float),
        c("TWO_THIRD", Type::Float),
    ],
};
