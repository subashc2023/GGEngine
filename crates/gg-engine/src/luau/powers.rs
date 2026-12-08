//! Tests of scripts' powers: libm's `pow`, bit for bit, however a script computes one.
//!
//! Luau computes a power in its compiler, for constants, and in its VM, by one instruction for a
//! constant exponent and another for any. The engine's patch has each call libm's
//! ([`gg_luau_pow`](super::hooks::gg_luau_pow)).

use gg_core::math::libm;

use super::bytecode::count;
use super::compile::compiled;
use super::tests::called;
use super::{Held, Host};
use crate::ecs::mix64;
use crate::grant::Grant;
use crate::{Rng, World};

/// `^`'s opcodes, by their values in `LuauOpcode`: of two registers, and of a register and a
/// constant exponent.
const POW: u8 = 38;
const POWK: u8 = 44;

/// The hash of every case's power, alike on each platform. It changes with libm and the cases.
const REFERENCE: u64 = 0xf7ca_4915_a2ad_9452;

/// Bases where a `pow` takes a path of its own, beside those [`drawn`] adds.
const BASES: [f64; 38] = [
    0.0,
    -0.0,
    1.0,
    -1.0,
    2.0,
    -2.0,
    0.5,
    -0.5,
    3.0,
    -3.0,
    10.0,
    -10.0,
    0.1,
    -0.1,
    1.1,
    255.0,
    f64::INFINITY,
    f64::NEG_INFINITY,
    f64::NAN,
    // The least subnormals, others, and the least normal numbers.
    5e-324,
    -5e-324,
    1e-310,
    -1e-310,
    f64::MIN_POSITIVE,
    -f64::MIN_POSITIVE,
    f64::MAX,
    f64::MIN,
    // Next to 1, where only a large exponent moves them.
    1.0 + f64::EPSILON,
    1.0 - f64::EPSILON,
    -1.0 - f64::EPSILON,
    1.000_000_1,
    0.999_999_9,
    // Past 2^53, where every number is whole and even.
    9_007_199_254_740_993.0,
    1e16,
    1e154,
    -1e154,
    1e-154,
    1e-162,
];

/// Exponents where a `pow` takes a path of its own, beside those [`drawn`] adds. Luau's VM, without
/// the engine's patch, computes constant exponents of 2, 0.5 and 3 without `pow`.
const EXPONENTS: [f64; 46] = [
    0.0,
    -0.0,
    1.0,
    -1.0,
    2.0,
    -2.0,
    3.0,
    -3.0,
    0.5,
    -0.5,
    4.0,
    5.0,
    7.0,
    -7.0,
    10.0,
    0.25,
    0.1,
    1.5,
    -1.5,
    2.4,
    1.0 / 3.0,
    1.0 / 2.4,
    100.0,
    101.0,
    -101.0,
    // Where powers of 2 overflow, turn subnormal and underflow.
    1023.0,
    1024.0,
    -1022.0,
    -1023.0,
    -1074.0,
    -1075.0,
    f64::INFINITY,
    f64::NEG_INFINITY,
    f64::NAN,
    5e-324,
    1e-310,
    f64::MIN_POSITIVE,
    f64::EPSILON,
    // Past 2^31 and 2^64, and the last odd number.
    2_147_483_649.0,
    -2_147_483_649.0,
    9_007_199_254_740_991.0,
    -9_007_199_254_740_991.0,
    9_007_199_254_740_992.0,
    1e15,
    1e300,
    -1e300,
];

/// `edges`, and `more` numbers from `rng`, of either sign and of magnitudes from 2^-`reach` up to
/// 2^`reach`.
fn drawn(edges: &[f64], rng: &mut Rng, more: usize, reach: u64) -> Vec<f64> {
    let draws = (0..more).map(|_| {
        let bits = rng.next_u64();
        let power = 1023 - reach + rng.below(2 * reach as usize) as u64;
        f64::from_bits((bits & (1 << 63 | ((1 << 52) - 1))) | (power << 52))
    });
    edges.iter().copied().chain(draws).collect()
}

/// `x` as a constant expression of a script's.
fn literal(x: f64) -> String {
    match x {
        _ if x.is_nan() => "(0/0)".to_owned(),
        f64::INFINITY => "(1/0)".to_owned(),
        f64::NEG_INFINITY => "(-1/0)".to_owned(),
        _ => format!("({x:?})"),
    }
}

/// `x`'s bits, every NaN's as one, as the world's hash takes them: arithmetic leaves a NaN's sign
/// and payload to the platform.
fn bits(x: f64) -> u64 {
    if x.is_nan() {
        0x7ff8_0000_0000_0000
    } else {
        x.to_bits()
    }
}

/// A power has libm's bits by each way a script computes it, a game's and a mod's:
///
/// - folded by the compiler;
/// - by the VM, of a constant exponent and of a variable one, as `^` and `^=`, of a base that's a
///   number or a string;
/// - by `math.pow`.
///
/// So a value moved from a constant into a variable changes no result, and neither does the
/// platform, as the reference hash checks.
#[test]
fn a_power_has_libm_s_bits_however_a_script_computes_it() {
    let mut rng = Rng::new(0x9e37_79b9);
    let bases = drawn(&BASES, &mut rng, 34, 12);
    let exponents = drawn(&EXPONENTS, &mut rng, 26, 8);
    // A string isn't read as a number where it's written as an infinity or a NaN.
    let texts: Vec<mlua::Either<String, f64>> = (bases.iter())
        .map(|&x| match x.is_finite() {
            true => mlua::Either::Left(format!("{x:?}")),
            false => mlua::Either::Right(x),
        })
        .collect();
    let each = |power: &str| {
        format!(
            "local xs, y = ...\nlocal powers = {{}}\n\
             for i, x in xs do {power} powers[i] = x end\nreturn powers"
        )
    };
    let held = Held::new("powers".to_owned(), Grant::default());
    let mut hosts = [None, Some((held, 1 << 26))].map(|held| Host::new(held).expect("Luau starts"));
    let mut world = World::default();
    let mut hash = 0;
    let mut differ = Vec::new();
    for &y in &exponents {
        let powers: Vec<f64> = bases.iter().map(|&x| libm::pow(x, y)).collect();
        for &power in &powers {
            hash = mix64(hash ^ bits(power));
        }
        let k = literal(y);
        let folded: String = (bases.iter())
            .map(|&x| format!("{} ^ {k},\n", literal(x)))
            .collect();
        let (constant, assigned) = (format!("x = x ^ {k}"), format!("x ^= {k}"));
        // Each way, its chunk, and its instructions: those of a variable exponent, and of a
        // constant one.
        let ways = [
            ("folded", format!("return {{\n{folded}}}"), [0, 0]),
            ("x ^ constant", each(&constant), [0, 1]),
            ("x ^= constant", each(&assigned), [0, 1]),
            ("string ^ constant", each(&constant), [0, 1]),
            ("x ^ y", each("x = x ^ y"), [1, 0]),
            ("x ^= y", each("x ^= y"), [1, 0]),
            ("string ^ y", each("x = x ^ y"), [1, 0]),
            ("math.pow", each("x = math.pow(x, y)"), [0, 0]),
        ];
        for (way, text, instructions) in &ways {
            let bytecode = compiled("powers.luau", text).expect("compiles").bytecode;
            let counted = [POW, POWK].map(|opcode| count(&bytecode, opcode).expect("bytecode"));
            assert_eq!(counted, *instructions, "{way}: {text}");
            for host in &mut hosts {
                let given: Vec<f64> = match way.starts_with("string") {
                    true => called(host, &mut world, text, (texts.clone(), y)),
                    false => called(host, &mut world, text, (bases.clone(), y)),
                }
                .expect("powers");
                assert_eq!(given.len(), bases.len(), "{way}");
                for ((&x, &power), &given) in bases.iter().zip(&powers).zip(&given) {
                    if bits(given) != bits(power) {
                        differ.push(format!("{way}: {x:?} ^ {y:?} is {given:?}, not {power:?}"));
                    }
                }
            }
        }
    }
    let shown = &differ[..differ.len().min(20)];
    assert!(differ.is_empty(), "{} differ: {shown:#?}", differ.len());
    let cases = bases.len() * exponents.len();
    assert_eq!(hash, REFERENCE, "{cases} powers' hash, {hash:#018x}");
}
