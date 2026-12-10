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

fn statistics_call(function: &str, args: &[i64]) -> i64 {
    match function {
        "mean" => statistics_mean(args[0], "mean"),
        "fmean" => statistics_mean(args[0], "fmean"),
        "median" => statistics_median(args[0]),
        "pstdev" => statistics_deviation(args[0], false),
        "stdev" => statistics_deviation(args[0], true),
        _ => missing_attribute("statistics", function),
    }
}

pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(statistics_call),
    ..ModuleDef::EMPTY
};
