#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::modules::helpers::test_support::*;

#[test]
fn random_getrandbits_draws_the_requested_width() {
    exc::init();
    assert_eq!(as_int(call("random", "getrandbits", &[int(0)])), 0);
    for _ in 0..16 {
        let value = as_int(call("random", "getrandbits", &[int(24)]));
        assert!((0..(1 << 24)).contains(&value), "24-bit draw out of range");
    }
    // Wide requests promote instead of raising OverflowError.
    for bits in [60i64, 61, 64, 65, 100, 129, 512] {
        let drawn = call("random", "getrandbits", &[int(bits)]);
        assert!(!exc::pending(), "getrandbits({bits}) raised");
        let n = as_big(drawn);
        assert!(n.sign() != Sign::Minus);
        assert!(
            n.bits() <= bits as u64,
            "draw of {} bits exceeds {bits}",
            n.bits()
        );
        assert_eq!(value::to_string(drawn), n.to_string());
        let dump = call("json", "dumps", &[drawn]);
        assert!(!exc::pending(), "json.dumps raised");
        assert_eq!(
            value::as_str(dump).expect("json str result"),
            n.to_string().as_str()
        );
    }

    // The bit stream is deterministic for a given seed.
    let seed = int(12345);
    let first = call("random", "Random", &[seed]);
    let second = call("random", "Random", &[seed]);
    let draw =
        |rng| crate::methods::call(rng, b"getrandbits".as_ptr(), 11, 1, [int(200)].as_ptr());
    assert_eq!(as_big(draw(first)), as_big(draw(second)));

    exc::init();
    assert_eq!(call("random", "getrandbits", &[int(-1)]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert_eq!(message(), "Cannot convert negative int");

    // Memory is capped at the runtime-wide BigInt limit.
    exc::init();
    assert_eq!(
        call("random", "getrandbits", &[int(MAX_GETRANDBITS + 1)]),
        NONE
    );
    assert_eq!(exc::pending_tag(), crate::exc::OVERFLOW_ERROR as i64);

    // The same operation is a `Random` method.
    exc::init();
    let rng = call("random", "Random", &[int(5)]);
    let drawn = crate::methods::call(rng, b"getrandbits".as_ptr(), 11, 1, [int(8)].as_ptr());
    assert!(!exc::pending(), "unexpected exception");
    assert!((0..256).contains(&as_int(drawn)));
}

#[test]
fn random_sample_selects_distinct_elements() {
    exc::init();
    let population = value::list_new((0i64..10).map(int).collect());
    for count in [0i64, 1, 5, 10] {
        exc::init();
        let drawn = call("random", "sample", &[population, int(count)]);
        assert!(!exc::pending(), "sample({count}) raised");
        let items = value::as_list(drawn).expect("sample list");
        assert_eq!(items.len(), count as usize);
        let mut numbers: Vec<i64> = items.iter().map(|item| as_int(*item)).collect();
        numbers.sort_unstable();
        numbers.dedup();
        assert_eq!(numbers.len(), count as usize, "sample repeats an element");
        assert!(numbers.iter().all(|n| (0..10).contains(n)));
    }
    // Strings yield a list of one-character strings.
    exc::init();
    let chars = call("random", "sample", &[string("abcdef"), int(3)]);
    assert!(!exc::pending());
    let chars = value::as_list(chars).expect("sample list");
    assert_eq!(chars.len(), 3);
    for item in chars {
        let text = value::as_str(*item).expect("sampled char");
        assert_eq!(text.chars().count(), 1);
        assert!("abcdef".contains(text));
    }
    // Out-of-range counts and non-sequences report the documented errors.
    exc::init();
    assert_eq!(call("random", "sample", &[population, int(-1)]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert_eq!(message(), "Sample larger than population or is negative");
    exc::init();
    assert_eq!(call("random", "sample", &[population, int(11)]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::init();
    assert_eq!(call("random", "sample", &[int(3), int(1)]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
}

#[test]
fn system_random_proxy_exposes_the_secrets_surface() {
    exc::init();
    let proxy = get("random", "SystemRandom");
    assert!(value::as_instance(proxy).is_some());
    assert_eq!(get("random", "SystemRandom"), proxy);
    // Attribute reads yield bound methods, like CPython's class instance.
    let getrandbits = attribute(proxy, "getrandbits");
    assert!(value::as_function(getrandbits).is_some());
    let drawn = call_value(getrandbits, &[int(8)]);
    assert!(!exc::pending());
    assert!(as_int(drawn) < 256);

    // `secrets` also binds `_randbelow`, `choice` and `randbytes`.
    for _ in 0..8 {
        let below = method(proxy, "_randbelow", &[int(4)]);
        assert!(!exc::pending(), "_randbelow raised");
        assert!((0..4).contains(&as_int(below)));
    }
    let picked = method(proxy, "choice", &[value::list_new(vec![int(1), int(2)])]);
    assert!((1..=2).contains(&as_int(picked)));
    let bytes_value = method(proxy, "randbytes", &[int(8)]);
    assert!(!exc::pending(), "randbytes raised");
    assert_eq!(
        value::as_bytes(bytes_value).map(|bytes| bytes.len()),
        Some(8)
    );
    // The module call still produces the proxy (callable class value).
    assert_eq!(call("random", "SystemRandom", &[]), proxy);
}

#[test]
fn random_system_random_draws_from_operating_system_entropy() {
    exc::init();
    let draw = |rng: i64, name: &str, args: &[i64]| {
        crate::methods::call(rng, name.as_ptr(), name.len(), args.len(), args.as_ptr())
    };
    // `SystemRandom` is a module member; its seed is optional and ignored.
    assert!(!exc::pending());
    let rng = call("random", "SystemRandom", &[]);
    assert!(!exc::pending(), "SystemRandom() raised");
    assert_eq!(draw(rng, "seed", &[int(7)]), NONE);
    assert!(!exc::pending(), "SystemRandom.seed(7) raised");
    // Even a seed type the ordinary generator rejects is ignored.
    let text_seed = string("not a seed");
    assert_eq!(draw(rng, "seed", &[text_seed]), NONE);
    assert!(!exc::pending(), "SystemRandom.seed(str) raised");

    let mut floats = Vec::new();
    for _ in 0..16 {
        let drawn = value::as_float(draw(rng, "random", &[])).expect("random() float");
        assert!((0.0..1.0).contains(&drawn), "random() out of range");
        floats.push(drawn);
    }
    floats.dedup();
    assert!(floats.len() > 1, "OS entropy must not repeat one draw");
    for _ in 0..16 {
        let drawn = as_int(draw(rng, "randint", &[int(5), int(7)]));
        assert!((5..=7).contains(&drawn), "randint out of range");
    }
    for _ in 0..16 {
        let drawn = as_int(draw(rng, "randrange", &[int(3), int(9), int(2)]));
        assert!((3..9).contains(&drawn) && drawn % 2 == 1);
    }
    let drawn = value::as_float(draw(rng, "uniform", &[int(2), int(4)])).expect("uniform");
    assert!((2.0..=4.0).contains(&drawn));
    for bits in [1i64, 8, 64, 100] {
        let drawn = draw(rng, "getrandbits", &[int(bits)]);
        assert!(!exc::pending(), "getrandbits({bits}) raised");
        assert!(as_big(drawn).bits() <= bits as u64);
    }
    let sequence = value::list_new(vec![int(1), int(2), int(3)]);
    let picked = as_int(draw(rng, "choice", &[sequence]));
    assert!((1..=3).contains(&picked));
    let sampled = draw(rng, "sample", &[sequence, int(2)]);
    assert!(!exc::pending());
    let sampled = value::as_list(sampled).expect("sample list");
    assert_eq!(sampled.len(), 2);
    assert_ne!(as_int(sampled[0]), as_int(sampled[1]));

    // shuffle permutes the caller's list in place, keeping its elements.
    let shuffled = value::list_new((0i64..8).map(int).collect());
    assert_eq!(draw(rng, "shuffle", &[shuffled]), NONE);
    assert!(!exc::pending());
    let mut items: Vec<i64> = value::as_list(shuffled)
        .expect("shuffled list")
        .iter()
        .map(|item| as_int(*item))
        .collect();
    items.sort_unstable();
    assert_eq!(items, (0i64..8).collect::<Vec<i64>>());

    // An omitted seed slot (keyword binder fills `None`) also works.
    exc::init();
    let seeded = call("random", "SystemRandom", &[NONE]);
    assert!(!exc::pending());
    assert!(value::as_float(draw(seeded, "random", &[])).is_some());
    exc::init();
    assert!(call("random", "SystemRandom", &[string("seed")]) != NONE);
    assert!(!exc::pending());
}

#[test]
fn random_class_value_exposes_generator_methods() {
    exc::init();
    let proxy = get("random", "Random");
    assert_eq!(proxy, get("random", "Random"));
    assert!(value::as_instance(proxy).is_some());
    // The class value carries the methods, and reading one yields a bound
    // callable.
    let getrandbits = crate::core::methods::getattr(proxy, b"getrandbits".as_ptr(), 11);
    assert!(!exc::pending(), "{}", message());
    assert!(value::as_function(getrandbits).is_some());
    // Calling the class value constructs a real generator.
    let rng = call_value(proxy, &[int(7)]);
    assert!(!exc::pending(), "{}", message());
    assert!(value::as_random(rng).is_some());
    let first = method(rng, "getrandbits", &[int(32)]);
    assert!(!exc::pending(), "{}", message());
    assert!(value::as_integer(first).is_some());
    // Methods reached through the class value use the module generator and
    // stay callable.
    let drawn = method(proxy, "getrandbits", &[int(16)]);
    assert!(!exc::pending(), "{}", message());
    assert!((0..(1 << 16)).contains(&as_int(drawn)));
}

#[test]
fn random_gauss_and_normalvariate_are_seeded_draws() {
    // The same seed produces the same draw on independent generators (the
    // module-level generator is shared, so the test uses instances).
    let first = call("random", "Random", &[int(12345)]);
    let gauss = as_float(method(first, "gauss", &[]));
    assert!(gauss.is_finite());
    let second = call("random", "Random", &[int(12345)]);
    assert_eq!(as_float(method(second, "gauss", &[])), gauss);
    let normal = as_float(method(first, "normalvariate", &[]));
    assert!(normal.is_finite());

    // Both defaults and keyword binding reach `mu`/`sigma`; a zero sigma
    // pins the result to `mu`.
    assert!(value::as_float(call("random", "normalvariate", &[])).is_some());
    assert_eq!(
        as_float(call_kw(
            "random",
            "gauss",
            &[],
            &[
                ("mu", value::float_new(2.0)),
                ("sigma", value::float_new(0.0)),
            ],
        )),
        2.0
    );
    assert_eq!(
        as_float(call(
            "random",
            "gauss",
            &[value::float_new(10.0), value::float_new(0.0)]
        )),
        10.0
    );
    assert_eq!(
        as_float(call(
            "random",
            "normalvariate",
            &[value::float_new(10.0), value::float_new(0.0)]
        )),
        10.0
    );

    // The Random proxy exposes the same draws.
    let rng = call("random", "Random", &[int(9)]);
    assert_eq!(
        as_float(method(
            rng,
            "normalvariate",
            &[value::float_new(5.0), value::float_new(0.0)]
        )),
        5.0
    );
    assert!(value::as_float(method(rng, "gauss", &[])).is_some());
    assert!(value::as_instance(get("random", "Random")).is_some());
}

#[test]
fn randrange_and_randint_accept_arbitrary_precision_bounds() {
    exc::init();
    let big = |text: &str| {
        value::bigint_new(BigInt::parse_bytes(text.as_bytes(), 10).expect("big integer literal"))
    };
    let low = big("-10000000000000000000000000000000000000000");
    let high = big("10000000000000000000000000000000000000000");
    let low_value = value::to_bigint(low).expect("big integer");
    let high_value = value::to_bigint(high).expect("big integer");
    for _ in 0..32 {
        let drawn = call("random", "randrange", &[low, high]);
        assert!(!exc::pending(), "randrange raised: {}", message());
        let drawn = value::to_bigint(drawn).expect("integer draw");
        assert!(drawn >= low_value && drawn < high_value);
    }

    // A wide step keeps the draw on the progression and inside the range.
    let stop = big("1000000000000000000000000000000000000000");
    let step = big("100000000000000000000000000000000000000");
    let stop_value = value::to_bigint(stop).expect("big integer");
    let step_value = value::to_bigint(step).expect("big integer");
    for _ in 0..16 {
        let drawn = call("random", "randrange", &[int(0), stop, step]);
        assert!(!exc::pending(), "wide-step randrange raised: {}", message());
        let drawn = value::to_bigint(drawn).expect("integer draw");
        assert!(drawn >= BigInt::from(0) && drawn < stop_value);
        assert_eq!(&drawn % &step_value, BigInt::from(0));
    }

    // A negative wide step counts down from `start` without touching `stop`.
    let down = big("100000000000000000000000000000000000000000");
    let down_step = big("-10000000000000000000000000000000000000000");
    let down_value = value::to_bigint(down).expect("big integer");
    let down_step_value = value::to_bigint(down_step).expect("big integer");
    for _ in 0..16 {
        let drawn = call("random", "randrange", &[down, int(0), down_step]);
        assert!(!exc::pending(), "downward randrange raised: {}", message());
        let drawn = value::to_bigint(drawn).expect("integer draw");
        assert!(drawn > BigInt::from(0) && drawn <= down_value);
        assert_eq!(&drawn % &down_step_value, BigInt::from(0));
    }

    // A one-argument `randrange` draws below an arbitrary-precision stop.
    let drawn = call("random", "randrange", &[high]);
    assert!(!exc::pending(), "one-argument randrange raised: {}", message());
    let drawn = value::to_bigint(drawn).expect("integer draw");
    assert!(drawn >= BigInt::from(0) && drawn < high_value);

    // `randint` is inclusive at both arbitrary-precision endpoints.
    for _ in 0..16 {
        let drawn = call("random", "randint", &[low, high]);
        assert!(!exc::pending(), "randint raised: {}", message());
        let drawn = value::to_bigint(drawn).expect("integer draw");
        assert!(drawn >= low_value && drawn <= high_value);
    }

    // The `Random` method dispatch shares the implementation.
    let rng = call("random", "Random", &[int(12345)]);
    let drawn = crate::methods::call(rng, b"randrange".as_ptr(), 9, 2, [low, high].as_ptr());
    assert!(!exc::pending(), "Random.randrange raised: {}", message());
    let drawn = value::to_bigint(drawn).expect("integer draw");
    assert!(drawn >= low_value && drawn < high_value);

    // Empty big ranges and wide zero steps keep CPython's ValueError.
    exc::init();
    assert_eq!(call("random", "randrange", &[big("5"), big("5")]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::init();
    assert_eq!(
        call(
            "random",
            "randrange",
            &[int(0), big("100000000000000000000"), big("0")],
        ),
        NONE
    );
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::init();
    assert_eq!(call("random", "randint", &[big("9"), big("5")]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
}

#[test]
fn random_mt19937_matches_cpython_seeded_sequences() {
    exc::init();
    // CPython 3.14 `random.Random(3456147).random()` bit patterns.
    let rng = call("random", "Random", &[int(3_456_147)]);
    let expected = [
        0x3fea_c362_300d_90d2u64,
        0x3fe9_d16f_7436_5005,
        0x3fe1_ebb4_352e_4c4d,
        0x3fe1_a742_2abf_9c11,
    ];
    for bits in expected {
        let draw = method(rng, "random", &[]);
        assert!(!exc::pending(), "{}", message());
        assert_eq!(as_float(draw).to_bits(), bits);
    }

    // `getrandbits(100)` and `randrange(2**99)` after seed 1234567.
    let rng = call("random", "Random", &[int(1_234_567)]);
    let drawn = method(rng, "getrandbits", &[int(100)]);
    assert_eq!(
        as_big(drawn),
        BigInt::parse_bytes(b"97904845777343510404718956115", 10).unwrap()
    );
    // String seeds: version 1 uses the Python-2 string hash, version 2 the
    // SHA-512 expansion (`int.from_bytes(a + sha512(a).digest())`).
    let rng = call("random", "Random", &[int(0)]);
    assert_eq!(method(rng, "seed", &[string("nofar"), int(1)]), NONE);
    assert!(!exc::pending(), "{}", message());
    assert_eq!(
        as_float(method(rng, "random", &[])).to_bits(),
        0x3fe8_6453_1450_5ad7
    );
    assert_eq!(
        method(rng, "seed", &[string("the quick brown fox"), int(2)]),
        NONE
    );
    assert!(!exc::pending(), "{}", message());
    assert_eq!(
        as_float(method(rng, "random", &[])).to_bits(),
        0x3fc1_239d_dfb1_1b7c
    );

    let rng = call("random", "Random", &[int(1_234_567)]);
    let big_stop = value::bigint_new(BigInt::from(1u64) << 99);
    let drawn = method(rng, "randrange", &[big_stop]);
    assert_eq!(
        as_big(drawn),
        BigInt::parse_bytes(b"97904845777343510404718956115", 10).unwrap()
    );
}

#[test]
fn random_getstate_setstate_roundtrip() {
    exc::init();
    let rng = call("random", "Random", &[int(0)]);
    let draw_sequence = |rng| -> Vec<u64> {
        (0..5)
            .map(|_| as_float(method(rng, "random", &[])).to_bits())
            .collect()
    };
    let first = draw_sequence(rng);
    let state = method(rng, "getstate", &[]);
    assert!(!exc::pending(), "{}", message());
    let outer = value::as_tuple(state).expect("state tuple");
    assert_eq!(outer.len(), 3);
    assert_eq!(as_int(outer[0]), 3);
    let internal = value::as_tuple(outer[1]).expect("internal state tuple");
    assert_eq!(internal.len(), 625);
    let index = as_int(internal[624]);
    assert!((0..=624).contains(&index));
    let second = draw_sequence(rng);
    assert_ne!(first, second);

    // Restoring the saved state replays the same sequence.
    assert_eq!(method(rng, "setstate", &[state]), NONE);
    assert!(!exc::pending(), "{}", message());
    assert_eq!(draw_sequence(rng), second);

    // A version-2 state (the pickle format) is accepted too.
    let version2 = value::tuple_new(vec![int(2), outer[1], NONE]);
    assert_eq!(method(rng, "setstate", &[version2]), NONE);
    assert!(!exc::pending(), "{}", message());
    assert_eq!(draw_sequence(rng), second);

    // Invalid states are rejected without changing the generator.
    exc::init();
    assert_eq!(method(rng, "setstate", &[int(1)]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
    let short = value::tuple_new(vec![int(3), value::tuple_new(vec![int(1)]), NONE]);
    assert_eq!(method(rng, "setstate", &[short]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
    let saved = method(rng, "getstate", &[]);
    let first_draw = as_float(method(rng, "random", &[])).to_bits();
    let mut broken = value::as_tuple(outer[1]).unwrap().to_vec();
    broken[0] = string("not-a-number");
    let broken = value::tuple_new(vec![
        int(3),
        value::tuple_new(broken),
        NONE,
    ]);
    exc::init();
    assert_eq!(method(rng, "setstate", &[broken]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
    // The rejected state must not advance or corrupt the generator: the next
    // draw is the saved state's second draw, and replaying the saved state
    // reproduces both.
    let second_draw = as_float(method(rng, "random", &[])).to_bits();
    assert_eq!(method(rng, "setstate", &[saved]), NONE);
    assert_eq!(as_float(method(rng, "random", &[])).to_bits(), first_draw);
    assert_eq!(as_float(method(rng, "random", &[])).to_bits(), second_draw);
}

#[test]
fn random_randrange_sample_and_choices_basics() {
    exc::init();
    let rng = call("random", "Random", &[int(8_675_309)]);
    let population = value::range_new(0, 10, 1);

    // CPython's `sample(range(10), 3)` for this seed: [6, 3, 4].
    let rng_ref = value::as_random(rng).unwrap();
    let sampled = dispatch(rng_ref, "sample", &[population, int(3)], &[]);
    assert!(!exc::pending(), "{}", message());
    let sampled = value::as_list(sampled).expect("sample list");
    let picked: Vec<i64> = sampled.iter().map(|&item| as_int(item)).collect();
    assert_eq!(picked, vec![6, 3, 4]);

    // Uniform choices are `floor(random() * n)`; cum_weights=range(1, n+1)
    // must select the same indexes for the same seed.
    let rng = call("random", "Random", &[int(0)]);
    let rng_ref = value::as_random(rng).unwrap();
    let uniform = dispatch(rng_ref, "choices", &[population], &[("k".to_string(), int(5))]);
    assert!(!exc::pending(), "{}", message());
    let uniform: Vec<i64> = value::as_list(uniform)
        .unwrap()
        .iter()
        .map(|&item| as_int(item))
        .collect();
    assert_eq!(uniform, vec![8, 7, 4, 2, 5]);

    let rng = call("random", "Random", &[int(0)]);
    let rng_ref = value::as_random(rng).unwrap();
    let cumulative = value::list_new((1i64..=10).map(int).collect());
    let weighted = dispatch(
        rng_ref,
        "choices",
        &[population],
        &[
            ("cum_weights".to_string(), cumulative),
            ("k".to_string(), int(5)),
        ],
    );
    assert!(!exc::pending(), "{}", message());
    let weighted: Vec<i64> = value::as_list(weighted)
        .unwrap()
        .iter()
        .map(|&item| as_int(item))
        .collect();
    assert_eq!(weighted, uniform);

    // Empty ranges and non-integer arguments report CPython's errors.
    exc::init();
    assert_eq!(method(rng, "randrange", &[int(3), int(3)]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
    let drawn = method(rng, "randrange", &[int(0), int(10), int(2)]);
    assert!(!exc::pending(), "{}", message());
    assert!((0..10).contains(&as_int(drawn)) && as_int(drawn) % 2 == 0);
    let drawn = method(rng, "randint", &[int(2), int(2)]);
    assert_eq!(as_int(drawn), 2);

    // Sample larger than the population is a ValueError, not a crash.
    exc::init();
    let rng_ref = value::as_random(rng).unwrap();
    assert_eq!(dispatch(rng_ref, "sample", &[population, int(11)], &[]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        exc::clear();
}
