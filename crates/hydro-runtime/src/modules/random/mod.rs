//! `random` / `_random`: the Mersenne Twister generator behind the
//! module-level functions, the `Random` class proxy and the OS-backed
//! `SystemRandom` surface.
//!
//! The PRNG core is [`RandomCore`]: CPython's MT19937 (`init_by_array` seeding,
//! `genrand_uint32` tempering, 53-bit `random()`) plus the cached Box-Muller
//! draw used by `gauss()`. `value::RandomState` owns one core behind a mutex;
//! `Random(...)` builds a fresh one and the module-level functions share the
//! global instance. The `Random`/`SystemRandom` values are cached proxy
//! instances whose class carries the method surface, because a class value
//! cannot construct the native generator through the generic instance path.

use super::ModuleDef;
use super::*;

mod specs;

// random

/// Global generator behind the module-level `random` functions. Seeded from
/// the environment on first use.
static GLOBAL_RANDOM: LazyLock<value::RandomState> = LazyLock::new(value::RandomState::new);

/// Mersenne Twister state and the cached second Box-Muller draw.
///
/// This is CPython's `RandomObject`: a 624-word MT state with a draw index
/// (`624` means the next draw regenerates the block) and `gauss_next`. For
/// `SystemRandom` every word comes from the operating system instead and
/// seeding is ignored.
pub(crate) struct RandomCore {
    state: [u32; 624],
    index: usize,
    gauss_next: Option<f64>,
    os_backed: bool,
}

const MT_N: usize = 624;
const MT_M: usize = 397;
const MT_MATRIX_A: u32 = 0x9908_b0df;
const MT_UPPER_MASK: u32 = 0x8000_0000;
const MT_LOWER_MASK: u32 = 0x7fff_ffff;
/// CPython's `NV_MAGICCONST = 4 * exp(-0.5) / sqrt(2)`.
const NV_MAGICCONST: f64 = 1.715_527_769_921_413_5;
/// `log(4.0)`, used by `gammavariate`.
const LOG4: f64 = 1.386_294_361_119_890_6;
/// `1 + log(4.5)`, the squeeze constant of `gammavariate`.
const SG_MAGICCONST: f64 = 2.504_077_396_776_274;
/// Bits in the mantissa of a double (`random.BPF`).
const BPF: i64 = 53;
/// `2 * pi` (`random.TWOPI`).
const TWOPI: f64 = std::f64::consts::TAU;

/// Counter mixed into the best-effort bytes used only after an entropy
/// failure has already raised `OSError`, so surrounding arithmetic can finish
/// without spinning on repeated zero draws.
static ENTROPY_FALLBACK_COUNTER: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

impl RandomCore {
    fn blank(os_backed: bool) -> RandomCore {
        RandomCore {
            state: [0; MT_N],
            index: MT_N,
            gauss_next: None,
            os_backed,
        }
    }

    /// A generator for an explicit 64-bit seed (`RandomState::seeded`).
    pub(crate) fn seeded(seed: u64) -> RandomCore {
        let mut core = RandomCore::blank(false);
        core.reset(seed);
        core
    }

    /// A generator seeded from operating-system entropy.
    pub(crate) fn from_entropy() -> RandomCore {
        let mut core = RandomCore::blank(false);
        core.reset_entropy();
        core
    }

    /// The entropy-only generator behind `random.SystemRandom`.
    pub(crate) fn os_backed() -> RandomCore {
        RandomCore::blank(true)
    }

    /// `init_genrand`: the simple single-word initialiser.
    fn init_genrand(&mut self, seed: u32) {
        self.state[0] = seed;
        for index in 1..MT_N {
            let previous = self.state[index - 1];
            self.state[index] = 1_812_433_253u32
                .wrapping_mul(previous ^ (previous >> 30))
                .wrapping_add(index as u32);
        }
        self.index = MT_N;
    }

    /// `init_by_array`: CPython's seed expansion over 32-bit key words.
    fn init_by_array(&mut self, key: &[u32]) {
        self.init_genrand(19_650_218);
        let mut i = 1usize;
        let mut j = 0usize;
        let key_len = key.len().max(1);
        let mut remaining = MT_N.max(key_len);
        while remaining > 0 {
            let previous = self.state[i - 1];
            self.state[i] = (self.state[i]
                ^ (previous ^ (previous >> 30)).wrapping_mul(1_664_525))
            .wrapping_add(key[j])
            .wrapping_add(j as u32);
            i += 1;
            j += 1;
            if i >= MT_N {
                self.state[0] = self.state[MT_N - 1];
                i = 1;
            }
            if j >= key_len {
                j = 0;
            }
            remaining -= 1;
        }
        let mut remaining = MT_N - 1;
        while remaining > 0 {
            let previous = self.state[i - 1];
            self.state[i] = (self.state[i]
                ^ (previous ^ (previous >> 30)).wrapping_mul(1_566_083_941))
            .wrapping_sub(i as u32);
            i += 1;
            if i >= MT_N {
                self.state[0] = self.state[MT_N - 1];
                i = 1;
            }
            remaining -= 1;
        }
        // MSB is 1, assuring a non-zero initial array.
        self.state[0] = MT_UPPER_MASK;
    }

    /// Reseeds from a 64-bit seed (the `RandomState::seeded/reset` contract).
    pub(crate) fn reset(&mut self, seed: u64) {
        if self.os_backed {
            return;
        }
        let words = if seed == 0 {
            vec![0]
        } else if seed <= u32::MAX as u64 {
            vec![seed as u32]
        } else {
            vec![seed as u32, (seed >> 32) as u32]
        };
        self.reset_words(&words);
    }

    /// Reseeds from CPython's arbitrary-precision seed words.
    pub(crate) fn reset_words(&mut self, words: &[u32]) {
        if self.os_backed {
            return;
        }
        let fallback = [0u32];
        let words = if words.is_empty() { &fallback[..] } else { words };
        self.init_by_array(words);
        self.gauss_next = None;
    }

    /// Reseeds from operating-system entropy (`seed()` / `seed(None)`).
    pub(crate) fn reset_entropy(&mut self) {
        if self.os_backed {
            return;
        }
        let mut words = [0u32; MT_N];
        let mut bytes = [0u8; MT_N * 4];
        if crate::value::fill_entropy(&mut bytes).is_err() {
            // Best-effort fallback: time and a counter still vary between
            // consecutive reseeds, which is all `seed()` promises here.
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos() as u64)
                .unwrap_or(0);
            for (index, word) in words.iter_mut().enumerate() {
                *word = (nanos.rotate_left(index as u32 % 64) ^ index as u64) as u32;
            }
        } else {
            for (index, word) in words.iter_mut().enumerate() {
                let start = index * 4;
                *word = u32::from_le_bytes([
                    bytes[start],
                    bytes[start + 1],
                    bytes[start + 2],
                    bytes[start + 3],
                ]);
            }
        }
        self.reset_words(&words);
    }

    /// One tempered 32-bit word (`genrand_uint32`).
    fn genrand(&mut self) -> u32 {
        if self.index >= MT_N {
            for kk in 0..MT_N - MT_M {
                let y = (self.state[kk] & MT_UPPER_MASK) | (self.state[kk + 1] & MT_LOWER_MASK);
                self.state[kk] =
                    self.state[kk + MT_M] ^ (y >> 1) ^ if y & 1 == 0 { 0 } else { MT_MATRIX_A };
            }
            for kk in MT_N - MT_M..MT_N - 1 {
                let y = (self.state[kk] & MT_UPPER_MASK) | (self.state[kk + 1] & MT_LOWER_MASK);
                self.state[kk] = self.state[kk + MT_M - MT_N]
                    ^ (y >> 1)
                    ^ if y & 1 == 0 { 0 } else { MT_MATRIX_A };
            }
            let y = (self.state[MT_N - 1] & MT_UPPER_MASK) | (self.state[0] & MT_LOWER_MASK);
            self.state[MT_N - 1] =
                self.state[MT_M - 1] ^ (y >> 1) ^ if y & 1 == 0 { 0 } else { MT_MATRIX_A };
            self.index = 0;
        }
        let mut y = self.state[self.index];
        self.index += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        y ^= y >> 18;
        y
    }

    /// Fresh operating-system bytes for the entropy-backed generator.
    fn os_bytes(&self, buffer: &mut [u8]) {
        if let Err(error) = crate::value::fill_entropy(buffer) {
            if !exc::pending() {
                exc::raise_with_message(
                    OS_ERROR,
                    &format!("operating system entropy source unavailable: {error}"),
                );
            }
            let nanos = match std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
            {
                Ok(duration) => duration.as_nanos() as u64,
                Err(_) => 0,
            };
            let counter = ENTROPY_FALLBACK_COUNTER
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let mut state = nanos ^ counter.wrapping_mul(0x9e37_79b9_7f4a_7c15);
            for chunk in buffer.chunks_mut(8) {
                state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
                let mut mixed = state;
                mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
                mixed ^= mixed >> 31;
                let bytes = mixed.to_le_bytes();
                chunk.copy_from_slice(&bytes[..chunk.len()]);
            }
        }
    }

    /// One 32-bit draw: a tempered MT word, or OS entropy for `SystemRandom`.
    pub(crate) fn next_u32(&mut self) -> u32 {
        if self.os_backed {
            let mut bytes = [0u8; 4];
            self.os_bytes(&mut bytes);
            u32::from_le_bytes(bytes)
        } else {
            self.genrand()
        }
    }

    /// Next 64 bits.
    pub(crate) fn next_u64(&mut self) -> u64 {
        if self.os_backed {
            let mut bytes = [0u8; 8];
            self.os_bytes(&mut bytes);
            return u64::from_le_bytes(bytes);
        }
        let high = self.genrand() as u64;
        let low = self.genrand() as u64;
        (high << 32) | low
    }

    /// `random()`: 53 random bits, following CPython's `genrand_res53` and
    /// `SystemRandom.random` (`int.from_bytes(urandom(7)) >> 3`).
    pub(crate) fn next_f64(&mut self) -> f64 {
        if self.os_backed {
            let mut bytes = [0u8; 8];
            self.os_bytes(&mut bytes[..7]);
            let value = u64::from_le_bytes(bytes) >> 3;
            return value as f64 * (1.0 / (1u64 << 53) as f64);
        }
        let a = self.genrand() >> 5;
        let b = self.genrand() >> 6;
        (a as f64 * 67_108_864.0 + b as f64) * (1.0 / 9_007_199_254_740_992.0)
    }

    /// Uniform integer in `0..width` (`width > 0`), rejection-sampled.
    pub(crate) fn below(&mut self, width: u64) -> u64 {
        debug_assert!(width > 0);
        if width == 1 {
            return 0;
        }
        let zone = (u64::MAX / width) * width;
        loop {
            let draw = self.next_u64();
            if draw < zone {
                return draw % width;
            }
        }
    }

    /// The cached second draw of `gauss()` (Box-Muller, Lambert Meertens).
    fn gauss_z(&mut self) -> f64 {
        if let Some(z) = self.gauss_next.take() {
            return z;
        }
        let x2pi = self.next_f64() * TWOPI;
        let g2rad = (-2.0 * (1.0 - self.next_f64()).ln()).sqrt();
        let z = x2pi.cos() * g2rad;
        self.gauss_next = Some(x2pi.sin() * g2rad);
        z
    }

    /// The 625-tuple state plus the cached gauss draw.
    pub(crate) fn state_words(&self) -> (Vec<u32>, usize) {
        (self.state.to_vec(), self.index)
    }

    /// Replaces the MT state after `setstate` validated the tuple.
    pub(crate) fn set_state_words(&mut self, words: &[u32], index: usize, gauss: Option<f64>) {
        for (slot, word) in self.state.iter_mut().zip(words.iter()) {
            *slot = *word;
        }
        self.index = index;
        self.gauss_next = gauss;
    }

    pub(crate) fn gauss_next(&self) -> Option<f64> {
        self.gauss_next
    }
}

fn random_type_error(message: &str) -> i64 {
    exc::raise_with_message(TYPE_ERROR, message)
}

fn not_implemented_state() -> i64 {
    exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "System entropy source does not have state.")
}

/// `operator.index`-style conversion to an exact integer.
///
/// Tagged ints, booleans, heap bigints and `int` subclasses pass directly;
/// objects with `__index__` are called; everything else reports the usual
/// `TypeError` (`float` included).
fn index_bigint(value: i64) -> Result<BigInt, i64> {
    if let Some(number) = value::as_integer(value) {
        return Ok(BigInt::from(number));
    }
    if let Some(number) = value::to_bigint(value) {
        return Ok(number);
    }
    let result = crate::methods::call(value, b"__index__".as_ptr(), 9, 0, std::ptr::null());
    if exc::pending() {
        if exc::pending_tag() == ATTRIBUTE_ERROR as i64 {
            let _ = exc::clear();
            return Err(random_type_error(&format!(
                "'{}' object cannot be interpreted as an integer",
                value::type_name(value)
            )));
        }
        let error = exc::pending_value();
        let _ = exc::clear();
        return Err(exc::raise_value(error));
    }
    value::to_bigint(result).ok_or_else(|| {
        random_type_error("__index__ returned non-int (type NoneType)")
    })
}

/// Little-endian 32-bit words of `n`'s magnitude, as CPython seeds MT from an
/// integer (`_PyLong_AsByteArray` with `keyused` limbs).
fn bigint_words(n: &BigInt) -> Vec<u32> {
    let (_, bytes) = n.to_bytes_le();
    let mut words = Vec::with_capacity(bytes.len().div_ceil(4).max(1));
    for chunk in bytes.chunks(4) {
        let mut buffer = [0u8; 4];
        buffer[..chunk.len()].copy_from_slice(chunk);
        words.push(u32::from_le_bytes(buffer));
    }
    if words.is_empty() {
        words.push(0);
    }
    words
}

fn modulus_2_32() -> BigInt {
    BigInt::from(1u64 << 32)
}

/// `sha512(data)` through the native `hashlib` implementation.
fn sha512_digest(data: &[u8]) -> Result<Vec<u8>, i64> {
    let input = value::bytes_new(data.to_vec());
    let roots = heap::root_values(&[input]);
    let hash = crate::modules::hashlib::call_named("hashlib", "sha512", &[input]);
    if exc::pending() {
        heap::release_roots(roots);
        return Err(NONE);
    }
    let hash_roots = heap::root_values(&[hash]);
    let digest = crate::modules::hashlib::call_named("hashlib", "digest", &[hash]);
    if exc::pending() {
        heap::release_roots(hash_roots);
        heap::release_roots(roots);
        return Err(NONE);
    }
    let bytes = value::as_bytes(digest).map(|bytes| bytes.to_vec()).unwrap_or_default();
    heap::release_roots(hash_roots);
    heap::release_roots(roots);
    Ok(bytes)
}

/// Python 2 string hash used by `seed(version=1)`, exactly as CPython's
/// `random.py` computes it (unaffected by hash randomization).
fn python2_hash(ordinals: &[u32]) -> u64 {
    let mut x = ordinals.first().map_or(0u64, |first| u64::from(*first) << 7);
    for ordinal in ordinals {
        x = 1_000_003u64.wrapping_mul(x) ^ u64::from(*ordinal);
    }
    x ^= ordinals.len() as u64;
    if x == u64::MAX {
        // `a = -2 if x == -1` in CPython's Python-2 compatibility branch.
        2
    } else {
        x
    }
}

/// Character ordinals of a seed string or byte string, as `random.py` sees
/// them: `str` code points, `bytes`/`bytearray` values after Latin-1 decoding.
fn seed_ordinals(seed: i64) -> Option<Vec<u32>> {
    if let Some(text) = value::as_str(seed) {
        return Some(text.chars().map(u32::from).collect());
    }
    if let Some(bytes) = value::as_bytes(seed) {
        return Some(bytes.iter().map(|byte| u32::from(*byte)).collect());
    }
    if let Some(bytes) = value::as_bytearray(seed) {
        return Some(bytes.iter().map(|byte| u32::from(*byte)).collect());
    }
    None
}

/// UTF-8 bytes of a string seed (`random.py` uses `a.encode()`).
fn seed_bytes(seed: i64) -> Option<Vec<u8>> {
    if let Some(text) = value::as_str(seed) {
        return Some(text.as_bytes().to_vec());
    }
    if let Some(bytes) = value::as_bytes(seed) {
        return Some(bytes.to_vec());
    }
    value::as_bytearray(seed).map(|bytes| bytes.to_vec())
}

/// The MT key words for `seed(a, version)`.
fn seed_key(value: i64, version: i64) -> Result<Vec<u32>, i64> {
    if let Some(integer) = value::as_integer(value) {
        return Ok(bigint_words(&BigInt::from(integer).abs()));
    }
    if let Some(integer) = value::to_bigint(value) {
        return Ok(bigint_words(&integer.abs()));
    }
    if let Some(float) = value::as_float(value) {
        // CPython seeds from `hash(float)`. The bit pattern is deterministic
        // and distinct for distinct values, which is all `seed` promises for
        // floats.
        let bits = float.to_bits();
        let words = vec![bits as u32, (bits >> 32) as u32];
        return Ok(words);
    }
    if let Some(ordinals) = seed_ordinals(value) {
        if version == 1 {
            let hashed = python2_hash(&ordinals);
            return Ok(bigint_words(&BigInt::from(hashed)));
        }
        let Some(data) = seed_bytes(value) else {
            return Err(random_type_error(
                "The only supported seed types are:\nNone, int, float, str, bytes, and bytearray.",
            ));
        };
        let digest = sha512_digest(&data)?;
        let mut combined = data;
        combined.extend_from_slice(&digest);
        return Ok(bigint_words(&BigInt::from_bytes_be(Sign::Plus, &combined)));
    }
    Err(random_type_error(
        "The only supported seed types are:\nNone, int, float, str, bytes, and bytearray.",
    ))
}

fn seed_version(args: &[i64]) -> Result<i64, i64> {
    match args.get(1).copied() {
        None | Some(NONE) => Ok(2),
        Some(version) => {
            let number = index_bigint(version)?;
            number
                .to_i64()
                .ok_or_else(|| exc::raise_with_message(VALUE_ERROR, "version must be 1 or 2"))
        }
    }
}

/// `seed(a=None, version=2)`.
fn random_seed(rng: &value::RandomState, args: &[i64]) -> i64 {
    if rng.is_os_backed() {
        return NONE;
    }
    let seed = args.first().copied().unwrap_or(NONE);
    if seed == NONE {
        rng.core().reset_entropy();
        return NONE;
    }
    let version = match seed_version(args) {
        Ok(version) => version,
        Err(error) => return error,
    };
    let words = match seed_key(seed, version) {
        Ok(words) => words,
        Err(error) => return error,
    };
    rng.core().reset_words(&words);
    NONE
}

/// `k` random bits, least-significant word first, exactly like CPython's
/// `Random.getrandbits` (the final partial word keeps the high bits).
fn draw_bits(rng: &value::RandomState, bits: u64) -> BigInt {
    if bits == 0 {
        return BigInt::zero();
    }
    let words = bits.div_ceil(32) as usize;
    let mut digits = Vec::with_capacity(words);
    let mut remaining = bits;
    while remaining > 0 {
        let word = rng.core().next_u32();
        let take = remaining.min(32);
        digits.push(if take == 32 { word } else { word >> (32 - take) });
        remaining -= take;
    }
    BigInt::from_slice(Sign::Plus, &digits)
}

fn randbelow(rng: &value::RandomState, bound: &BigInt) -> BigInt {
    debug_assert!(bound.sign() == Sign::Plus);
    let bits = bound.bits();
    loop {
        let candidate = draw_bits(rng, bits);
        if &candidate < bound {
            return candidate;
        }
    }
}

fn randbelow_usize(rng: &value::RandomState, bound: usize) -> usize {
    if bound <= 1 {
        return 0;
    }
    let drawn = randbelow(rng, &BigInt::from(bound));
    drawn.to_usize().unwrap_or(0)
}

/// Bit-exact `_randbelow` for bounds that fit in `u64`.
///
/// Mirrors [`draw_bits`]/[`randbelow`] over `bound.bits()`: one 32-bit word
/// shifted into the top `bits <= 32` bits, or two little-endian words (`w0`
/// full, `w1` high bits) for `33..=64` bits, rejecting candidates until one is
/// below `bound`. `bound == 1` still performs one draw exactly as before.
#[inline]
fn fast_randbelow_u64(rng: &value::RandomState, bound: u64) -> u64 {
    debug_assert!(bound > 0);
    let bits = 64 - bound.leading_zeros();
    let mut core = rng.core();
    loop {
        let candidate = if bits <= 32 {
            (core.next_u32() >> (32 - bits)) as u64
        } else {
            let low = core.next_u32();
            let high = core.next_u32() >> (64 - bits);
            low as u64 + ((high as u64) << 32)
        };
        if candidate < bound {
            return candidate;
        }
    }
}

/// Floor division matching Python's `//` for signed 128-bit operands.
#[inline]
fn floor_div_i128(a: i128, b: i128) -> i128 {
    let quotient = a / b;
    let remainder = a % b;
    if remainder != 0 && ((remainder < 0) != (b < 0)) {
        quotient - 1
    } else {
        quotient
    }
}

/// Fast `randint(a, b)` for exact integer endpoints whose inclusive width fits
/// in `u64`; anything else returns `None` for the generic `BigInt` path.
fn fast_randint(rng: &value::RandomState, low_arg: i64, high_arg: i64) -> Option<i64> {
    let low = value::as_integer(low_arg)?;
    let high = value::as_integer(high_arg)?;
    let width = high as i128 - low as i128 + 1;
    if width <= 0 {
        return Some(exc::raise_with_message(
            VALUE_ERROR,
            &format!("empty range in randint({low}, {high})"),
        ));
    }
    if width > u64::MAX as i128 {
        return None;
    }
    let offset = fast_randbelow_u64(rng, width as u64);
    let result = low as i128 + offset as i128;
    Some(crate::ops::int_result(result as i64))
}

/// Fast `randrange(start[, stop[, step]])` for exact integer arguments whose
/// range width fits in `u64`; unsupported operands fall back to the generic
/// `BigInt` implementation from the start, before any draw.
fn fast_randrange(rng: &value::RandomState, args: &[i64]) -> Option<i64> {
    match args {
        [stop_arg] => {
            let stop = value::as_integer(*stop_arg)?;
            if stop <= 0 {
                return Some(exc::raise_with_message(
                    VALUE_ERROR,
                    &format!("empty range for randrange() ({stop})"),
                ));
            }
            let offset = fast_randbelow_u64(rng, stop as u64);
            Some(crate::ops::int_result(offset as i64))
        }
        [start_arg, stop_arg] => {
            let start = value::as_integer(*start_arg)?;
            let stop = value::as_integer(*stop_arg)?;
            let count = stop as i128 - start as i128;
            if count <= 0 {
                return Some(exc::raise_with_message(
                    VALUE_ERROR,
                    &format!("empty range in randrange({start}, {stop}, 1)"),
                ));
            }
            let offset = fast_randbelow_u64(rng, count as u64);
            let result = start as i128 + offset as i128;
            Some(crate::ops::int_result(result as i64))
        }
        [start_arg, stop_arg, step_arg] => {
            if *stop_arg == NONE {
                return Some(random_type_error("Missing a non-None stop argument"));
            }
            let start = value::as_integer(*start_arg)?;
            let stop = value::as_integer(*stop_arg)?;
            let step = value::as_integer(*step_arg)?;
            if step == 0 {
                return Some(exc::raise_with_message(
                    VALUE_ERROR,
                    "zero step for randrange()",
                ));
            }
            let width = stop as i128 - start as i128;
            let count = if step == 1 {
                width
            } else if step > 0 {
                floor_div_i128(width + step as i128 - 1, step as i128)
            } else {
                floor_div_i128(width + step as i128 + 1, step as i128)
            };
            if count <= 0 {
                return Some(exc::raise_with_message(
                    VALUE_ERROR,
                    &format!("empty range in randrange({start}, {stop}, {step})"),
                ));
            }
            let count = u64::try_from(count).ok()?;
            let offset = fast_randbelow_u64(rng, count);
            let result = start as i128 + step as i128 * offset as i128;
            Some(crate::ops::int_result(result as i64))
        }
        _ => None,
    }
}

/// Call-site handler and argument range of a frequent generator method. A
/// handler that declines leaves the call to the generic dispatcher.
pub(crate) fn native_plan(bytes: &[u8]) -> Option<(crate::core::native_fast::NativeFastHandler, u8, u8)> {
    Some(match bytes {
        b"random" => (|obj, args| fast_method_call(obj, b"random", args), 0, 0),
        b"randint" => (|obj, args| fast_method_call(obj, b"randint", args), 2, 2),
        b"randrange" => (|obj, args| fast_method_call(obj, b"randrange", args), 1, 3),
        b"getrandbits" => (
            |obj, args| fast_method_call(obj, b"getrandbits", args),
            1,
            1,
        ),
        b"choice" => (
            |obj, args| value::as_random(obj).map(|rng| dispatch(rng, "choice", args, &[])),
            1,
            1,
        ),
        _ => return None,
    })
}

/// Fast positional dispatch for hot `Random` methods on a live generator
/// receiver, reached from `methods::call`. Returns `None` for any unhandled
/// method, wrong arity or operand so the generic path keeps exact diagnostics.
pub(crate) fn fast_method_call(obj: i64, bytes: &[u8], args: &[i64]) -> Option<i64> {
    let rng = value::as_random(obj)?;
    match bytes {
        b"random" => {
            if !args.is_empty() {
                return None;
            }
            Some(value::float_new(rng.core().next_f64()))
        }
        b"randint" => {
            if args.len() != 2 {
                return None;
            }
            fast_randint(rng, args[0], args[1])
        }
        b"randrange" => {
            if args.is_empty() || args.len() > 3 {
                return None;
            }
            fast_randrange(rng, args)
        }
        b"getrandbits" => {
            if args.len() != 1 {
                return None;
            }
            Some(random_getrandbits(rng, args[0]))
        }
        _ => None,
    }
}

/// `getrandbits(k)`.
fn random_getrandbits(rng: &value::RandomState, arg: i64) -> i64 {
    let bits = match index_bigint(arg) {
        Ok(bits) => bits,
        Err(error) => return error,
    };
    if bits.sign() == Sign::Minus {
        return exc::raise_with_message(VALUE_ERROR, "Cannot convert negative int");
    }
    let Some(bits) = bits.to_u64() else {
        return exc::raise_with_message(OVERFLOW_ERROR, "Python int too large for C uint64_t");
    };
    if bits == 0 {
        return encode_int(0);
    }
    if bits > MAX_GETRANDBITS as u64 {
        return exc::raise_with_message(
            OVERFLOW_ERROR,
            "getrandbits() result exceeds the maximum integer size",
        );
    }
    value::bigint_new(draw_bits(rng, bits))
}

/// `randrange(start[, stop[, step]])` over arbitrary-precision integers.
fn random_randrange(rng: &value::RandomState, args: &[i64]) -> i64 {
    let mut values: Vec<BigInt> = Vec::new();
    match args {
        [] => return random_type_error("randrange expected at least 1 argument, got 0"),
        [stop] => {
            let stop = match index_bigint(*stop) {
                Ok(stop) => stop,
                Err(error) => return error,
            };
            if stop.sign() != Sign::Plus {
                return exc::raise_with_message(
                    VALUE_ERROR,
                    &format!("empty range for randrange() ({stop})"),
                );
            }
            return value::bigint_new(randbelow(rng, &stop));
        }
        [start, stop] => {
            for &argument in [start, stop] {
                match index_bigint(argument) {
                    Ok(number) => values.push(number),
                    Err(error) => return error,
                }
            }
            values.push(BigInt::one());
        }
        [start, stop, step] => {
            // A missing `stop` (`randrange(1000, step=100)`) is padded with
            // `None` by the keyword binder and is a `TypeError`.
            if *stop == NONE {
                return random_type_error("Missing a non-None stop argument");
            }
            for &argument in [start, stop, step] {
                match index_bigint(argument) {
                    Ok(number) => values.push(number),
                    Err(error) => return error,
                }
            }
        }
        _ => return random_type_error("randrange() received an invalid argument count"),
    }
    let start = &values[0];
    let stop = &values[1];
    let step = &values[2];
    if step.is_zero() {
        return exc::raise_with_message(VALUE_ERROR, "zero step for randrange()");
    }
    let width = stop - start;
    let one = BigInt::one();
    let count = if step == &one {
        width.clone()
    } else if step.sign() == Sign::Plus {
        floor_div(&(width + step - &one), step)
    } else {
        floor_div(&(width + step + &one), step)
    };
    if count.sign() != Sign::Plus {
        return exc::raise_with_message(
            VALUE_ERROR,
            &format!("empty range in randrange({start}, {stop}, {step})"),
        );
    }
    let offset = randbelow(rng, &count);
    value::bigint_new(start + step * offset)
}

/// Floor division, matching Python's `//` for negative operands.
fn floor_div(a: &BigInt, b: &BigInt) -> BigInt {
    let quotient = a / b;
    let remainder = a % b;
    if !remainder.is_zero() && (remainder.sign() == Sign::Minus) != (b.sign() == Sign::Minus) {
        quotient - BigInt::one()
    } else {
        quotient
    }
}

/// `randint(a, b)`, inclusive at both ends.
fn random_randint(rng: &value::RandomState, args: &[i64]) -> i64 {
    let low = match index_bigint(args[0]) {
        Ok(low) => low,
        Err(error) => return error,
    };
    let high = match index_bigint(args[1]) {
        Ok(high) => high,
        Err(error) => return error,
    };
    if high < low {
        return exc::raise_with_message(
            VALUE_ERROR,
            &format!("empty range in randint({low}, {high})"),
        );
    }
    let width = &high - &low + BigInt::one();
    value::bigint_new(low + randbelow(rng, &width))
}

/// A population view for `choice`/`sample`/`choices`.
///
/// The concrete containers stay lazy where they can: a `range` is indexed
/// arithmetically and a user sequence goes through `len()`/`__getitem__`, so
/// `sample(range(10**7), 60)` never materialises the population.
enum SequenceSource {
    Values(Vec<i64>),
    Chars(Vec<char>),
    Range { start: i128, step: i128, len: usize },
    Object { value: i64, len: usize },
}

impl SequenceSource {
    fn len(&self) -> usize {
        match self {
            SequenceSource::Values(items) => items.len(),
            SequenceSource::Chars(chars) => chars.len(),
            SequenceSource::Range { len, .. } => *len,
            SequenceSource::Object { len, .. } => *len,
        }
    }

    fn get(&self, index: usize) -> i64 {
        match self {
            SequenceSource::Values(items) => items.get(index).copied().unwrap_or(NONE),
            SequenceSource::Chars(chars) => chars
                .get(index)
                .map(|ch| value::str_alloc(ch.to_string()))
                .unwrap_or(NONE),
            SequenceSource::Range { start, step, .. } => {
                let number = start + step * index as i128;
                value::bigint_new(BigInt::from(number))
            }
            SequenceSource::Object { value, .. } => {
                container::subscript(*value, encode_int(index as i64))
            }
        }
    }
}

/// Converts a population into a [`SequenceSource`], rejecting mappings and
/// sets the way CPython's `sample`/`choices` do.
fn sequence_source(population: i64) -> Result<SequenceSource, i64> {
    if value::as_dict(population).is_some() || value::as_set(population).is_some() {
        return Err(random_type_error(
            "Population must be a sequence.  For dicts or sets, use sorted(d).",
        ));
    }
    if let Some(items) = value::as_list(population) {
        return Ok(SequenceSource::Values(items.to_vec()));
    }
    if let Some(items) = value::as_tuple(population) {
        return Ok(SequenceSource::Values(items.to_vec()));
    }
    if let Some(text) = value::as_str(population) {
        return Ok(SequenceSource::Chars(text.chars().collect()));
    }
    if let Some(bytes) = value::as_bytes(population) {
        return Ok(SequenceSource::Values(
            bytes
                .iter()
                .map(|byte| encode_int(i64::from(*byte)))
                .collect(),
        ));
    }
    if let Some((start, stop, step)) = value::as_range(population) {
        let len = value::range_len(start, stop, step);
        let len = usize::try_from(len.max(0)).unwrap_or(usize::MAX);
        return Ok(SequenceSource::Range {
            start: i128::from(start),
            step: i128::from(step),
            len,
        });
    }
    let len = crate::builtins::len(population);
    if exc::pending() {
        return Err(NONE);
    }
    let Some(len) = value::as_integer(len) else {
        return Err(random_type_error("length is not an integer"));
    };
    if len < 0 {
        return Err(exc::raise_with_message(VALUE_ERROR, "__len__() should return >= 0"));
    }
    Ok(SequenceSource::Object {
        value: population,
        len: len as usize,
    })
}

/// `choice(seq)`: one element chosen with `_randbelow(len(seq))`.
fn random_choice(rng: &value::RandomState, sequence: i64) -> i64 {
    let source = match sequence_source(sequence) {
        Ok(source) => source,
        Err(error) => return error,
    };
    if source.len() == 0 {
        return exc::raise_with_message(INDEX_ERROR, "Cannot choose from an empty sequence");
    }
    source.get(randbelow_usize(rng, source.len()))
}

/// `sample(population, k)`'s index selection: CPython's pool algorithm when
/// the population is small enough for an index list, and a selected-set hash
/// walk for large populations.
fn sample_indices(rng: &value::RandomState, len: usize, count: usize) -> Vec<usize> {
    let mut setsize = 21usize;
    if count > 5 {
        let table = (4.0f64).powf((3.0 * count as f64).log(4.0).ceil());
        if table.is_finite() {
            setsize = setsize.saturating_add(table as usize);
        } else {
            setsize = usize::MAX;
        }
    }
    if len <= setsize {
        let mut pool: Vec<usize> = (0..len).collect();
        let mut result = Vec::with_capacity(count);
        for index in 0..count {
            let picked = randbelow_usize(rng, len - index);
            result.push(pool[picked]);
            pool[picked] = pool[len - index - 1];
        }
        result
    } else {
        let mut selected: std::collections::HashSet<usize> =
            std::collections::HashSet::with_capacity(count);
        let mut result = Vec::with_capacity(count);
        while result.len() < count {
            let picked = randbelow_usize(rng, len);
            if selected.insert(picked) {
                result.push(picked);
            }
        }
        result
    }
}

/// Materialises the counts iterable of `sample(..., counts=...)`.
fn sample_counts(counts: i64) -> Result<Vec<u64>, i64> {
    let iterator = iter::iter_new(counts);
    if exc::pending() {
        return Err(NONE);
    }
    let mut values = Vec::new();
    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            return Err(NONE);
        }
        if status == 0 {
            break;
        }
        let number = index_bigint(item)?;
        if number.sign() == Sign::Minus {
            return Err(exc::raise_with_message(VALUE_ERROR, "Counts must be non-negative"));
        }
        let Some(number) = number.to_u64() else {
            return Err(exc::raise_with_message(OVERFLOW_ERROR, "count is too large"));
        };
        values.push(number);
    }
    Ok(values)
}

fn random_sample(rng: &value::RandomState, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let population = args.first().copied().unwrap_or(NONE);
    let k_argument = args.get(1).copied().unwrap_or(NONE);
    let mut counts = NONE;
    for (name, item) in keywords {
        match name.as_str() {
            "counts" => counts = *item,
            other => {
                return random_type_error(&format!(
                    "sample() got an unexpected keyword argument '{other}'"
                ))
            }
        }
    }
    let source = match sequence_source(population) {
        Ok(source) => source,
        Err(error) => return error,
    };
    let count = match index_bigint(k_argument) {
        Ok(count) => count,
        Err(error) => return error,
    };
    if count.sign() == Sign::Minus {
        return exc::raise_with_message(
            VALUE_ERROR,
            "Sample larger than population or is negative",
        );
    }
    let len = source.len();
    let result = value::list_new(Vec::new());
    let roots = heap::root_values(&[result]);
    if counts != NONE {
        let counts = match sample_counts(counts) {
            Ok(counts) => counts,
            Err(error) => {
                heap::release_roots(roots);
                return error;
            }
        };
        if counts.len() != len {
            heap::release_roots(roots);
            return exc::raise_with_message(
                VALUE_ERROR,
                "The number of counts does not match the population",
            );
        }
        let mut cumulative = Vec::with_capacity(counts.len());
        let mut total: u64 = 0;
        for count in counts {
            total = total.saturating_add(count);
            cumulative.push(total);
        }
        let Some(count) = count.to_usize() else {
            heap::release_roots(roots);
            return exc::raise_with_message(
                VALUE_ERROR,
                "Sample larger than population or is negative",
            );
        };
        if count as u64 > total {
            heap::release_roots(roots);
            return exc::raise_with_message(
                VALUE_ERROR,
                "Sample larger than population or is negative",
            );
        }
        let selections = sample_indices(rng, total as usize, count);
        for selection in selections {
            let mut low = 0usize;
            let mut high = cumulative.len();
            while low < high {
                let middle = (low + high) / 2;
                if (selection as u64) < cumulative[middle] {
                    high = middle;
                } else {
                    low = middle + 1;
                }
            }
            let index = low.min(len.saturating_sub(1));
            let item = source.get(index);
            let item_roots = heap::root_values(&[item]);
            container::list_append(result, item);
            heap::release_roots(item_roots);
        }
        heap::release_roots(roots);
        return result;
    }
    let Some(count) = count.to_usize() else {
        heap::release_roots(roots);
        return exc::raise_with_message(
            VALUE_ERROR,
            "Sample larger than population or is negative",
        );
    };
    if count > len {
        heap::release_roots(roots);
        return exc::raise_with_message(
            VALUE_ERROR,
            "Sample larger than population or is negative",
        );
    }
    for index in sample_indices(rng, len, count) {
        let item = source.get(index);
        let item_roots = heap::root_values(&[item]);
        container::list_append(result, item);
        heap::release_roots(item_roots);
    }
    heap::release_roots(roots);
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
                    Ok(number) => encode_int(number),
                    Err(_) => value::bigint_new(BigInt::from(offset)),
                }
            }
        }
    }
}

/// `len(population)`-compatible conversion for `choices`.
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
        let len = value::range_len(start, stop, step);
        let len = usize::try_from(len.max(0)).unwrap_or(usize::MAX);
        return Ok(ChoicesSource::Range { start, step, len });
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

/// `operator.index`-style conversion for `k`.
fn choices_count(value: i64) -> Result<i64, i64> {
    let number = index_bigint(value)?;
    number
        .to_i64()
        .ok_or_else(|| random_type_error("k is too large"))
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
        // Uniform choice: `population[floor(random() * n)]`.
        let result = value::list_new(Vec::new());
        let roots = heap::root_values(&[result]);
        for _ in 0..count.max(0) {
            let draw = rng.core().next_f64();
            let mut index = (draw * len as f64) as usize;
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
        let draw = rng.core().next_f64();
        let mut x = draw * total;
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

/// Keyword-aware `choices`: the binder filled `population`/`weights`; the
/// keyword-only names arrive here.
fn random_choices_keywords(
    rng: &value::RandomState,
    args: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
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
    random_choices(rng, population, weights, cum_weights, k)
}

/// `shuffle(x)`: in-place Fisher-Yates using `_randbelow`.
fn random_shuffle(rng: &value::RandomState, sequence: i64) -> i64 {
    let Some(len) = value::as_list(sequence).map(|items| items.len()) else {
        return random_type_error(&format!(
            "shuffle() argument must be a list, not {}",
            value::type_name(sequence)
        ));
    };
    for index in (1..len).rev() {
        let other = randbelow_usize(rng, index + 1);
        let Some(mut items) = value::list_items_mut(sequence) else {
            return random_type_error("shuffle() argument must be a list");
        };
        if index < items.len() && other < items.len() {
            items.swap(index, other);
        }
    }
    NONE
}

/// Optional numeric argument: omitted or explicit `None` uses the default.
fn optional_number(args: &[i64], index: usize, default: f64) -> Result<f64, i64> {
    match args.get(index).copied() {
        None | Some(NONE) => Ok(default),
        Some(argument) => number(argument),
    }
}

/// Required numeric argument.
fn required_number(args: &[i64], index: usize) -> Result<f64, i64> {
    match args.get(index).copied() {
        None => Err(random_type_error("missing required argument")),
        Some(argument) => number(argument),
    }
}

/// `uniform(a, b)`.
fn random_uniform(rng: &value::RandomState, args: &[i64]) -> i64 {
    let low = match required_number(args, 0) {
        Ok(v) => v,
        Err(err) => return err,
    };
    let high = match required_number(args, 1) {
        Ok(v) => v,
        Err(err) => return err,
    };
    value::float_new(low + (high - low) * rng.core().next_f64())
}

/// `triangular(low=0.0, high=1.0, mode=None)`.
fn random_triangular(rng: &value::RandomState, args: &[i64]) -> i64 {
    let mut low = match optional_number(args, 0, 0.0) {
        Ok(value) => value,
        Err(err) => return err,
    };
    let mut high = match optional_number(args, 1, 1.0) {
        Ok(value) => value,
        Err(err) => return err,
    };
    let mode = match args.get(2).copied() {
        None | Some(NONE) => None,
        Some(argument) => match number(argument) {
            Ok(value) => Some(value),
            Err(err) => return err,
        },
    };
    let u = rng.core().next_f64();
    let mut c = match mode {
        None => 0.5,
        Some(mode) => (mode - low) / (high - low),
    };
    if c.is_nan() || c.is_infinite() {
        return value::float_new(low);
    }
    if u > c {
        let flipped = 1.0 - u;
        c = 1.0 - c;
        std::mem::swap(&mut low, &mut high);
        return value::float_new(low + (high - low) * (flipped * c).sqrt());
    }
    value::float_new(low + (high - low) * (u * c).sqrt())
}

/// `normalvariate(mu=0.0, sigma=1.0)`: Kinderman-Monahan ratio of uniforms.
fn random_normalvariate(rng: &value::RandomState, args: &[i64]) -> i64 {
    let mu = match optional_number(args, 0, 0.0) {
        Ok(mu) => mu,
        Err(err) => return err,
    };
    let sigma = match optional_number(args, 1, 1.0) {
        Ok(sigma) => sigma,
        Err(err) => return err,
    };
    let z = {
        let mut core = rng.core();
        loop {
            let u1 = core.next_f64();
            let u2 = 1.0 - core.next_f64();
            let z = NV_MAGICCONST * (u1 - 0.5) / u2;
            let zz = z * z / 4.0;
            if zz <= -u2.ln() {
                break z;
            }
        }
    };
    value::float_new(mu + z * sigma)
}

/// `gauss(mu=0.0, sigma=1.0)`: Box-Muller with CPython's cached second draw.
fn random_gauss(rng: &value::RandomState, args: &[i64]) -> i64 {
    let mu = match optional_number(args, 0, 0.0) {
        Ok(mu) => mu,
        Err(err) => return err,
    };
    let sigma = match optional_number(args, 1, 1.0) {
        Ok(sigma) => sigma,
        Err(err) => return err,
    };
    let z = rng.core().gauss_z();
    value::float_new(mu + z * sigma)
}

/// `expovariate(lambd=1.0)`.
fn random_expovariate(rng: &value::RandomState, args: &[i64]) -> i64 {
    let lambd = match optional_number(args, 0, 1.0) {
        Ok(value) => value,
        Err(err) => return err,
    };
    let u = rng.core().next_f64();
    value::float_new(-(1.0 - u).ln() / lambd)
}

/// `lognormvariate(mu, sigma)`.
fn random_lognormvariate(rng: &value::RandomState, args: &[i64]) -> i64 {
    let mu = match required_number(args, 0) {
        Ok(value) => value,
        Err(err) => return err,
    };
    let sigma = match required_number(args, 1) {
        Ok(value) => value,
        Err(err) => return err,
    };
    let z = {
        let mut core = rng.core();
        loop {
            let u1 = core.next_f64();
            let u2 = 1.0 - core.next_f64();
            let z = NV_MAGICCONST * (u1 - 0.5) / u2;
            let zz = z * z / 4.0;
            if zz <= -u2.ln() {
                break z;
            }
        }
    };
    value::float_new((mu + z * sigma).exp())
}

/// `vonmisesvariate(mu, kappa)`.
fn random_vonmises(rng: &value::RandomState, args: &[i64]) -> i64 {
    let mu = match required_number(args, 0) {
        Ok(value) => value,
        Err(err) => return err,
    };
    let kappa = match required_number(args, 1) {
        Ok(value) => value,
        Err(err) => return err,
    };
    if kappa <= 1e-6 {
        return value::float_new(TWOPI * rng.core().next_f64());
    }
    let s = 0.5 / kappa;
    let r = s + (1.0 + s * s).sqrt();
    let q = 1.0 / r;
    let f = {
        let mut core = rng.core();
        loop {
            let u1 = core.next_f64();
            let z = (std::f64::consts::PI * u1).cos();
            let d = z / (r + z);
            let u2 = core.next_f64();
            if u2 < 1.0 - d * d || u2 <= (1.0 - d) * d.exp() {
                break (q + z) / (1.0 + q * z);
            }
        }
    };
    let u3 = rng.core().next_f64();
    let theta = if u3 > 0.5 {
        mu + f.acos()
    } else {
        mu - f.acos()
    };
    value::float_new(theta.rem_euclid(TWOPI))
}

/// `gammavariate(alpha, beta)`.
fn random_gammavariate(rng: &value::RandomState, args: &[i64]) -> i64 {
    let alpha = match required_number(args, 0) {
        Ok(value) => value,
        Err(err) => return err,
    };
    let beta = match required_number(args, 1) {
        Ok(value) => value,
        Err(err) => return err,
    };
    if alpha <= 0.0 || beta <= 0.0 {
        return exc::raise_with_message(
            VALUE_ERROR,
            "gammavariate: alpha and beta must be > 0.0",
        );
    }
    let result = if alpha > 1.0 {
        let ainv = (2.0 * alpha - 1.0).sqrt();
        let bbb = alpha - LOG4;
        let ccc = alpha + ainv;
        let mut core = rng.core();
        loop {
            let u1 = core.next_f64();
            if !(1e-7 < u1 && u1 < 0.9999999) {
                continue;
            }
            let u2 = 1.0 - core.next_f64();
            let v = (u1 / (1.0 - u1)).ln() / ainv;
            let x = alpha * v.exp();
            let z = u1 * u1 * u2;
            let r = bbb + ccc * v - x;
            if r + SG_MAGICCONST - 4.5 * z >= 0.0 || r >= z.ln() {
                break x;
            }
        }
    } else if alpha == 1.0 {
        -((1.0 - rng.core().next_f64()).ln())
    } else {
        let e = std::f64::consts::E;
        let mut core = rng.core();
        loop {
            let u = core.next_f64();
            let b = (e + alpha) / e;
            let p = b * u;
            let x = if p <= 1.0 {
                p.powf(1.0 / alpha)
            } else {
                -((b - p) / alpha).ln()
            };
            let u1 = core.next_f64();
            if p > 1.0 {
                if u1 <= x.powf(alpha - 1.0) {
                    break x;
                }
            } else if u1 <= (-x).exp() {
                break x;
            }
        }
    };
    value::float_new(result * beta)
}

/// `betavariate(alpha, beta)`.
fn random_betavariate(rng: &value::RandomState, args: &[i64]) -> i64 {
    let alpha = match required_number(args, 0) {
        Ok(value) => value,
        Err(err) => return err,
    };
    let beta = match required_number(args, 1) {
        Ok(value) => value,
        Err(err) => return err,
    };
    if alpha <= 0.0 || beta <= 0.0 {
        return exc::raise_with_message(
            VALUE_ERROR,
            "gammavariate: alpha and beta must be > 0.0",
        );
    }
    let y = gammavariate_value(rng, alpha, 1.0);
    if y != 0.0 {
        let z = gammavariate_value(rng, beta, 1.0);
        return value::float_new(y / (y + z));
    }
    value::float_new(0.0)
}

/// Shared body of `gammavariate` for the `betavariate` call.
fn gammavariate_value(rng: &value::RandomState, alpha: f64, beta: f64) -> f64 {
    if alpha <= 0.0 || beta <= 0.0 {
        return f64::NAN;
    }
    if alpha > 1.0 {
        let ainv = (2.0 * alpha - 1.0).sqrt();
        let bbb = alpha - LOG4;
        let ccc = alpha + ainv;
        let mut core = rng.core();
        loop {
            let u1 = core.next_f64();
            if !(1e-7 < u1 && u1 < 0.9999999) {
                continue;
            }
            let u2 = 1.0 - core.next_f64();
            let v = (u1 / (1.0 - u1)).ln() / ainv;
            let x = alpha * v.exp();
            let z = u1 * u1 * u2;
            let r = bbb + ccc * v - x;
            if r + SG_MAGICCONST - 4.5 * z >= 0.0 || r >= z.ln() {
                return x * beta;
            }
        }
    } else if alpha == 1.0 {
        let u = rng.core().next_f64();
        return -(1.0 - u).ln() * beta;
    }
    let e = std::f64::consts::E;
    let mut core = rng.core();
    loop {
        let u = core.next_f64();
        let b = (e + alpha) / e;
        let p = b * u;
        let x = if p <= 1.0 {
            p.powf(1.0 / alpha)
        } else {
            -((b - p) / alpha).ln()
        };
        let u1 = core.next_f64();
        if p > 1.0 {
            if u1 <= x.powf(alpha - 1.0) {
                return x * beta;
            }
        } else if u1 <= (-x).exp() {
            return x * beta;
        }
    }
}

/// `paretovariate(alpha)`.
fn random_paretovariate(rng: &value::RandomState, args: &[i64]) -> i64 {
    let alpha = match required_number(args, 0) {
        Ok(value) => value,
        Err(err) => return err,
    };
    let u = 1.0 - rng.core().next_f64();
    value::float_new(u.powf(-1.0 / alpha))
}

/// `weibullvariate(alpha, beta)`.
fn random_weibull(rng: &value::RandomState, args: &[i64]) -> i64 {
    let alpha = match required_number(args, 0) {
        Ok(value) => value,
        Err(err) => return err,
    };
    let beta = match required_number(args, 1) {
        Ok(value) => value,
        Err(err) => return err,
    };
    let u = 1.0 - rng.core().next_f64();
    value::float_new(alpha * (-u.ln()).powf(1.0 / beta))
}

/// `lgamma(x)` through the Lanczos approximation (`math.lgamma` equivalent).
fn ln_gamma(mut x: f64) -> f64 {
    const COEFFICIENTS: [f64; 9] = [
        0.999_999_999_999_518_3,
        676.520_368_121_883_5,
        -1_259.139_216_722_289,
        771.323_428_775_767_4,
        -176.615_029_149_838_6,
        12.507_343_240_090_56,
        -0.138_571_033_129_652_6,
        0.000_009_934_937_113_930_748,
        0.000_000_165_947_018_740_846_2,
    ];
    let sqrt2pi = (2.0 * std::f64::consts::PI).sqrt();
    let reflection = x < 0.5;
    if reflection {
        x = 1.0 - x;
    }
    let az = x + 6.5;
    let mut sum = COEFFICIENTS[0];
    for (index, coefficient) in COEFFICIENTS.iter().enumerate().skip(1) {
        sum += coefficient / (x + (index - 1) as f64);
    }
    let mut result = az.ln() * (x - 0.5) - az + sqrt2pi.ln() + sum.ln();
    if reflection {
        result = (std::f64::consts::PI).ln() - (std::f64::consts::PI * x).sin().ln() - result;
    }
    result
}

/// `binomialvariate(n=1, p=0.5)`.
fn random_binomialvariate(rng: &value::RandomState, args: &[i64]) -> i64 {
    let n = match args.first().copied() {
        None | Some(NONE) => 1,
        Some(argument) => match index_bigint(argument) {
            Ok(number) => {
                let Some(number) = number.to_i64() else {
                    return exc::raise_with_message(OVERFLOW_ERROR, "n is too large");
                };
                number
            }
            Err(error) => return error,
        },
    };
    let p = match optional_number(args, 1, 0.5) {
        Ok(value) => value,
        Err(err) => return err,
    };
    if n < 0 {
        return exc::raise_with_message(VALUE_ERROR, "n must be non-negative");
    }
    if p <= 0.0 || p >= 1.0 {
        if p == 0.0 {
            return encode_int(0);
        }
        if p == 1.0 {
            return encode_int(n);
        }
        return exc::raise_with_message(
            VALUE_ERROR,
            "p must be in the range 0.0 <= p <= 1.0",
        );
    }
    if n == 1 {
        let draw = rng.core().next_f64();
        return encode_int(i64::from(draw < p));
    }
    if p > 0.5 {
        return encode_int(n - binomial_value(rng, n, 1.0 - p));
    }
    encode_int(binomial_value(rng, n, p))
}

/// The `p <= 0.5` body of `binomialvariate` (BG/BTRS methods).
fn binomial_value(rng: &value::RandomState, n: i64, p: f64) -> i64 {
    let n_float = n as f64;
    if n_float * p < 10.0 {
        let mut x = 0i64;
        let mut y = 0i64;
        let c = (1.0 - p).log2();
        if c == 0.0 {
            return x;
        }
        loop {
            let u = rng.core().next_f64();
            if u <= 0.0 {
                continue;
            }
            y += (u.log2() / c).floor() as i64 + 1;
            if y > n {
                return x;
            }
            x += 1;
        }
    }
    let spq = (n_float * p * (1.0 - p)).sqrt();
    let b = 1.15 + 2.53 * spq;
    let a = -0.0873 + 0.0248 * b + 0.01 * p;
    let c = n_float * p + 0.5;
    let vr = 0.92 - 4.2 / b;
    let mut setup: Option<(f64, f64, f64, f64)> = None;
    loop {
        let mut u = rng.core().next_f64() - 0.5;
        let us = 0.5 - u.abs();
        if us == 0.0 {
            continue;
        }
        u = (2.0 * a / us + b) * u + c;
        let k = u.floor();
        if k < 0.0 || k > n_float {
            continue;
        }
        let v = rng.core().next_f64();
        if us >= 0.07 && v <= vr {
            return k as i64;
        }
        let (alpha, lpq, m, h) = match setup {
            Some(values) => values,
            None => {
                let alpha = (2.83 + 5.1 / b) * spq;
                let lpq = (p / (1.0 - p)).ln();
                let m = ((n_float + 1.0) * p).floor();
                let h = ln_gamma(m + 1.0) + ln_gamma(n_float - m + 1.0);
                setup = Some((alpha, lpq, m, h));
                (alpha, lpq, m, h)
            }
        };
        let v = v * alpha / (a / (us * us) + b);
        if v.ln() <= h - ln_gamma(k + 1.0) - ln_gamma(n_float - k + 1.0) + (k - m) * lpq {
            return k as i64;
        }
    }
}

/// `randbytes(n)`: `getrandbits(n * 8).to_bytes(n, 'little')` for the MT
/// generator, fresh OS bytes for `SystemRandom`.
fn random_randbytes(rng: &value::RandomState, arg: i64) -> i64 {
    let count = match index_bigint(arg) {
        Ok(count) => count,
        Err(error) => return error,
    };
    if count.sign() == Sign::Minus {
        return exc::raise_with_message(VALUE_ERROR, "number of bytes must be positive");
    }
    let Some(count) = count.to_usize() else {
        return exc::raise_with_message(
            OVERFLOW_ERROR,
            "randbytes() result exceeds the maximum size",
        );
    };
    if count > (1 << 20) {
        return exc::raise_with_message(
            OVERFLOW_ERROR,
            "randbytes() result exceeds the maximum size",
        );
    }
    if count == 0 {
        return value::bytes_new(Vec::new());
    }
    if rng.is_os_backed() {
        let mut bytes = Vec::with_capacity(count);
        while bytes.len() < count {
            bytes.extend_from_slice(&rng.core().next_u64().to_le_bytes());
        }
        bytes.truncate(count);
        return value::bytes_new(bytes);
    }
    let drawn = draw_bits(rng, count as u64 * 8);
    let (_, mut bytes) = drawn.to_bytes_le();
    bytes.resize(count, 0);
    value::bytes_new(bytes)
}

/// `_randbelow(n)`: a uniform draw in `0..n`.
fn random_randbelow(rng: &value::RandomState, arg: i64) -> i64 {
    let bound = match index_bigint(arg) {
        Ok(bound) => bound,
        Err(error) => return error,
    };
    if bound.sign() != Sign::Plus {
        return exc::raise_with_message(VALUE_ERROR, "n must be positive");
    }
    value::bigint_new(randbelow(rng, &bound))
}

/// `getstate()`: the version-3 tuple `(3, (624 words, index), gauss_next)`.
fn random_getstate(rng: &value::RandomState) -> i64 {
    if rng.is_os_backed() {
        return not_implemented_state();
    }
    let core = rng.core();
    let (words, index) = core.state_words();
    let gauss = core.gauss_next();
    drop(core);
    let mut state_values: Vec<i64> = Vec::with_capacity(words.len() + 1);
    for word in words {
        state_values.push(encode_int(word as i64));
    }
    state_values.push(encode_int(index as i64));
    let internal = value::tuple_new(state_values);
    let roots = heap::root_values(&[internal]);
    let gauss = match gauss {
        Some(value) => value::float_new(value),
        None => NONE,
    };
    let state = value::tuple_new(vec![encode_int(3), internal, gauss]);
    heap::release_roots(roots);
    state
}

/// `setstate(state)`.
fn random_setstate(rng: &value::RandomState, state: i64) -> i64 {
    if rng.is_os_backed() {
        return not_implemented_state();
    }
    let Some(entries) = value::as_tuple(state) else {
        return random_type_error("state vector must be a tuple");
    };
    if entries.len() != 3 {
        return exc::raise_with_message(VALUE_ERROR, "state vector is the wrong size");
    }
    let version = match index_bigint(entries[0]) {
        Ok(version) => version,
        Err(error) => return error,
    };
    let version = version.to_i64().unwrap_or(-1);
    if version != 2 && version != 3 {
        return exc::raise_with_message(
            VALUE_ERROR,
            &format!(
                "state with version {version} passed to Random.setstate() of version 3"
            ),
        );
    }
    let Some(internal) = value::as_tuple(entries[1]) else {
        return random_type_error("state vector must be a tuple");
    };
    if internal.len() != MT_N + 1 {
        return exc::raise_with_message(VALUE_ERROR, "state vector is the wrong size");
    }
    let modulus = modulus_2_32();
    let mut words = Vec::with_capacity(MT_N);
    for &entry in &internal[..MT_N] {
        let number = match index_bigint(entry) {
            Ok(number) => number,
            Err(error) => return error,
        };
        let number = if version == 2 {
            // Version 2 stored the words as signed ints; convert back to the
            // unsigned 32-bit value before validating.
            ((number % &modulus) + &modulus) % &modulus
        } else {
            if number.sign() == Sign::Minus || number >= modulus {
                return exc::raise_with_message(OVERFLOW_ERROR, "Python int too large to convert");
            }
            number
        };
        words.push(number.to_u32().unwrap_or(0));
    }
    let index = match index_bigint(internal[MT_N]) {
        Ok(index) => index,
        Err(error) => return error,
    };
    let index = if version == 2 {
        ((index % &modulus) + &modulus) % &modulus
    } else {
        index
    };
    let Some(index) = index.to_i64() else {
        return exc::raise_with_message(VALUE_ERROR, "invalid state");
    };
    if !(0..=MT_N as i64).contains(&index) {
        return exc::raise_with_message(VALUE_ERROR, "invalid state");
    }
    let gauss = match entries[2] {
        NONE => None,
        value => match value::as_float(value) {
            Some(float) => Some(float),
            None => value::as_integer(value).map(|integer| integer as f64),
        },
    };
    rng.core()
        .set_state_words(&words, index as usize, gauss);
    NONE
}

/// Shared implementation of the module-level functions and `Random` methods.
fn dispatch(
    rng: &value::RandomState,
    function: &str,
    args: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
    // Only `choices`/`sample` accept keyword-only names beyond the fixed
    // parameters the spec binder moved into `args`.
    if !keywords.is_empty() && !matches!(function, "choices" | "sample") {
        let (name, _) = &keywords[0];
        return random_type_error(&format!(
            "{function}() got an unexpected keyword argument '{name}'"
        ));
    }
    match function {
        "seed" => random_seed(rng, args),
        "random" => value::float_new(rng.core().next_f64()),
        "randint" => random_randint(rng, args),
        "randrange" => random_randrange(rng, args),
        "choice" => random_choice(rng, args.first().copied().unwrap_or(NONE)),
        "uniform" => random_uniform(rng, args),
        "triangular" => random_triangular(rng, args),
        "gauss" => random_gauss(rng, args),
        "normalvariate" => random_normalvariate(rng, args),
        "lognormvariate" => random_lognormvariate(rng, args),
        "expovariate" => random_expovariate(rng, args),
        "vonmisesvariate" => random_vonmises(rng, args),
        "gammavariate" => random_gammavariate(rng, args),
        "betavariate" => random_betavariate(rng, args),
        "paretovariate" => random_paretovariate(rng, args),
        "weibullvariate" => random_weibull(rng, args),
        "binomialvariate" => random_binomialvariate(rng, args),
        "shuffle" => random_shuffle(rng, args.first().copied().unwrap_or(NONE)),
        "getrandbits" => random_getrandbits(rng, args.first().copied().unwrap_or(NONE)),
        "sample" => random_sample(rng, args, keywords),
        "choices" => {
            if keywords.is_empty() {
                random_choices(
                    rng,
                    args.first().copied().unwrap_or(NONE),
                    args.get(1).copied().unwrap_or(NONE),
                    NONE,
                    encode_int(1),
                )
            } else {
                random_choices_keywords(rng, args, keywords)
            }
        }
        "randbytes" => random_randbytes(rng, args.first().copied().unwrap_or(NONE)),
        "getstate" => random_getstate(rng),
        "setstate" => random_setstate(rng, args.first().copied().unwrap_or(NONE)),
        "_randbelow" => random_randbelow(rng, args.first().copied().unwrap_or(NONE)),
        "main" => random_main(args),
        "_parse_args" => random_parse_args(args),
        _ => {
            if let Some((name, _)) = keywords.first() {
                return random_type_error(&format!(
                    "{function}() got an unexpected keyword argument '{name}'"
                ));
            }
            missing_attribute("random", function)
        }
    }
}

/// Cached proxy value for `random.Random`.
///
/// CPython's `Random` is a class, so `Random.getrandbits` is a real attribute
/// of the class value. Hydro's generator is a native `RandomState`, which a
/// class cannot construct (the generic class path allocates an instance), so
/// the module exposes a cached instance whose class carries the generator
/// methods and whose `__call__` returns a real `RandomState`.
fn random_class_proxy() -> i64 {
    const KEY: &str = "random.Random.proxy";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    random_proxy("Random", KEY)
}

fn random_system_proxy() -> i64 {
    const KEY: &str = "random.SystemRandom.proxy";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    random_proxy("SystemRandom", KEY)
}

/// The methods every generator exposes (`Random` and `SystemRandom`).
const RANDOM_METHODS: &[&str] = &[
    "__call__",
    "choice",
    "choices",
    "expovariate",
    "gauss",
    "getrandbits",
    "getstate",
    "gammavariate",
    "betavariate",
    "binomialvariate",
    "lognormvariate",
    "normalvariate",
    "paretovariate",
    "randbytes",
    "randint",
    "randrange",
    "random",
    "sample",
    "seed",
    "setstate",
    "shuffle",
    "triangular",
    "uniform",
    "vonmisesvariate",
    "weibullvariate",
    "_randbelow",
];

fn random_proxy(class_name: &str, key: &str) -> i64 {
    // Each native function is rooted the moment it exists: the `Vec` below
    // lives in Rust heap memory the conservative scan cannot see, so a
    // collection between two allocations would free the earlier ones.
    let method_roots = heap::root_values(&[]);
    let methods: Vec<(String, i64)> = RANDOM_METHODS
        .iter()
        .map(|&name| {
            let qualified: &'static str = match (class_name, name) {
                ("Random", "__call__") => "Random.__call__",
                ("Random", "choice") => "Random.choice",
                ("Random", "choices") => "Random.choices",
                ("Random", "expovariate") => "Random.expovariate",
                ("Random", "gauss") => "Random.gauss",
                ("Random", "getrandbits") => "Random.getrandbits",
                ("Random", "getstate") => "Random.getstate",
                ("Random", "gammavariate") => "Random.gammavariate",
                ("Random", "betavariate") => "Random.betavariate",
                ("Random", "binomialvariate") => "Random.binomialvariate",
                ("Random", "lognormvariate") => "Random.lognormvariate",
                ("Random", "normalvariate") => "Random.normalvariate",
                ("Random", "paretovariate") => "Random.paretovariate",
                ("Random", "randbytes") => "Random.randbytes",
                ("Random", "randint") => "Random.randint",
                ("Random", "randrange") => "Random.randrange",
                ("Random", "random") => "Random.random",
                ("Random", "sample") => "Random.sample",
                ("Random", "seed") => "Random.seed",
                ("Random", "setstate") => "Random.setstate",
                ("Random", "shuffle") => "Random.shuffle",
                ("Random", "triangular") => "Random.triangular",
                ("Random", "uniform") => "Random.uniform",
                ("Random", "vonmisesvariate") => "Random.vonmisesvariate",
                ("Random", "weibullvariate") => "Random.weibullvariate",
                ("Random", "_randbelow") => "Random._randbelow",
                ("SystemRandom", "__call__") => "SystemRandom.__call__",
                ("SystemRandom", "choice") => "SystemRandom.choice",
                ("SystemRandom", "choices") => "SystemRandom.choices",
                ("SystemRandom", "expovariate") => "SystemRandom.expovariate",
                ("SystemRandom", "gauss") => "SystemRandom.gauss",
                ("SystemRandom", "getrandbits") => "SystemRandom.getrandbits",
                ("SystemRandom", "getstate") => "SystemRandom.getstate",
                ("SystemRandom", "gammavariate") => "SystemRandom.gammavariate",
                ("SystemRandom", "betavariate") => "SystemRandom.betavariate",
                ("SystemRandom", "binomialvariate") => "SystemRandom.binomialvariate",
                ("SystemRandom", "lognormvariate") => "SystemRandom.lognormvariate",
                ("SystemRandom", "normalvariate") => "SystemRandom.normalvariate",
                ("SystemRandom", "paretovariate") => "SystemRandom.paretovariate",
                ("SystemRandom", "randbytes") => "SystemRandom.randbytes",
                ("SystemRandom", "randint") => "SystemRandom.randint",
                ("SystemRandom", "randrange") => "SystemRandom.randrange",
                ("SystemRandom", "random") => "SystemRandom.random",
                ("SystemRandom", "sample") => "SystemRandom.sample",
                ("SystemRandom", "seed") => "SystemRandom.seed",
                ("SystemRandom", "setstate") => "SystemRandom.setstate",
                ("SystemRandom", "shuffle") => "SystemRandom.shuffle",
                ("SystemRandom", "triangular") => "SystemRandom.triangular",
                ("SystemRandom", "uniform") => "SystemRandom.uniform",
                (
                    "SystemRandom",
                    "vonmisesvariate",
                ) => "SystemRandom.vonmisesvariate",
                ("SystemRandom", "weibullvariate") => "SystemRandom.weibullvariate",
                ("SystemRandom", "_randbelow") => "SystemRandom._randbelow",
                _ => "random.unknown",
            };
            let function = value::native_function_new("random", qualified, usize::MAX);
            heap::push_scoped_root(function);
            (name.to_string(), function)
        })
        .collect();
    let class = value::class_new(class_name.to_string(), NONE, methods);
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    let proxy = value::instance_new(class);
    let proxy_roots = heap::root_values(std::slice::from_ref(&proxy));
    globals::registry_set(key, proxy);
    heap::release_roots(proxy_roots);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    proxy
}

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

/// Builds a fresh generator for `Random(seed)`.
fn random_construct(args: &[i64]) -> i64 {
    let seed = args.first().copied().unwrap_or(NONE);
    if seed == NONE {
        return value::random_new(None);
    }
    // Resolve the seed before allocating the generator: string seeds hash
    // through `hashlib` and must not leave the new generator unrooted.
    let words = match seed_key(seed, 2) {
        Ok(words) => words,
        Err(error) => return error,
    };
    let state = value::random_new(Some(0));
    let Some(rng) = value::as_random(state) else {
        return state;
    };
    rng.core().reset_words(&words);
    state
}

fn method_arity(method: &str) -> Option<(usize, usize)> {
    Some(match method {
        "seed" => (0, 2),
        "random" => (0, 0),
        "getstate" => (0, 0),
        "setstate" => (1, 1),
        "randint" => (2, 2),
        "randrange" => (1, 3),
        "choice" => (1, 1),
        "uniform" => (2, 2),
        "triangular" => (0, 3),
        "gauss" => (0, 2),
        "normalvariate" => (0, 2),
        "lognormvariate" => (2, 2),
        "expovariate" => (0, 1),
        "vonmisesvariate" => (2, 2),
        "gammavariate" => (2, 2),
        "betavariate" => (2, 2),
        "paretovariate" => (1, 1),
        "weibullvariate" => (2, 2),
        "binomialvariate" => (0, 2),
        "shuffle" => (1, 1),
        "getrandbits" => (1, 1),
        "sample" => (2, 2),
        "choices" => (1, 2),
        "randbytes" => (1, 1),
        "_randbelow" => (1, 1),
        _ => return None,
    })
}

/// Arity check for `Random` methods (the module-level functions are checked
/// against the spec table before dispatch).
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

/// Shared arity-checked dispatch for a `Random` method operating on the
/// global generator (the proxy's bound methods cannot reach a per-instance
/// state).
fn random_global_method(method: &str, args: &[i64]) -> i64 {
    let Some((min, max)) = method_arity(method) else {
        return missing_attribute("random.Random", method);
    };
    if let Some(err) = check_random_arity(method, args.len(), min, max) {
        return err;
    }
    dispatch(&GLOBAL_RANDOM, method, args, &[])
}

/// Whether `name` is a method of the generator object. Attribute lookup on a
/// `RandomState` binds exactly this surface (see `methods::getattr_named`).
pub(crate) fn random_has_method(name: &str) -> bool {
    RANDOM_METHODS.contains(&name)
}

/// Raw-name form of [`random_has_method`] for the direct method-call
/// predicate, so a `Random`/`SystemRandom` receiver with a known method name
/// skips binding a method object through attribute lookup.
pub(crate) fn method_bytes_known(bytes: &[u8]) -> bool {
    match std::str::from_utf8(bytes) {
        Ok(name) => random_has_method(name),
        Err(_) => false,
    }
}

/// Arity-checked dispatch for a `Random` method on a real generator.
pub(crate) fn random_method(obj: i64, method: &str, args: &[i64]) -> i64 {
    let Some(rng) = value::as_random(obj) else {
        return random_type_error("invalid Random receiver");
    };
    let Some((min, max)) = method_arity(method) else {
        return exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("'Random' object has no attribute '{method}'"),
        );
    };
    if let Some(err) = check_random_arity(method, args.len(), min, max) {
        return err;
    }
    dispatch(rng, method, args, &[])
}

/// The positional names of a `Random` method, for binding keywords on a
/// `RandomState` receiver (the generic binder is not on this path).
fn method_parameters(method: &str) -> Option<&'static [&'static str]> {
    Some(match method {
        "seed" => &["a", "version"],
        "random" | "getstate" => &[],
        "setstate" => &["state"],
        "randint" => &["a", "b"],
        "randrange" => &["start", "stop", "step"],
        "choice" => &["seq"],
        "uniform" => &["a", "b"],
        "triangular" => &["low", "high", "mode"],
        "gauss" | "normalvariate" => &["mu", "sigma"],
        "lognormvariate" => &["mu", "sigma"],
        "expovariate" => &["lambd"],
        "vonmisesvariate" => &["mu", "kappa"],
        "gammavariate" | "betavariate" | "weibullvariate" => &["alpha", "beta"],
        "paretovariate" => &["alpha"],
        "binomialvariate" => &["n", "p"],
        "shuffle" => &["x"],
        "getrandbits" => &["k"],
        "sample" => &["population", "k"],
        "choices" => &["population", "weights"],
        "randbytes" => &["n"],
        "_randbelow" => &["n"],
        _ => return None,
    })
}

/// Keyword-capable `Random` method dispatch on a real generator.
///
/// `methods::call_kw` reaches this through the module dispatcher; the fixed
/// parameter names are bound here so `gen.sample(pop, k=3)` behaves like the
/// proxy path, where the spec binder already moved them into place.
pub(crate) fn random_method_kw(
    obj: i64,
    method: &str,
    args: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
    let Some(parameters) = method_parameters(method) else {
        return random_method(obj, method, args);
    };
    let mut slots: Vec<Option<i64>> = args.iter().map(|&argument| Some(argument)).collect();
    let mut leftover: Vec<(String, i64)> = Vec::new();
    for (name, item) in keywords {
        if let Some(position) = parameters
            .iter()
            .position(|parameter| *parameter == name.as_str())
        {
            if position < slots.len() && slots[position].is_some() {
                return random_type_error(&format!(
                    "{method}() got multiple values for argument '{name}'"
                ));
            }
            if slots.len() <= position {
                slots.resize(position + 1, None);
            }
            slots[position] = Some(*item);
        } else if matches!(
            (method, name.as_str()),
            ("sample", "counts") | ("choices", "cum_weights") | ("choices", "k")
        ) {
            leftover.push((name.clone(), *item));
        } else {
            return random_type_error(&format!(
                "{method}() got an unexpected keyword argument '{name}'"
            ));
        }
    }
    let bound: Vec<i64> = slots
        .into_iter()
        .map(|slot| slot.unwrap_or(NONE))
        .collect();
    let Some(rng) = value::as_random(obj) else {
        return random_type_error("invalid Random receiver");
    };
    let Some((min, max)) = method_arity(method) else {
        return missing_attribute("random.Random", method);
    };
    if let Some(err) = check_random_arity(method, bound.len(), min, max) {
        return err;
    }
    dispatch(rng, method, &bound, &leftover)
}

fn random_call(function: &str, args: &[i64]) -> i64 {
    // Methods reached through the `random.Random` proxy value: the receiver is
    // the cached proxy, and the remaining arguments use the module-level
    // generator.
    if let Some(method) = function.strip_prefix("Random.") {
        if method == "__call__" {
            let seed = if args.len() > 1 { &args[1..] } else { &[][..] };
            return random_call("Random", seed);
        }
        let method_args = args.get(1..).unwrap_or(&[]);
        return random_global_method(method, method_args);
    }
    if function == "Random" {
        return random_construct(args);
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
        let Some((min, max)) = method_arity(method) else {
            return exc::raise_with_message(
                ATTRIBUTE_ERROR,
                &format!("'SystemRandom' object has no attribute '{method}'"),
            );
        };
        if let Some(err) = check_random_arity(method, method_args.len(), min, max) {
            return err;
        }
        return dispatch(rng, method, method_args, &[]);
    }
    if function == "SystemRandom" {
        // Calling the class value yields the cached proxy instance.
        return random_system_proxy();
    }
    dispatch(&GLOBAL_RANDOM, function, args, &[])
}

/// Keyword-capable dispatch mirrored from the legacy `dispatch_kw` arm.
fn random_call_kw_adapter(
    function: &str,
    args: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
    if let Some(method) = function.strip_prefix("Random.") {
        if method == "__call__" {
            return random_call(function, args);
        }
        let method_args = args.get(1..).unwrap_or(&[]);
        return dispatch(&GLOBAL_RANDOM, method, method_args, keywords);
    }
    if let Some(method) = function.strip_prefix("SystemRandom.") {
        if method == "__call__" {
            return random_system_proxy();
        }
        let method_args = args.get(1..).unwrap_or(&[]);
        let state = system_random_state();
        let Some(rng) = value::as_random(state) else {
            return exc::raise_with_message(RUNTIME_ERROR, "SystemRandom state is invalid");
        };
        return dispatch(rng, method, method_args, keywords);
    }
    if function == "choices" {
        return random_choices_keywords(&GLOBAL_RANDOM, args, keywords);
    }
    dispatch(&GLOBAL_RANDOM, function, args, keywords)
}

/// `random._parse_args(arg_list)`: the argparse-shaped helper behind
/// `random.main`. Supports the options the module documents
/// (`-c/--choice`, `-i/--integer`, `-f/--float`) and positional input.
fn random_parse_args(args: &[i64]) -> i64 {
    let argv = args.first().copied().unwrap_or(NONE);
    let mut words: Vec<String> = Vec::new();
    if argv != NONE {
        let iterator = iter::iter_new(argv);
        if exc::pending() {
            return NONE;
        }
        loop {
            let mut item = NONE;
            let status = iter::iter_next(iterator, &mut item);
            if exc::pending() {
                return NONE;
            }
            if status == 0 {
                break;
            }
            let Some(text) = value::as_str(item) else {
                return random_type_error("_parse_args() expects strings");
            };
            words.push(text.to_string());
        }
    }
    let mut choice = NONE;
    let mut integer = NONE;
    let mut float = NONE;
    let mut input: Vec<i64> = Vec::new();
    let mut index = 0usize;
    while index < words.len() {
        match words[index].as_str() {
            "-c" | "--choice" => {
                let mut values = Vec::new();
                index += 1;
                while index < words.len() && !words[index].starts_with('-') {
                    values.push(value::str_alloc(words[index].clone()));
                    index += 1;
                }
                choice = value::list_new(values);
            }
            "-i" | "--integer" => {
                let Some(text) = words.get(index + 1) else {
                    return random_type_error("--integer expects a value");
                };
                let Ok(number) = text.parse::<i64>() else {
                    return random_type_error("invalid integer value");
                };
                integer = encode_int(number);
                index += 2;
            }
            "-f" | "--float" => {
                let Some(text) = words.get(index + 1) else {
                    return random_type_error("--float expects a value");
                };
                let Ok(number) = text.parse::<f64>() else {
                    return random_type_error("invalid float value");
                };
                float = value::float_new(number);
                index += 2;
            }
            _ => {
                input.push(value::str_alloc(words[index].clone()));
                index += 1;
            }
        }
    }
    let input = value::list_new(input);
    let namespace = value::namespace_new(vec![
        ("choice".to_string(), choice),
        ("integer".to_string(), integer),
        ("float".to_string(), float),
        ("input".to_string(), input),
    ]);
    let help = value::str_alloc(
        "usage: random [-h] [-c CHOICE [CHOICE ...] | -i N | -f N] [input ...]"
            .to_string(),
    );
    value::tuple_new(vec![namespace, help])
}

/// `random.main(argv)`: the command-line picker of CPython's module.
///
/// Supports the shapes the official test drives: `--choice`/`-c`,
/// `--integer`/`-i`, `--float`/`-f`, and positional values (choosing among
/// strings, or treating one argument as an integer or float).
fn random_main(args: &[i64]) -> i64 {
    let argv = args.first().copied().unwrap_or(NONE);
    let mut words: Vec<String> = Vec::new();
    if argv != NONE {
        let iterator = iter::iter_new(argv);
        if exc::pending() {
            return NONE;
        }
        loop {
            let mut item = NONE;
            let status = iter::iter_next(iterator, &mut item);
            if exc::pending() {
                return NONE;
            }
            if status == 0 {
                break;
            }
            let Some(text) = value::as_str(item) else {
                return random_type_error("main() expects strings");
            };
            words.push(text.to_string());
        }
    }
    let mut mode = "input";
    let mut position = 0usize;
    if let Some(first) = words.first() {
        match first.as_str() {
            "-c" | "--choice" => {
                mode = "choice";
                position = 1;
            }
            "-i" | "--integer" => {
                mode = "integer";
                position = 1;
            }
            "-f" | "--float" => {
                mode = "float";
                position = 1;
            }
            _ => {}
        }
    }
    let operands = &words[position..];
    match mode {
        "integer" => {
            let Some(text) = operands.first() else {
                return random_type_error("--integer expects a value");
            };
            let Ok(limit) = text.parse::<i64>() else {
                return random_type_error("invalid integer");
            };
            if limit < 1 {
                return exc::raise_with_message(
                    VALUE_ERROR,
                    &format!("empty range in randint(1, {limit})"),
                );
            }
            encode_int(1 + randbelow_usize(&GLOBAL_RANDOM, limit as usize) as i64)
        }
        "float" => {
            let Some(text) = operands.first() else {
                return random_type_error("--float expects a value");
            };
            let Ok(limit) = text.parse::<f64>() else {
                return random_type_error("invalid float");
            };
            value::float_new(limit * GLOBAL_RANDOM.core().next_f64())
        }
        "choice" => {
            if operands.is_empty() {
                return random_type_error("--choice expects at least one value");
            }
            let index = randbelow_usize(&GLOBAL_RANDOM, operands.len());
            value::str_alloc(operands[index].clone())
        }
        _ => {
            if operands.len() == 1 {
                let text = operands[0].clone();
                if let Ok(limit) = text.parse::<i64>() {
                    if limit < 1 {
                        return exc::raise_with_message(
                            VALUE_ERROR,
                            &format!("empty range in randint(1, {limit})"),
                        );
                    }
                    return encode_int(1 + randbelow_usize(&GLOBAL_RANDOM, limit as usize) as i64);
                }
                if let Ok(limit) = text.parse::<f64>() {
                    return value::float_new(limit * GLOBAL_RANDOM.core().next_f64());
                }
                let parts: Vec<&str> = text.split_whitespace().collect();
                if parts.len() > 1 {
                    let index = randbelow_usize(&GLOBAL_RANDOM, parts.len());
                    return value::str_alloc(parts[index].to_string());
                }
                return value::str_alloc(text);
            }
            if operands.is_empty() {
                return value::str_alloc(String::new());
            }
            let index = randbelow_usize(&GLOBAL_RANDOM, operands.len());
            value::str_alloc(operands[index].clone())
        }
    }
}

/// Runtime-only class values and constants of the module.
fn random_getattr(name: &str) -> Option<i64> {
    match name {
        "Random" => Some(random_class_proxy()),
        "SystemRandom" => Some(random_system_proxy()),
        "NV_MAGICCONST" => Some(value::float_new(NV_MAGICCONST)),
        "TWOPI" => Some(value::float_new(TWOPI)),
        "LOG4" => Some(value::float_new(LOG4)),
        "SG_MAGICCONST" => Some(value::float_new(SG_MAGICCONST)),
        "BPF" => Some(encode_int(BPF)),
        "RECIP_BPF" => Some(value::float_new((2.0f64).powi(-BPF as i32))),
        "_e" => Some(value::float_new(std::f64::consts::E)),
        "_pi" => Some(value::float_new(std::f64::consts::PI)),
        "__all__" => Some(random_all()),
        "main" => Some(value::native_function_new("random", "main", 1)),
        "_parse_args" => Some(value::native_function_new("random", "_parse_args", 1)),
        "getstate" => Some(value::native_function_new("random", "getstate", 0)),
        "setstate" => Some(value::native_function_new("random", "setstate", 1)),
        "triangular" => Some(value::native_function_new("random", "triangular", usize::MAX)),
        "lognormvariate" => Some(value::native_function_new(
            "random",
            "lognormvariate",
            usize::MAX,
        )),
        "expovariate" => Some(value::native_function_new("random", "expovariate", usize::MAX)),
        "vonmisesvariate" => Some(value::native_function_new(
            "random",
            "vonmisesvariate",
            usize::MAX,
        )),
        "gammavariate" => Some(value::native_function_new("random", "gammavariate", usize::MAX)),
        "betavariate" => Some(value::native_function_new("random", "betavariate", usize::MAX)),
        "paretovariate" => Some(value::native_function_new(
            "random",
            "paretovariate",
            usize::MAX,
        )),
        "weibullvariate" => Some(value::native_function_new(
            "random",
            "weibullvariate",
            usize::MAX,
        )),
        "binomialvariate" => Some(value::native_function_new(
            "random",
            "binomialvariate",
            usize::MAX,
        )),
        "_exp" => Some(value::native_function_new("math", "exp", 1)),
        "_log" => Some(value::native_function_new("math", "log", 1)),
        "_sqrt" => Some(value::native_function_new("math", "sqrt", 1)),
        "_cos" => Some(value::native_function_new("math", "cos", 1)),
        "_sin" => Some(value::native_function_new("math", "sin", 1)),
        "_floor" => Some(value::native_function_new("math", "floor", 1)),
        "_ceil" => Some(value::native_function_new("math", "ceil", 1)),
        "_log2" => Some(value::native_function_new("math", "log2", 1)),
        "_fabs" => Some(value::native_function_new("math", "fabs", 1)),
        "_isfinite" => Some(value::native_function_new("math", "isfinite", 1)),
        "_acos" => Some(value::native_function_new("math", "acos", 1)),
        _ => None,
    }
}

const EXTRA_NAMES: &[&str] = &[
    "NV_MAGICCONST",
    "TWOPI",
    "LOG4",
    "SG_MAGICCONST",
    "BPF",
    "RECIP_BPF",
    "__all__",
    "main",
    "_parse_args",
    "getstate",
    "setstate",
    "triangular",
    "lognormvariate",
    "expovariate",
    "vonmisesvariate",
    "gammavariate",
    "betavariate",
    "paretovariate",
    "weibullvariate",
    "binomialvariate",
    "_e",
    "_pi",
    "_exp",
    "_log",
    "_sqrt",
    "_cos",
    "_sin",
    "_floor",
    "_ceil",
    "_log2",
    "_fabs",
    "_isfinite",
    "_acos",
];

fn random_names() -> &'static [&'static str] {
    EXTRA_NAMES
}

fn random_all() -> i64 {
    const ALL: &[&str] = &[
        "Random",
        "SystemRandom",
        "betavariate",
        "binomialvariate",
        "choice",
        "choices",
        "expovariate",
        "gammavariate",
        "gauss",
        "getrandbits",
        "getstate",
        "lognormvariate",
        "normalvariate",
        "paretovariate",
        "randbytes",
        "randint",
        "random",
        "randrange",
        "sample",
        "seed",
        "setstate",
        "shuffle",
        "triangular",
        "uniform",
        "vonmisesvariate",
        "weibullvariate",
    ];
    value::list_new(ALL.iter().map(|name| value::str_alloc(name.to_string())).collect())
}

/// `MAX_GETRANDBITS` mirrors `ops::MAX_BIGINT_BITS` (8 Mibit, ~1 MiB of
/// magnitude) so a random draw cannot allocate integers the rest of the
/// runtime refuses to produce.
const MAX_GETRANDBITS: i64 = 1 << 23;

pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(random_call),
    call_kw: Some(random_call_kw_adapter),
    getattr: Some(random_getattr),
    names: Some(random_names),
    function_spec: Some(specs::function_spec),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;
