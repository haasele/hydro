//! `random` / `_random`: the module-level generator, its `Random` class proxy
//! and the OS-backed `SystemRandom` surface.
//!
//! The generator itself is a native `RandomState`; the module-level functions
//! share one seeded instance and `Random(...)` builds a fresh one. `Random` and
//! `SystemRandom` are exposed as cached proxy instances whose class carries the
//! generator methods, because a class value cannot construct the native
//! generator through the generic instance path.

use super::ModuleDef;
use super::*;

mod specs;

// random

/// Global generator behind the module-level `random` functions. Seeded from
/// the environment on first use.
static GLOBAL_RANDOM: LazyLock<value::RandomState> = LazyLock::new(value::RandomState::new);

fn random_type_error(message: &str) -> i64 {
    exc::raise_with_message(TYPE_ERROR, message)
}

/// Converts a `random` seed (`int`, `float` or `None`) to 64 bits.
fn seed_u64(v: i64) -> Result<u64, i64> {
    if let Some(integer) = value::as_integer(v) {
        return Ok(integer as u64);
    }
    if let Some(float) = value::as_float(v) {
        return Ok(float.to_bits());
    }
    Err(random_type_error(
        "The only supported seed types are: int, float, None",
    ))
}

/// Integer argument of the fixed-width operations (`getrandbits`, `sample`,
/// `randbytes`); non-integers report a pending `TypeError`.
fn random_int_arg(v: i64) -> Result<i64, i64> {
    value::as_integer(v).ok_or_else(|| {
        random_type_error(&format!(
            "'{}' object cannot be interpreted as an integer",
            value::type_name(v)
        ))
    })
}

/// An integer argument of `randrange`/`randint`: tagged values stay on the
/// `i64` fast path, wider values keep their arbitrary precision.
enum RandomIndex {
    Small(i64),
    Big(BigInt),
}

impl RandomIndex {
    fn small(&self) -> Option<i64> {
        match self {
            RandomIndex::Small(value) => Some(*value),
            RandomIndex::Big(_) => None,
        }
    }

    fn to_bigint(&self) -> BigInt {
        match self {
            RandomIndex::Small(value) => BigInt::from(*value),
            RandomIndex::Big(value) => value.clone(),
        }
    }
}

fn random_index_arg(v: i64) -> Result<RandomIndex, i64> {
    if let Some(integer) = value::as_integer(v) {
        return Ok(RandomIndex::Small(integer));
    }
    if let Some(integer) = value::as_bigint(v) {
        return Ok(RandomIndex::Big(integer.clone()));
    }
    Err(random_type_error(&format!(
        "'{}' object cannot be interpreted as an integer",
        value::type_name(v)
    )))
}

fn random_empty_range(start: i64, stop: i64, step: i64) -> i64 {
    exc::raise_with_message(
        VALUE_ERROR,
        &format!("empty range for randrange() ({start}, {stop}, {step})"),
    )
}

fn random_empty_range_big(start: &BigInt, stop: &BigInt, step: &BigInt) -> i64 {
    exc::raise_with_message(
        VALUE_ERROR,
        &format!("empty range for randrange() ({start}, {stop}, {step})"),
    )
}

/// Draws a uniform offset in `0..width` for a width that may equal `2^64`.
fn random_offset(rng: &value::RandomState, width: i128) -> u64 {
    if width > u64::MAX as i128 {
        // The only representable width above `u64::MAX` is `2^64`; every
        // 64-bit draw covers it exactly once.
        rng.next_u64()
    } else {
        rng.below(width as u64)
    }
}

/// Uniform integer in `0..width` for a positive arbitrary-precision width.
///
/// Rejection-samples `width.bits()` random bits from the generator, masking
/// the excess high bits, so each attempt is uniform below the next power of
/// two and accepted values stay unbiased.
fn random_big_below(rng: &value::RandomState, width: &BigInt) -> BigInt {
    debug_assert!(width.sign() == Sign::Plus);
    // A positive value has one bit exactly when it is 1.
    if width.bits() <= 1 {
        return BigInt::from(0);
    }
    let bits = width.bits();
    let mut limbs = Vec::with_capacity((bits as usize).div_ceil(32));
    loop {
        limbs.clear();
        let mut remaining = bits as usize;
        while remaining > 0 {
            let draw = rng.next_u64();
            let take = remaining.min(64);
            let chunk = if take == 64 {
                draw
            } else {
                draw & ((1u64 << take) - 1)
            };
            limbs.push(chunk as u32);
            if take > 32 {
                limbs.push((chunk >> 32) as u32);
            }
            remaining -= take;
        }
        let candidate = BigInt::from_slice(Sign::Plus, &limbs);
        if candidate.cmp(width).is_lt() {
            return candidate;
        }
    }
}

/// Floored integer division (`//`); `BigInt`'s operator truncates toward zero.
fn floor_div(numerator: &BigInt, denominator: &BigInt) -> BigInt {
    let quotient = numerator / denominator;
    let remainder = numerator % denominator;
    if remainder.sign() != Sign::NoSign && remainder.sign() != denominator.sign() {
        quotient - 1
    } else {
        quotient
    }
}

/// Encodes an arbitrary-precision integer result, tagging it when it fits.
fn encode_bigint(number: BigInt) -> i64 {
    match i64::try_from(&number) {
        Ok(small) => encode_i64(small),
        Err(_) => value::bigint_new(number),
    }
}

/// Encodes an `i64` result, promoting values that do not fit the 61-bit
/// tagged immediate (2^60..i64::MAX) to a BigInt instead of overflowing.
fn encode_i64(number: i64) -> i64 {
    value::encode_int(number).unwrap_or_else(|| value::bigint_new(BigInt::from(number)))
}

fn random_randint(rng: &value::RandomState, args: &[i64]) -> i64 {
    let low = match random_index_arg(args[0]) {
        Ok(value) => value,
        Err(err) => return err,
    };
    let high = match random_index_arg(args[1]) {
        Ok(value) => value,
        Err(err) => return err,
    };
    if let (Some(low), Some(high)) = (low.small(), high.small()) {
        if low > high {
            return random_empty_range(low, high, 1);
        }
        let width = high as i128 - low as i128 + 1;
        let offset = random_offset(rng, width) as i128;
        return encode_i64((low as i128 + offset) as i64);
    }
    let low = low.to_bigint();
    let high = high.to_bigint();
    if low > high {
        return random_empty_range_big(&low, &high, &BigInt::from(1));
    }
    // `randint(a, b)` is `randrange(a, b + 1)`; `b + 1` may leave `i64`.
    match random_randrange_big(rng, &low, &(high + BigInt::from(1)), &BigInt::from(1)) {
        Ok(drawn) => encode_bigint(drawn),
        Err(err) => err,
    }
}

/// `randrange(start, stop, step)` for arbitrary-precision bounds.
fn random_randrange_big(
    rng: &value::RandomState,
    start: &BigInt,
    stop: &BigInt,
    step: &BigInt,
) -> Result<BigInt, i64> {
    if step.sign() == Sign::NoSign {
        return Err(exc::raise_with_message(
            VALUE_ERROR,
            "randrange() arg 3 must not be zero",
        ));
    }
    let width = stop - start;
    let adjusted = if step.sign() == Sign::Plus {
        width + step - BigInt::from(1)
    } else {
        width + step + BigInt::from(1)
    };
    let count = floor_div(&adjusted, step);
    if count.sign() != Sign::Plus {
        return Err(random_empty_range_big(start, stop, step));
    }
    let offset = random_big_below(rng, &count);
    Ok(start + step * offset)
}

fn random_randrange(rng: &value::RandomState, args: &[i64]) -> i64 {
    let mut values = Vec::with_capacity(args.len());
    for &arg in args {
        match random_index_arg(arg) {
            Ok(value) => values.push(value),
            Err(err) => return err,
        }
    }
    let zero = RandomIndex::Small(0);
    let one = RandomIndex::Small(1);
    let (start, stop, step) = match values.as_slice() {
        [stop] => (&zero, stop, &one),
        [start, stop] => (start, stop, &one),
        [start, stop, step] => (start, stop, step),
        _ => return random_type_error("randrange() received an invalid argument count"),
    };
    if let (Some(start), Some(stop), Some(step)) = (start.small(), stop.small(), step.small()) {
        return random_randrange_small(rng, start, stop, step);
    }
    let start = start.to_bigint();
    let stop = stop.to_bigint();
    let step = step.to_bigint();
    match random_randrange_big(rng, &start, &stop, &step) {
        Ok(drawn) => encode_bigint(drawn),
        Err(err) => err,
    }
}

/// `randrange` for bounds that fit `i64`; the width is computed in `i128` so
/// the full `i64` span stays representable.
fn random_randrange_small(rng: &value::RandomState, start: i64, stop: i64, step: i64) -> i64 {
    if step == 0 {
        return exc::raise_with_message(VALUE_ERROR, "randrange() arg 3 must not be zero");
    }
    let start = start as i128;
    let stop = stop as i128;
    let step = step as i128;
    let width = if step > 0 {
        (stop - start + step - 1) / step
    } else {
        (stop - start + step + 1) / step
    };
    if width <= 0 {
        return random_empty_range(start as i64, stop as i64, step as i64);
    }
    let offset = random_offset(rng, width) as i128;
    encode_i64((start + step * offset) as i64)
}

fn random_choice(rng: &value::RandomState, sequence: i64) -> i64 {
    if let Some(items) = value::as_list(sequence) {
        if items.is_empty() {
            return exc::raise_with_message(INDEX_ERROR, "Cannot choose from an empty sequence");
        }
        let index = rng.below(items.len() as u64) as usize;
        return items[index];
    }
    if let Some(items) = value::as_tuple(sequence) {
        if items.is_empty() {
            return exc::raise_with_message(INDEX_ERROR, "Cannot choose from an empty sequence");
        }
        let index = rng.below(items.len() as u64) as usize;
        return items[index];
    }
    if let Some(text) = value::as_str(sequence) {
        let count = text.chars().count();
        if count == 0 {
            return exc::raise_with_message(INDEX_ERROR, "Cannot choose from an empty sequence");
        }
        let index = rng.below(count as u64) as usize;
        let picked = text.chars().nth(index).unwrap_or('\0').to_string();
        return value::str_alloc(picked);
    }
    if let Some(bytes) = value::as_bytes(sequence) {
        if bytes.is_empty() {
            return exc::raise_with_message(INDEX_ERROR, "Cannot choose from an empty sequence");
        }
        let index = rng.below(bytes.len() as u64) as usize;
        return encode_int(bytes[index] as i64);
    }
    random_type_error(&format!(
        "choice() argument must be a sequence, not {}",
        value::type_name(sequence)
    ))
}

fn random_shuffle(rng: &value::RandomState, sequence: i64) -> i64 {
    let Some(mut items) = value::list_items_mut(sequence) else {
        return random_type_error(&format!(
            "shuffle() argument must be a list, not {}",
            value::type_name(sequence)
        ));
    };
    let len = items.len();
    for index in (1..len).rev() {
        let other = rng.below(index as u64 + 1) as usize;
        items.swap(index, other);
    }
    NONE
}

fn random_uniform(rng: &value::RandomState, args: &[i64]) -> i64 {
    let low = match number(args[0]) {
        Ok(v) => v,
        Err(err) => return err,
    };
    let high = match number(args[1]) {
        Ok(v) => v,
        Err(err) => return err,
    };
    value::float_new(low + (high - low) * rng.next_f64())
}

/// Optional `mu`/`sigma` argument: omitted (or keyword-padded `None`) uses
/// CPython's default; anything else follows the number protocol.
fn random_normal_argument(args: &[i64], index: usize, default: f64) -> Result<f64, i64> {
    match args.get(index).copied() {
        None | Some(NONE) => Ok(default),
        Some(argument) => number(argument),
    }
}

/// `random.gauss(mu=0.0, sigma=1.0)`: Box-Muller (Lambert Meertens' corrected
/// form). `x` and `1 - y` are the two uniforms; `cos(2*pi*x)` times the
/// radial factor is a standard normal draw scaled by `sigma`.
fn random_gauss(rng: &value::RandomState, args: &[i64]) -> i64 {
    let mu = match random_normal_argument(args, 0, 0.0) {
        Ok(mu) => mu,
        Err(err) => return err,
    };
    let sigma = match random_normal_argument(args, 1, 1.0) {
        Ok(sigma) => sigma,
        Err(err) => return err,
    };
    let x2pi = rng.next_f64() * std::f64::consts::TAU;
    let g2rad = (-2.0 * (1.0 - rng.next_f64()).ln()).sqrt();
    let z = x2pi.cos() * g2rad;
    value::float_new(mu + z * sigma)
}

/// `random.normalvariate(mu=0.0, sigma=1.0)`: the Kinderman-Monahan ratio of
/// uniforms method, the same generator CPython uses.
fn random_normalvariate(rng: &value::RandomState, args: &[i64]) -> i64 {
    let mu = match random_normal_argument(args, 0, 0.0) {
        Ok(mu) => mu,
        Err(err) => return err,
    };
    let sigma = match random_normal_argument(args, 1, 1.0) {
        Ok(sigma) => sigma,
        Err(err) => return err,
    };
    // CPython's `NV_MAGICCONST = 4 * exp(-0.5) / sqrt(2)`.
    const NV_MAGICCONST: f64 = 1.715_527_769_921_413_5;
    loop {
        let u1 = rng.next_f64();
        let u2 = 1.0 - rng.next_f64();
        let z = NV_MAGICCONST * (u1 - 0.5) / u2;
        let zz = z * z / 4.0;
        if zz <= -u2.ln() {
            return value::float_new(mu + z * sigma);
        }
    }
}

/// Mirrors `ops::MAX_BIGINT_BITS` (8 Mibit, ~1 MiB of magnitude) so a random
/// draw cannot allocate integers the rest of the runtime refuses to produce.
const MAX_GETRANDBITS: i64 = 1 << 23;

fn random_getrandbits(rng: &value::RandomState, arg: i64) -> i64 {
    let bits = match random_int_arg(arg) {
        Ok(v) => v,
        Err(err) => return err,
    };
    if bits < 0 {
        return exc::raise_with_message(VALUE_ERROR, "number of bits must be non-negative");
    }
    if bits == 0 {
        return encode_int(0);
    }
    if bits > MAX_GETRANDBITS {
        return exc::raise_with_message(
            OVERFLOW_ERROR,
            "getrandbits() result exceeds the maximum integer size",
        );
    }
    // Draw independent 64-bit SplitMix64 words and assemble little-endian
    // 32-bit limbs; the final limb is masked to the exact requested width.
    let mut digits = Vec::with_capacity((bits as usize).div_ceil(32));
    let mut remaining = bits as usize;
    while remaining > 0 {
        let draw = rng.next_u64();
        let take = remaining.min(64);
        let chunk = if take == 64 {
            draw
        } else {
            draw & ((1u64 << take) - 1)
        };
        digits.push(chunk as u32);
        if take > 32 {
            digits.push((chunk >> 32) as u32);
        }
        remaining -= take;
    }
    value::bigint_new(BigInt::from_slice(Sign::Plus, &digits))
}

/// Population backing `random.sample`: list/tuple/bytes elements are already
/// Hydro values, while strings must allocate one string per selected char.
enum SampleSource {
    Values(Vec<i64>),
    Chars(Vec<char>),
}

impl SampleSource {
    fn len(&self) -> usize {
        match self {
            SampleSource::Values(items) => items.len(),
            SampleSource::Chars(chars) => chars.len(),
        }
    }
}

/// `sample(population, k)`: `k` distinct elements as a list. The pool is
/// scanned with a partial Fisher-Yates shuffle over indices, so the draw uses
/// exactly `k` random numbers.
fn random_sample(rng: &value::RandomState, args: &[i64]) -> i64 {
    let population = args[0];
    let source = if let Some(items) = value::as_list(population) {
        SampleSource::Values(items.to_vec())
    } else if let Some(items) = value::as_tuple(population) {
        SampleSource::Values(items.to_vec())
    } else if let Some(text) = value::as_str(population) {
        SampleSource::Chars(text.chars().collect())
    } else if let Some(bytes) = value::as_bytes(population) {
        SampleSource::Values(
            bytes
                .iter()
                .map(|byte| encode_int(i64::from(*byte)))
                .collect(),
        )
    } else {
        return random_type_error(&format!(
            "Population must be a sequence, not {}",
            value::type_name(population)
        ));
    };
    let count = match random_int_arg(args[1]) {
        Ok(count) => count,
        Err(err) => return err,
    };
    let len = source.len();
    if count < 0 || count as usize > len {
        return exc::raise_with_message(
            VALUE_ERROR,
            "Sample larger than population or is negative",
        );
    }
    let count = count as usize;
    let mut indices: Vec<usize> = (0..len).collect();
    for slot in 0..count {
        let picked = slot + rng.below((len - slot) as u64) as usize;
        indices.swap(slot, picked);
    }
    let result = value::list_new(Vec::new());
    let roots = crate::heap::root_values(&[result]);
    for &index in &indices[..count] {
        let item = match &source {
            SampleSource::Values(items) => items[index],
            SampleSource::Chars(chars) => value::str_alloc(chars[index].to_string()),
        };
        container::list_append(result, item);
    }
    crate::heap::release_roots(roots);
    result
}

/// Population backing `choices`: the sequences CPython can index.
///
/// `range` stays lazy so a huge population never materialises; only the `k`
/// selected elements are produced.
enum ChoicesSource {
    Values(Vec<i64>),
    Chars(Vec<char>),
    Range { start: i64, step: i64, len: usize },
}

impl ChoicesSource {
    fn len(&self) -> usize {
        match self {
            ChoicesSource::Values(items) => items.len(),
            ChoicesSource::Chars(chars) => chars.len(),
            ChoicesSource::Range { len, .. } => *len,
        }
    }

    fn get(&self, index: usize) -> i64 {
        match self {
            ChoicesSource::Values(items) => items[index],
            ChoicesSource::Chars(chars) => value::str_alloc(chars[index].to_string()),
            ChoicesSource::Range { start, step, .. } => {
                let offset = i128::from(*start) + i128::from(*step) * index as i128;
                match i64::try_from(offset) {
                    Ok(number) => encode_i64(number),
                    Err(_) => value::bigint_new(BigInt::from(offset)),
                }
            }
        }
    }
}

/// `len(population)`-compatible conversion for `choices`. Non-sequences raise
/// CPython's `TypeError` from `len()`.
fn choices_source(population: i64) -> Result<ChoicesSource, i64> {
    if let Some(items) = value::as_list(population) {
        return Ok(ChoicesSource::Values(items.to_vec()));
    }
    if let Some(items) = value::as_tuple(population) {
        return Ok(ChoicesSource::Values(items.to_vec()));
    }
    if let Some(text) = value::as_str(population) {
        return Ok(ChoicesSource::Chars(text.chars().collect()));
    }
    if let Some(bytes) = value::as_bytes(population) {
        return Ok(ChoicesSource::Values(
            bytes
                .iter()
                .map(|byte| encode_int(i64::from(*byte)))
                .collect(),
        ));
    }
    if let Some((start, stop, step)) = value::as_range(population) {
        let (start, stop, step) = (i128::from(start), i128::from(stop), i128::from(step));
        let len = if step > 0 {
            if start >= stop {
                0
            } else {
                (stop - start + step - 1) / step
            }
        } else if step < 0 {
            if start <= stop {
                0
            } else {
                (start - stop + (-step) - 1) / (-step)
            }
        } else {
            return Err(exc::raise_with_message(
                VALUE_ERROR,
                "range() arg 3 must not be zero",
            ));
        };
        let len = usize::try_from(len).unwrap_or(usize::MAX);
        return Ok(ChoicesSource::Range {
            start: i64::try_from(start).unwrap_or(0),
            step: i64::try_from(step).unwrap_or(1),
            len,
        });
    }
    Err(random_type_error(&format!(
        "object of type '{}' has no len()",
        value::type_name(population)
    )))
}

/// One numeric weight (`int`, `bool`, `float` or a `Fraction`, which this
/// runtime stores as a float value).
fn choices_weight(item: i64) -> Result<f64, i64> {
    if let Some(number) = value::as_float(item) {
        return Ok(number);
    }
    if let Some(number) = value::as_integer(item) {
        return Ok(number as f64);
    }
    Err(random_type_error(&format!(
        "'{}' object cannot be interpreted as a number",
        value::type_name(item)
    )))
}

/// Materialises an iterable of weights, rejecting non-numerics with `TypeError`.
fn choices_weights(source: i64) -> Result<Vec<f64>, i64> {
    if let Some(items) = value::as_list(source) {
        return items.iter().map(|&item| choices_weight(item)).collect();
    }
    if let Some(items) = value::as_tuple(source) {
        return items.iter().map(|&item| choices_weight(item)).collect();
    }
    if let Some((start, stop, step)) = value::as_range(source) {
        let mut out = Vec::new();
        let mut current = i128::from(start);
        let (stop, step) = (i128::from(stop), i128::from(step));
        while (step > 0 && current < stop) || (step < 0 && current > stop) {
            let Ok(number) = i64::try_from(current) else {
                return Err(exc::raise_with_message(
                    OVERFLOW_ERROR,
                    "weight exceeds the supported range",
                ));
            };
            out.push(number as f64);
            current += step;
        }
        return Ok(out);
    }
    let iterator = iter::iter_new(source);
    if exc::pending() {
        let _ = exc::clear();
        return Err(random_type_error(&format!(
            "'{}' object is not iterable",
            value::type_name(source)
        )));
    }
    let mut out = Vec::new();
    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            return Err(NONE);
        }
        if status == 0 {
            break;
        }
        out.push(choices_weight(item)?);
    }
    Ok(out)
}

/// `operator.index`-style conversion for `k`: exact integers pass, objects go
/// through `__index__`, floats and other types raise `TypeError`.
fn choices_count(value: i64) -> Result<i64, i64> {
    if let Some(count) = value::as_integer(value) {
        return Ok(count);
    }
    let index = crate::core::methods::call(value, b"__index__".as_ptr(), 9, 0, std::ptr::null());
    if exc::pending() {
        if exc::pending_tag() == ATTRIBUTE_ERROR as i64 {
            let _ = exc::clear();
        } else {
            let error = exc::pending_value();
            let _ = exc::clear();
            return Err(exc::raise_value(error));
        }
    } else if let Some(count) = value::as_integer(index) {
        return Ok(count);
    }
    Err(random_type_error(&format!(
        "'{}' object cannot be interpreted as an integer",
        value::type_name(value)
    )))
}

/// Index of `x` in the non-decreasing `cumulative` weights over `[0, hi)`,
/// like `bisect.bisect_right(cumulative, x, 0, hi)`.
fn choices_bisect(cumulative: &[f64], x: f64, hi: usize) -> usize {
    let mut low = 0usize;
    let mut high = hi;
    while low < high {
        let middle = (low + high) / 2;
        if x < cumulative[middle] {
            high = middle;
        } else {
            low = middle + 1;
        }
    }
    low
}

/// `choices(population, weights=None, *, cum_weights=None, k=1)`.
///
/// `weights` are accumulated into cumulative totals; `cum_weights` are used
/// as given. Both must match the population length and have a finite positive
/// total, which is what CPython validates before drawing.
fn random_choices(
    rng: &value::RandomState,
    population: i64,
    weights: i64,
    cum_weights: i64,
    k: i64,
) -> i64 {
    let source = match choices_source(population) {
        Ok(source) => source,
        Err(err) => return err,
    };
    let count = match choices_count(k) {
        Ok(count) => count,
        Err(err) => return err,
    };
    let len = source.len();
    if len == 0 {
        return exc::raise_with_message(INDEX_ERROR, "Cannot choose from an empty sequence");
    }
    let cumulative = if cum_weights != NONE {
        if weights != NONE {
            return exc::raise_with_message(
                TYPE_ERROR,
                "Cannot specify both weights and cumulative weights",
            );
        }
        match choices_weights(cum_weights) {
            Ok(values) => values,
            Err(err) => return err,
        }
    } else if weights != NONE {
        match choices_weights(weights) {
            Ok(values) => {
                let mut running = 0.0f64;
                values
                    .into_iter()
                    .map(|weight| {
                        running += weight;
                        running
                    })
                    .collect()
            }
            Err(err) => return err,
        }
    } else {
        // Uniform choice: `population[floor(random() * n)]`, clamped so a
        // float rounding at 1.0 cannot index past the end.
        let result = value::list_new(Vec::new());
        let roots = heap::root_values(&[result]);
        for _ in 0..count.max(0) {
            let mut index = (rng.next_f64() * len as f64) as usize;
            if index >= len {
                index = len - 1;
            }
            let item = source.get(index);
            let item_roots = heap::root_values(&[item]);
            container::list_append(result, item);
            heap::release_roots(item_roots);
        }
        heap::release_roots(roots);
        return result;
    };
    if cumulative.len() != len {
        return exc::raise_with_message(
            VALUE_ERROR,
            "The number of weights does not match the population",
        );
    }
    let total = cumulative[cumulative.len() - 1];
    if !total.is_finite() {
        return exc::raise_with_message(VALUE_ERROR, "Total of weights must be finite");
    }
    if total <= 0.0 {
        return exc::raise_with_message(VALUE_ERROR, "Total of weights must be greater than zero");
    }
    let result = value::list_new(Vec::new());
    let roots = heap::root_values(&[result]);
    for _ in 0..count.max(0) {
        let mut x = rng.next_f64() * total;
        // Subnormal weights can round the product up to the total; clamping
        // keeps the search inside the population like CPython's `hi = n - 1`.
        if x >= total {
            x = total;
        }
        let index = choices_bisect(&cumulative, x, len - 1);
        let item = source.get(index.min(len - 1));
        let item_roots = heap::root_values(&[item]);
        container::list_append(result, item);
        heap::release_roots(item_roots);
    }
    heap::release_roots(roots);
    result
}

/// Keyword-aware `choices`: the generic binder filled `population`/`weights`
/// into their positional slots and left the keyword-only names here.
fn random_choices_keywords(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let population = args.first().copied().unwrap_or(NONE);
    let weights = args.get(1).copied().unwrap_or(NONE);
    let mut cum_weights = NONE;
    let mut cum_supplied = false;
    let mut k = encode_int(1);
    for (name, item) in keywords {
        match name.as_str() {
            "cum_weights" => {
                if cum_supplied {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "choices() got multiple values for argument 'cum_weights'",
                    );
                }
                cum_weights = *item;
                cum_supplied = true;
            }
            "k" => k = *item,
            "population" | "weights" => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("choices() got multiple values for argument '{name}'"),
                )
            }
            other => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("choices() got an unexpected keyword argument '{other}'"),
                )
            }
        }
    }
    random_choices(&GLOBAL_RANDOM, population, weights, cum_weights, k)
}

/// Shared implementation of the module-level functions and `Random` methods.
/// `seed` without an argument and `seed(None)` reseed from entropy; a
/// `SystemRandom` receiver ignores every seed.
fn random_operation(rng: &value::RandomState, function: &str, args: &[i64]) -> i64 {
    match function {
        "seed" => {
            if rng.is_os_backed() {
                return NONE;
            }
            match args.first().copied() {
                None => rng.reset_entropy(),
                Some(seed) if seed == NONE => rng.reset_entropy(),
                Some(seed) => match seed_u64(seed) {
                    Ok(seed) => rng.reset(seed),
                    Err(err) => return err,
                },
            }
            NONE
        }
        "random" => value::float_new(rng.next_f64()),
        "randint" => random_randint(rng, args),
        "randrange" => random_randrange(rng, args),
        "choice" => random_choice(rng, args[0]),
        "uniform" => random_uniform(rng, args),
        "gauss" => random_gauss(rng, args),
        "normalvariate" => random_normalvariate(rng, args),
        "shuffle" => random_shuffle(rng, args[0]),
        "getrandbits" => random_getrandbits(rng, args[0]),
        "sample" => random_sample(rng, args),
        // `choices(population, weights=None, *, cum_weights=None, k=1)`: the
        // keyword-only slots are `None` on the positional path.
        "choices" => random_choices(
            rng,
            args[0],
            args.get(1).copied().unwrap_or(NONE),
            NONE,
            encode_int(1),
        ),
        // `randbytes(n)`.
        "randbytes" => system_randbytes(rng, args.first().copied().unwrap_or(NONE)),
        _ => missing_attribute("random", function),
    }
}

/// Cached proxy value for `random.Random`.
///
/// CPython's `Random` is a class, so `Random.getrandbits` is a real attribute
/// Cached OS-backed generator shared by the `SystemRandom` proxy. The
/// registry keeps it alive for the collector.
fn system_random_state() -> i64 {
    const KEY: &str = "random.SystemRandom.state";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let state = value::random_new_os();
    globals::registry_set(KEY, state);
    state
}

/// `random.SystemRandom`: a cached proxy instance whose class carries the
/// generator methods and whose bodies dispatch to [`system_random_state`]
/// (never the module-level PRNG).
fn random_system_proxy() -> i64 {
    const KEY: &str = "random.SystemRandom.proxy";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let names: [(&str, &'static str); 15] = [
        ("__call__", "SystemRandom.__call__"),
        ("getrandbits", "SystemRandom.getrandbits"),
        ("random", "SystemRandom.random"),
        ("seed", "SystemRandom.seed"),
        ("randint", "SystemRandom.randint"),
        ("randrange", "SystemRandom.randrange"),
        ("choice", "SystemRandom.choice"),
        ("uniform", "SystemRandom.uniform"),
        ("gauss", "SystemRandom.gauss"),
        ("normalvariate", "SystemRandom.normalvariate"),
        ("shuffle", "SystemRandom.shuffle"),
        ("sample", "SystemRandom.sample"),
        ("_randbelow", "SystemRandom._randbelow"),
        ("randbytes", "SystemRandom.randbytes"),
        ("choices", "SystemRandom.choices"),
    ];
    let methods: Vec<(String, i64)> = names
        .iter()
        .map(|&(name, qualified)| {
            (
                name.to_string(),
                value::native_function_new("random", qualified, usize::MAX),
            )
        })
        .collect();
    let method_values: Vec<i64> = methods.iter().map(|(_, function)| *function).collect();
    let method_roots = heap::root_values(&method_values);
    let class = value::class_new("SystemRandom".to_string(), NONE, methods);
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    let proxy = value::instance_new(class);
    let proxy_roots = heap::root_values(std::slice::from_ref(&proxy));
    globals::registry_set(KEY, proxy);
    heap::release_roots(proxy_roots);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    proxy
}

/// `n` bytes from the OS-backed generator (`SystemRandom.randbytes`).
fn system_randbytes(rng: &value::RandomState, arg: i64) -> i64 {
    let count = match random_int_arg(arg) {
        Ok(count) => count,
        Err(err) => return err,
    };
    if count < 0 {
        return exc::raise_with_message(VALUE_ERROR, "number of bytes must be positive");
    }
    let count = count as usize;
    if count > 1 << 20 {
        return exc::raise_with_message(
            OVERFLOW_ERROR,
            "randbytes() result exceeds the maximum size",
        );
    }
    let mut bytes = Vec::with_capacity(count);
    while bytes.len() < count {
        bytes.extend_from_slice(&rng.next_u64().to_le_bytes());
    }
    bytes.truncate(count);
    value::bytes_new(bytes)
}

/// `SystemRandom._randbelow(n)`: a uniform draw in `0..n` from OS entropy.
fn system_randbelow(rng: &value::RandomState, arg: i64) -> i64 {
    let Some(bound) = value::to_bigint(arg) else {
        return exc::raise_with_message(TYPE_ERROR, "n must be an integer");
    };
    if bound.sign() == Sign::Minus || bound == BigInt::zero() {
        return exc::raise_with_message(VALUE_ERROR, "n must be positive");
    }
    let bits = bound.bits().min(MAX_GETRANDBITS as u64);
    loop {
        let drawn = random_getrandbits(rng, encode_int(bits as i64));
        if exc::pending() {
            return NONE;
        }
        let Some(candidate) = value::to_bigint(drawn) else {
            return NONE;
        };
        if candidate < bound {
            return drawn;
        }
    }
}

/// of the class value. Hydro's generator is a native `RandomState`, which a
/// class cannot construct (the generic class path allocates an instance), so
/// the module exposes a cached instance whose class carries the generator
/// methods and whose `__call__` returns a real `RandomState`.
fn random_class_proxy() -> i64 {
    const KEY: &str = "random.Random.proxy";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    // `native_function_new` stores `&'static str`, so the qualified names are
    // a fixed table rather than formatted per call.
    let names: [(&str, &'static str); 14] = [
        ("__call__", "Random.__call__"),
        ("getrandbits", "Random.getrandbits"),
        ("random", "Random.random"),
        ("seed", "Random.seed"),
        ("randint", "Random.randint"),
        ("randrange", "Random.randrange"),
        ("choice", "Random.choice"),
        ("uniform", "Random.uniform"),
        ("gauss", "Random.gauss"),
        ("normalvariate", "Random.normalvariate"),
        ("shuffle", "Random.shuffle"),
        ("sample", "Random.sample"),
        ("choices", "Random.choices"),
        ("randbytes", "Random.randbytes"),
    ];
    let methods: Vec<(String, i64)> = names
        .iter()
        .map(|&(name, qualified)| {
            (
                name.to_string(),
                value::native_function_new("random", qualified, usize::MAX),
            )
        })
        .collect();
    let method_values: Vec<i64> = methods.iter().map(|(_, function)| *function).collect();
    let method_roots = heap::root_values(&method_values);
    let class = value::class_new("Random".to_string(), NONE, methods);
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    let proxy = value::instance_new(class);
    let proxy_roots = heap::root_values(std::slice::from_ref(&proxy));
    globals::registry_set(KEY, proxy);
    heap::release_roots(proxy_roots);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    proxy
}

/// Shared arity-checked dispatch for a `Random` method operating on the global
/// generator (the proxy's bound methods cannot reach a per-instance state).
fn random_global_method(method: &str, args: &[i64]) -> i64 {
    let (min, max) = match method {
        "seed" => (0, 1),
        "random" => (0, 0),
        "randint" => (2, 2),
        "randrange" => (1, 3),
        "choice" => (1, 1),
        "uniform" => (2, 2),
        "gauss" => (0, 2),
        "normalvariate" => (0, 2),
        "shuffle" => (1, 1),
        "getrandbits" => (1, 1),
        "sample" => (2, 2),
        "choices" => (1, 2),
        "randbytes" => (1, 1),
        _ => return missing_attribute("random.Random", method),
    };
    if let Some(err) = check_random_arity(method, args.len(), min, max) {
        return err;
    }
    random_operation(&GLOBAL_RANDOM, method, args)
}

fn random_call(function: &str, args: &[i64]) -> i64 {
    // Methods reached through the `random.Random` proxy value: the receiver is
    // the cached proxy, and the remaining arguments use the module-level
    // generator (`Random(...)` still returns a real generator).
    if let Some(method) = function.strip_prefix("Random.") {
        if method == "__call__" {
            let seed = if args.len() > 1 { &args[1..] } else { &[][..] };
            return random_call("Random", seed);
        }
        let method_args = args.get(1..).unwrap_or(&[]);
        return random_global_method(method, method_args);
    }
    if function == "Random" {
        let seed = match args.first().copied() {
            None => None,
            Some(seed) if seed == NONE => None,
            Some(seed) => match seed_u64(seed) {
                Ok(seed) => Some(seed),
                Err(err) => return err,
            },
        };
        return value::random_new(seed);
    }
    if let Some(method) = function.strip_prefix("SystemRandom.") {
        // The receiver is the cached `SystemRandom` proxy; its bodies operate
        // on the shared OS-backed generator, never the module-level PRNG.
        if method == "__call__" {
            return random_system_proxy();
        }
        let method_args = args.get(1..).unwrap_or(&[]);
        let state = system_random_state();
        let Some(rng) = value::as_random(state) else {
            return exc::raise_with_message(RUNTIME_ERROR, "SystemRandom state is invalid");
        };
        return match method {
            "randbytes" => system_randbytes(rng, method_args.first().copied().unwrap_or(NONE)),
            "_randbelow" => system_randbelow(rng, method_args.first().copied().unwrap_or(NONE)),
            "getrandbits" | "random" | "seed" | "randint" | "randrange" | "choice" | "uniform"
            | "gauss" | "normalvariate" | "shuffle" | "sample" | "choices" => {
                if let Some(err) = check_random_arity(
                    method,
                    method_args.len(),
                    match method {
                        "seed" => 0,
                        "random" => 0,
                        "randint" => 2,
                        "randrange" => 1,
                        "choice" => 1,
                        "uniform" => 2,
                        "gauss" | "normalvariate" => 0,
                        "shuffle" => 1,
                        "getrandbits" => 1,
                        "sample" => 2,
                        "choices" => 1,
                        _ => 0,
                    },
                    match method {
                        "seed" => 1,
                        "random" => 0,
                        "randint" => 2,
                        "randrange" => 3,
                        "choice" => 1,
                        "uniform" => 2,
                        "gauss" | "normalvariate" => 2,
                        "shuffle" => 1,
                        "getrandbits" => 1,
                        "sample" => 2,
                        "choices" => 2,
                        _ => 0,
                    },
                ) {
                    return err;
                }
                random_operation(rng, method, method_args)
            }
            _ => exc::raise_with_message(
                ATTRIBUTE_ERROR,
                &format!("'SystemRandom' object has no attribute '{method}'"),
            ),
        };
    }
    if function == "SystemRandom" {
        // Calling the class value yields the cached proxy instance.
        return random_system_proxy();
    }
    random_operation(&GLOBAL_RANDOM, function, args)
}

/// Arity check for `Random` methods (the module-level functions are checked
/// against the central spec before dispatch).
fn check_random_arity(method: &str, argc: usize, min: usize, max: usize) -> Option<i64> {
    if (min..=max).contains(&argc) {
        return None;
    }
    let detail = if min == max {
        format!("{min}")
    } else if argc < min {
        format!("at least {min}")
    } else {
        format!("at most {max}")
    };
    Some(random_type_error(&format!(
        "{method}() takes {detail} argument(s) ({argc} given)"
    )))
}

/// Dynamic `Random` method dispatch (`rng.seed(...)` etc.).
pub(crate) fn random_method(obj: i64, method: &str, args: &[i64]) -> i64 {
    let Some(rng) = value::as_random(obj) else {
        return random_type_error("invalid Random receiver");
    };
    let (min, max) = match method {
        "seed" => (0, 1),
        "random" => (0, 0),
        "randint" => (2, 2),
        "randrange" => (1, 3),
        "choice" => (1, 1),
        "uniform" => (2, 2),
        "gauss" => (0, 2),
        "normalvariate" => (0, 2),
        "shuffle" => (1, 1),
        "getrandbits" => (1, 1),
        "sample" => (2, 2),
        _ => {
            return exc::raise_with_message(
                ATTRIBUTE_ERROR,
                &format!("'Random' object has no attribute '{method}'"),
            )
        }
    };
    if let Some(err) = check_random_arity(method, args.len(), min, max) {
        return err;
    }
    random_operation(rng, method, args)
}

/// Keyword-capable dispatch mirrored from the legacy `dispatch_kw` arm.
///
/// `choices` keeps its keyword-only `cum_weights`/`k` slots; every other
/// function only accepts keywords the generic binder already placed, so a
/// remaining name is reported like CPython's binder would.
fn random_call_kw_adapter(
    function: &str,
    args: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
    if function == "choices" {
        return random_choices_keywords(args, keywords);
    }
    if let Some((name, _)) = keywords.first() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("{function}() got an unexpected keyword argument '{name}'"),
        );
    }
    random_call(function, args)
}

/// Runtime-only class values of the module (`module_get_default_named` arms).
fn random_getattr(name: &str) -> Option<i64> {
    match name {
        "Random" => Some(random_class_proxy()),
        "SystemRandom" => Some(random_system_proxy()),
        _ => None,
    }
}

pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(random_call),
    call_kw: Some(random_call_kw_adapter),
    getattr: Some(random_getattr),
    function_spec: Some(specs::function_spec),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;
