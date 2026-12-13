//! `statistics`: the native numeric aggregations (`mean`, `fmean`, `median`,
//! `pstdev`, `stdev`) over lists, tuples, ranges and bytes.

use super::ModuleDef;
use super::*;

use crate::exc::{self, TYPE_ERROR, VALUE_ERROR};
use crate::value::{self, Num};

fn statistics_error(message: &str) -> i64 {
    exc::raise_with_message(VALUE_ERROR, message)
}

fn statistic_number(v: i64) -> Result<f64, i64> {
    match value::num_of(v) {
        Some(Num::Int(integer)) => Ok(integer as f64),
        Some(Num::Float(float)) => Ok(float),
        None => Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!("data must be numeric, not {}", value::type_name(v)),
        )),
    }
}

/// Materialises the numeric view of a `list`, `tuple`, `range` or `bytes`.
fn statistics_values(data: i64) -> Result<Vec<f64>, i64> {
    if let Some(items) = value::as_list(data) {
        return items.iter().map(|&item| statistic_number(item)).collect();
    }
    if let Some(items) = value::as_tuple(data) {
        return items.iter().map(|&item| statistic_number(item)).collect();
    }
    if let Some(bytes) = value::as_bytes(data) {
        return Ok(bytes.iter().map(|&byte| byte as f64).collect());
    }
    if let Some((start, stop, step)) = value::as_range(data) {
        let mut values = Vec::new();
        let mut current = start as i128;
        let stop = stop as i128;
        let step = step as i128;
        while (step > 0 && current < stop) || (step < 0 && current > stop) {
            values.push(current as f64);
            current += step;
        }
        return Ok(values);
    }
    Err(exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "data must be a list, tuple, range or bytes, not {}",
            value::type_name(data)
        ),
    ))
}

fn statistics_mean(data: i64, function: &str) -> i64 {
    let values = match statistics_values(data) {
        Ok(values) => values,
        Err(err) => return err,
    };
    if values.is_empty() {
        return statistics_error(&format!("{function} requires at least one data point"));
    }
    let sum: f64 = values.iter().sum();
    value::float_new(sum / values.len() as f64)
}

fn statistics_median(data: i64) -> i64 {
    let mut values = match statistics_values(data) {
        Ok(values) => values,
        Err(err) => return err,
    };
    if values.is_empty() {
        return statistics_error("median requires at least one data point");
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let middle = values.len() / 2;
    let median = if values.len() % 2 == 1 {
        values[middle]
    } else {
        (values[middle - 1] + values[middle]) / 2.0
    };
    value::float_new(median)
}

fn statistics_deviation(data: i64, sample: bool) -> i64 {
    let function = if sample { "stdev" } else { "pstdev" };
    let values = match statistics_values(data) {
        Ok(values) => values,
        Err(err) => return err,
    };
    if values.is_empty() {
        return statistics_error(&format!("{function} requires at least one data point"));
    }
    if sample && values.len() < 2 {
        return statistics_error("stdev requires at least two data points");
    }
    let count = values.len() as f64;
    let mean = values.iter().sum::<f64>() / count;
    let squared: f64 = values.iter().map(|value| (*value - mean).powi(2)).sum();
    let divisor = if sample { count - 1.0 } else { count };
    value::float_new((squared / divisor).sqrt())
}

/// Acklam's rational approximation to the inverse of the standard normal CDF,
/// with one Halley refinement step.
fn standard_normal_inv_cdf(p: f64) -> f64 {
    const A: [f64; 6] = [
        -3.969683028665376e+01,
        2.209460984245205e+02,
        -2.759285104469687e+02,
        1.38357751867269e+02,
        -3.066479806614716e+01,
        2.506628277459239e+00,
    ];
    const B: [f64; 5] = [
        -5.447609879822406e+01,
        1.615858368580409e+02,
        -1.556989798598866e+02,
        6.680131188771972e+01,
        -1.328068155288572e+01,
    ];
    const C: [f64; 6] = [
        -7.784894002430293e-03,
        -3.223964580411365e-01,
        -2.400758277161838e+00,
        -2.549732539343734e+00,
        4.374664141464968e+00,
        2.938163982698783e+00,
    ];
    const D: [f64; 4] = [
        7.784695709041462e-03,
        3.224671290700398e-01,
        2.445134137142996e+00,
        3.754408661907416e+00,
    ];
    const P_LOW: f64 = 0.02425;
    const P_HIGH: f64 = 1.0 - P_LOW;
    if p <= 0.0 || p >= 1.0 {
        return f64::NAN;
    }
    let x = if p < P_LOW {
        let q = (-2.0 * p.ln()).sqrt();
        (((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q + C[5])
            / ((((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q + 1.0)
    } else if p <= P_HIGH {
        let q = p - 0.5;
        let r = q * q;
        (((((A[0] * r + A[1]) * r + A[2]) * r + A[3]) * r + A[4]) * r + A[5]) * q
            / (((((B[0] * r + B[1]) * r + B[2]) * r + B[3]) * r + B[4]) * r + 1.0)
    } else {
        let q = (-2.0 * (1.0 - p).ln()).sqrt();
        -(((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q + C[5])
            / ((((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q + 1.0)
    };
    // One Halley step sharpens the approximation to near machine precision.
    let e = 0.5 * erfc_x(-x / std::f64::consts::SQRT_2) - p;
    let u = e * (2.0 * std::f64::consts::PI).sqrt() * (x * x / 2.0).exp();
    x - u / (1.0 + x * u / 2.0)
}

/// `erfc` without libm's name clash with the runtime's own helper namespace.
fn erfc_x(value: f64) -> f64 {
    // `erfc(x) = 1 - erf(x)`; the standard library's `erf` is available via
    // libm, which the runtime already links.
    libm::erfc(value)
}

fn statistics_normal_inv_cdf(args: &[i64]) -> i64 {
    let mut values = [0.0f64; 3];
    for (slot, &arg) in values.iter_mut().zip(args.iter().take(3)) {
        match statistic_number(arg) {
            Ok(number) => *slot = number,
            Err(err) => return err,
        }
    }
    let [p, mu, sigma] = values;
    let x = standard_normal_inv_cdf(p);
    value::float_new(mu + x * sigma)
}

fn statistics_call(function: &str, args: &[i64]) -> i64 {
    match function {
        "mean" => statistics_mean(args[0], "mean"),
        "fmean" => statistics_mean(args[0], "fmean"),
        "median" => statistics_median(args[0]),
        "pstdev" => statistics_deviation(args[0], false),
        "stdev" => statistics_deviation(args[0], true),
        "_normal_dist_inv_cdf" => statistics_normal_inv_cdf(args),
        _ => missing_attribute("statistics", function),
    }
}

pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(statistics_call),
    ..ModuleDef::EMPTY
};
