// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `Math`, which is an object and not a constructor.

use crate::engine::Engine;
use crate::function::Arithmetic;
use crate::value::Value;

/// `Math.round`, rounding a half up rather than away from zero.
///
/// So `-0.5` is `-0` and not `-1`, unlike `f64::round`.
fn round(x: f64) -> f64 {
    if !x.is_finite() || x == 0.0 {
        return x;
    }
    // Not `(x + 0.5).floor()` either, since that addition rounds and is wrong just below a half and
    // for large odd integers.
    let floor = x.floor();
    let rounded = if x - floor >= 0.5 { floor + 1.0 } else { floor };
    // Rounding up from below zero can produce a positive zero where a negative one belongs.
    if rounded == 0.0 && x < 0.0 {
        -0.0
    } else {
        rounded
    }
}

pub(super) fn install(engine: &mut Engine) {
    let object_prototype = engine.realm.object_prototype;
    let math = engine.new_object(object_prototype);
    engine.realm.math = math;
    engine.to_string_tag(math, "Math");

    engine.constant_property(math, "PI", Value::double(std::f64::consts::PI));
    engine.constant_property(math, "E", Value::double(std::f64::consts::E));
    engine.constant_property(math, "LN2", Value::double(std::f64::consts::LN_2));
    engine.constant_property(math, "LN10", Value::double(std::f64::consts::LN_10));
    engine.constant_property(math, "LOG2E", Value::double(std::f64::consts::LOG2_E));
    engine.constant_property(math, "LOG10E", Value::double(std::f64::consts::LOG10_E));
    engine.constant_property(math, "SQRT2", Value::double(std::f64::consts::SQRT_2));
    engine.constant_property(
        math,
        "SQRT1_2",
        Value::double(std::f64::consts::FRAC_1_SQRT_2),
    );

    // The one-argument functions, each naming its arithmetic for calls the machine has an
    // instruction for.
    macro_rules! unary {
        (@kind) => { Arithmetic::UNARY };
        (@kind $kind:ident) => { Arithmetic::$kind };
        ($($name:literal => $f:expr $(, as $kind:ident)?),* $(,)?) => {
            $({
                let function = engine.method(math, $name, 1, |engine, _, args| {
                    let x = engine.to_number(Engine::arg(args, 0))?;
                    let f: fn(f64) -> f64 = $f;
                    Ok(Value::number(f(x)))
                });
                #[rockjumper_jit::jit_abi]
                fn arithmetic(x: f64) -> f64 {
                    let f: fn(f64) -> f64 = $f;
                    f(x)
                }
                let kind = unary!(@kind $($kind)?);
                engine.set_arithmetic(function, Arithmetic { kind, unary: Some(arithmetic) });
            })*
        };
    }
    unary! {
        "abs" => f64::abs, as ABS,
        "floor" => f64::floor, as FLOOR,
        "ceil" => f64::ceil, as CEIL,
        "trunc" => f64::trunc, as TRUNC,
        "sqrt" => f64::sqrt, as SQRT,
        "cbrt" => f64::cbrt,
        "sin" => f64::sin,
        "cos" => f64::cos,
        "tan" => f64::tan,
        "asin" => f64::asin,
        "acos" => f64::acos,
        "atan" => f64::atan,
        "sinh" => f64::sinh,
        "cosh" => f64::cosh,
        "tanh" => f64::tanh,
        "asinh" => f64::asinh,
        "acosh" => f64::acosh,
        "atanh" => atanh,
        "log" => f64::ln,
        "log2" => f64::log2,
        "log10" => f64::log10,
        "log1p" => f64::ln_1p,
        "exp" => exp,
        "expm1" => f64::exp_m1,
        "fround" => |x: f64| f64::from(x as f32),
        "f16round" => |x: f64| crate::ops::typed::from_half(crate::ops::typed::to_half(x)),
    }

    // An arithmetic like the others, called by compiled code with no native frame, Stockcharts
    // called it a quarter of a million times a run through the engine.
    let math_round = engine.free_method(math, "round", 1, |engine, _, args| {
        let x = engine.to_number(Engine::arg(args, 0))?;
        Ok(Value::number(round(x)))
    });
    #[rockjumper_jit::jit_abi]
    fn rounded(x: f64) -> f64 {
        round(x)
    }
    engine.set_arithmetic(
        math_round,
        Arithmetic {
            kind: Arithmetic::UNARY,
            unary: Some(rounded),
        },
    );
    let math_sign = engine.free_method(math, "sign", 1, |engine, _, args| {
        let x = engine.to_number(Engine::arg(args, 0))?;
        Ok(Value::number(signed(x)))
    });
    // The same way as `round`, Basic asked the engine for a sign 35,000 times a run.
    #[rockjumper_jit::jit_abi]
    fn signed(x: f64) -> f64 {
        if x.is_nan() || x == 0.0 {
            x
        } else if x > 0.0 {
            1.0
        } else {
            -1.0
        }
    }
    engine.set_arithmetic(
        math_sign,
        Arithmetic {
            kind: Arithmetic::UNARY,
            unary: Some(signed),
        },
    );
    let max = engine.free_method(math, "max", 2, |engine, _, args| {
        let mut best = f64::NEG_INFINITY;
        let mut saw_nan = false;
        for &value in args {
            let x = engine.to_number(value)?;
            if x.is_nan() {
                saw_nan = true;
            }
            // `Math.max(0, -0)` is `0`, so the sign of a zero has to be looked at.
            if x > best || (x == 0.0 && best == 0.0 && x.is_sign_positive()) {
                best = x;
            }
        }
        Ok(Value::number(if saw_nan { f64::NAN } else { best }))
    });
    engine.set_arithmetic(
        max,
        Arithmetic {
            kind: Arithmetic::MAX,
            unary: None,
        },
    );
    let min = engine.free_method(math, "min", 2, |engine, _, args| {
        let mut best = f64::INFINITY;
        let mut saw_nan = false;
        for &value in args {
            let x = engine.to_number(value)?;
            if x.is_nan() {
                saw_nan = true;
            }
            if x < best || (x == 0.0 && best == 0.0 && x.is_sign_negative()) {
                best = x;
            }
        }
        Ok(Value::number(if saw_nan { f64::NAN } else { best }))
    });
    engine.set_arithmetic(
        min,
        Arithmetic {
            kind: Arithmetic::MIN,
            unary: None,
        },
    );
    let pow = engine.free_method(math, "pow", 2, |engine, _, args| {
        let x = engine.to_number(Engine::arg(args, 0))?;
        let y = engine.to_number(Engine::arg(args, 1))?;
        Ok(Value::number(crate::vm::js_pow(x, y)))
    });
    engine.set_arithmetic(
        pow,
        Arithmetic {
            kind: Arithmetic::POW,
            unary: None,
        },
    );
    engine.free_method(math, "atan2", 2, |engine, _, args| {
        let y = engine.to_number(Engine::arg(args, 0))?;
        let x = engine.to_number(Engine::arg(args, 1))?;
        Ok(Value::number(y.atan2(x)))
    });
    let hypot = engine.free_method(math, "hypot", 2, |engine, _, args| {
        // Every argument is coerced, in order, before any of them is looked at, a `valueOf` that
        // throws throws even when an earlier argument was already infinite.
        let mut numbers = Vec::with_capacity(args.len());
        for &value in args {
            numbers.push(engine.to_number(value)?);
        }
        Ok(Value::number(hypot_of(&numbers)))
    });
    // Of two numbers called by compiled code with no native frame, so a point's `length()` spares a
    // call through the native.
    engine.set_arithmetic(
        hypot,
        Arithmetic {
            kind: Arithmetic::HYPOT,
            unary: None,
        },
    );
    let imul = engine.free_method(math, "imul", 2, |engine, _, args| {
        let a = engine.to_int32(Engine::arg(args, 0))?;
        let b = engine.to_int32(Engine::arg(args, 1))?;
        Ok(Value::int(a.wrapping_mul(b)))
    });
    engine.set_arithmetic(
        imul,
        Arithmetic {
            kind: Arithmetic::IMUL,
            unary: None,
        },
    );
    engine.free_method(math, "clz32", 1, |engine, _, args| {
        let x = engine.to_uint32(Engine::arg(args, 0))?;
        Ok(Value::from(x.leading_zeros()))
    });
    let random = engine.method(math, "random", 0, |engine, _, _| {
        Ok(Value::double(engine.next_random()))
    });
    // Drawn by compiled code with no native frame (`drawn`), for inner loops that draw.
    engine.set_arithmetic(
        random,
        Arithmetic {
            kind: Arithmetic::RANDOM,
            unary: None,
        },
    );
    // It moves the generator, which a preview may not.
    engine.set_effects(random, crate::function::Effects::Any);

    // `Math.sumPrecise`, a list of numbers summed exactly and rounded once, so the order does not
    // change the answer.
    engine.free_method(math, "sumPrecise", 1, |engine, _, args| {
        let items = Engine::arg(args, 0);
        if items.is_nullish() {
            return engine.throw_type_error(
                crate::message::Message::CalledOnNullOrUndefined,
                &["Math.sumPrecise"],
            );
        }
        let (iterator, next) = engine.open_iterator_rooted(items)?;
        let mut adder = Exact::default();
        let mut state = SumState::MinusZero;
        loop {
            engine.count_step()?;
            let result = engine.call(next, iterator, &[])?;
            if !result.is_object() {
                let shown = engine.describe(result);
                return engine.throw_type_error(
                    crate::message::Message::IteratorResultNotAnObject,
                    &[&shown],
                );
            }
            let record = crate::heap::object::ObjectId::from_raw(result.as_handle());
            let done_key = engine.realm.keys.done;
            let done = engine.get(record, done_key)?;
            if engine.to_boolean(done) {
                break;
            }
            let value_key = engine.realm.keys.value;
            let value = engine.get(record, value_key)?;
            if !value.is_number() {
                engine.close_iterator_quietly(iterator);
                let kind = engine.type_of(value);
                return engine.throw_type_error(
                    crate::message::Message::IsNotNumber,
                    &["Iterator value", kind],
                );
            }
            let number = value.as_number();
            if state == SumState::NotANumber {
                continue;
            }
            if number.is_nan() {
                state = SumState::NotANumber;
            } else if number == f64::INFINITY {
                state = if state == SumState::MinusInfinity {
                    SumState::NotANumber
                } else {
                    SumState::PlusInfinity
                };
            } else if number == f64::NEG_INFINITY {
                state = if state == SumState::PlusInfinity {
                    SumState::NotANumber
                } else {
                    SumState::MinusInfinity
                };
            } else if !(number == 0.0 && number.is_sign_negative())
                && matches!(state, SumState::MinusZero | SumState::Finite)
            {
                state = SumState::Finite;
                adder.add(number);
            }
        }
        Ok(Value::number(match state {
            SumState::NotANumber => f64::NAN,
            SumState::PlusInfinity => f64::INFINITY,
            SumState::MinusInfinity => f64::NEG_INFINITY,
            SumState::MinusZero => -0.0,
            SumState::Finite => adder.total(),
        }))
    });

    engine.global_property("Math", Value::object(math.raw()));
}

/// `Math.random`.
impl Engine {
    /// Seeds the generator, so two runs of the same program draw the same numbers.
    ///
    /// What `--random-seed=` is for.
    pub fn seed_random(&mut self, seed: u64) {
        let first = murmur_hash3(seed);
        self.random_state = [first, murmur_hash3(!seed)];
        // Both words zero is the state that means "not seeded yet", and a seed that landed there
        // would be seeded again from the clock at the first call.
        if self.random_state == [0; 2] {
            self.random_state[0] = 1;
        }
    }

    /// The next value from the engine's own `xorshift128+` generator.
    ///
    /// Unseeded, it is seeded once from the system's generator ([`os::random`]).
    ///
    /// [`os::random`]: crate::os::random
    pub(crate) fn next_random(&mut self) -> f64 {
        if self.random_state == [0; 2] {
            self.random_state = crate::os::random::words().unwrap_or_else(|| {
                let clock =
                    u64::try_from(crate::os::time::wall_nanos()).unwrap_or(0x2545_f491_4f6c_dd1d);
                [murmur_hash3(clock), murmur_hash3(!clock)]
            });
            // Both words zero is the state that means "not seeded yet", which a system that
            // answered sixteen zero bytes would leave it in.
            if self.random_state == [0; 2] {
                self.random_state[0] = 1;
            }
        }
        let [state0, state1] = self.random_state;
        let (mut s1, s0) = (state0, state1);
        s1 ^= s1 << 23;
        s1 ^= s1 >> 17;
        s1 ^= s0;
        s1 ^= s0 >> 26;
        self.random_state = [s0, s1];
        // The top 53 bits are the ones a double can hold exactly.
        (s0.wrapping_add(s1) >> 11) as f64 * (1.0 / 9_007_199_254_740_992.0)
    }
}

/// `Math.random()` for compiled code, called by `Op::Float64EngineCall`.
///
/// # Safety
/// `engine` is the running engine, which nothing else holds while compiled code runs.
#[rockjumper_jit::jit_abi]
pub(crate) unsafe fn drawn(engine: *mut Engine) -> f64 {
    // SAFETY: as the caller promises.
    unsafe { (*engine).next_random() }
}

/// `MurmurHash3`'s finalizer, which makes the two state words of a seed.
fn murmur_hash3(mut h: u64) -> u64 {
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h ^ (h >> 33)
}

/// What kind of answer the sum has turned out to be.
///
/// The special ones follow from what was seen, opposite infinities making `NaN`, and only `-0`s
/// making `-0`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SumState {
    /// Nothing but negative zeroes so far.
    MinusZero,
    /// At least one finite number that is not a negative zero.
    Finite,
    /// A positive infinity, and no negative one.
    PlusInfinity,
    /// A negative infinity, and no positive one.
    MinusInfinity,
    /// A `NaN`, or both infinities.
    NotANumber,
}

/// An exact sum, held as a list of non-overlapping doubles.
///
/// Shewchuk's expansion, each addition split into a high part and an exact low part, collapsed once
/// at the end.
#[derive(Default, Debug)]
struct Exact {
    /// The partial sums, smallest first, none of them overlapping.
    parts: Vec<f64>,
    /// The exact total as a whole number of `2^-1074`s, once doubles overflow.
    ///
    /// Every finite double is a whole number of them, so this is exact and cannot overflow.
    big: Option<crate::heap::bigint::BigInt>,
}

/// Above this a partial sum could reach infinity, and an infinity poisons everything after it.
const OVERFLOW_RISK: f64 = 1e300;

impl Exact {
    /// Folds one number in.
    fn add(&mut self, value: f64) {
        if self.big.is_none()
            && (value.abs() > OVERFLOW_RISK
                || self
                    .parts
                    .last()
                    .is_some_and(|last| last.abs() > OVERFLOW_RISK))
        {
            let mut total = crate::heap::bigint::BigInt::zero();
            for &part in &self.parts {
                total = total.add(&scaled(part));
            }
            self.parts.clear();
            self.big = Some(total);
        }
        if let Some(total) = self.big.take() {
            self.big = Some(total.add(&scaled(value)));
            return;
        }
        let mut x = value;
        let mut at = 0;
        for index in 0..self.parts.len() {
            let mut y = self.parts[index];
            if x.abs() < y.abs() {
                std::mem::swap(&mut x, &mut y);
            }
            let high = x + y;
            let low = y - (high - x);
            if low != 0.0 {
                self.parts[at] = low;
                at += 1;
            }
            x = high;
        }
        self.parts.truncate(at);
        self.parts.push(x);
    }

    /// The one double nearest the exact total.
    fn total(&self) -> f64 {
        if let Some(big) = &self.big {
            return unscaled(big);
        }
        let mut n = self.parts.len();
        if n == 0 {
            return 0.0;
        }
        n -= 1;
        let mut high = self.parts[n];
        let mut low = 0.0;
        while n > 0 {
            let x = high;
            n -= 1;
            let y = self.parts[n];
            high = x + y;
            low = y - (high - x);
            if low != 0.0 {
                break;
            }
        }
        // A tie is broken by whatever is left below it, two terms of the same sign past the
        // half-way point round away from zero, and the naive collapse would round to even instead.
        if n > 0
            && ((low < 0.0 && self.parts[n - 1] < 0.0) || (low > 0.0 && self.parts[n - 1] > 0.0))
        {
            let y = low * 2.0;
            let x = high + y;
            if y == x - high {
                high = x;
            }
        }
        high
    }
}

/// A finite double as the whole number of `2^-1074`s it is.
fn scaled(value: f64) -> crate::heap::bigint::BigInt {
    use crate::heap::bigint::BigInt;
    let bits = value.to_bits();
    let raw_exponent = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1u64 << 52) - 1);
    // A subnormal has no implied leading bit and the same exponent as the smallest normal.
    let (mantissa, exponent) = if raw_exponent == 0 {
        (fraction, 0)
    } else {
        (fraction | (1 << 52), raw_exponent - 1)
    };
    let mut out = BigInt::from_u64(mantissa);
    out = shift_up(&out, exponent as usize);
    out.negative = bits >> 63 == 1 && !out.is_zero();
    out
}

/// `value * 2^bits`, built limb by limb because the shift is up to two thousand of them.
fn shift_up(value: &crate::heap::bigint::BigInt, bits: usize) -> crate::heap::bigint::BigInt {
    use crate::heap::bigint::{BigInt, LIMB_BITS, Limb};
    if value.is_zero() {
        return BigInt::zero();
    }
    let (whole, part) = (bits / LIMB_BITS, bits % LIMB_BITS);
    let mut limbs = smallvec::smallvec![0; whole];
    let mut carry: Limb = 0;
    for &limb in &value.limbs {
        limbs.push((limb << part) | carry);
        carry = if part == 0 {
            0
        } else {
            limb >> (LIMB_BITS - part)
        };
    }
    if carry != 0 {
        limbs.push(carry);
    }
    BigInt {
        negative: value.negative,
        limbs,
    }
}

/// How many bits the magnitude takes.
fn bit_length(value: &crate::heap::bigint::BigInt) -> usize {
    match value.limbs.last() {
        None => 0,
        Some(&top) => {
            let bits = crate::heap::bigint::LIMB_BITS;
            (value.limbs.len() - 1) * bits + (bits - top.leading_zeros() as usize)
        }
    }
}

/// The one double nearest a whole number of `2^-1074`s, ties to even.
fn unscaled(total: &crate::heap::bigint::BigInt) -> f64 {
    use crate::heap::bigint::BigInt;
    use std::cmp::Ordering;
    if total.is_zero() {
        return 0.0;
    }
    let magnitude = BigInt {
        negative: false,
        limbs: total.limbs.clone(),
    };
    let bits = bit_length(&magnitude);
    // The smallest double is exactly `2^-1074`, so anything that fits in a significand is exact.
    let value = if bits <= 53 {
        magnitude.to_f64() * f64::from_bits(1)
    } else {
        let shift = bits - 53;
        let divisor = shift_up(&BigInt::from_i64(1), shift);
        let Some((quotient, remainder)) = magnitude.divmod(&divisor) else {
            return f64::NAN;
        };
        let twice = remainder.add(&remainder);
        let odd = quotient.limbs.first().is_some_and(|low| low & 1 == 1);
        let up = match twice.compare(&divisor) {
            Ordering::Greater => true,
            Ordering::Equal => odd,
            Ordering::Less => false,
        };
        let significand = quotient.to_f64() + if up { 1.0 } else { 0.0 };
        // Infinity is the right answer once the sum is past what a double can hold.
        significand * crate::numeric::pow2(shift as i32 - 1074)
    };
    if total.negative { -value } else { value }
}

/// `e` itself for 1, as V8 answers, since the `libm` wasm links gets its last bit wrong.
fn exp(x: f64) -> f64 {
    if x == 1.0 {
        std::f64::consts::E
    } else {
        x.exp()
    }
}

/// `Math.atanh` as fdlibm computes it, on the magnitude, the sign put back after.
///
/// Rust's works on the signed value and loses digits near `-1`.
fn atanh(x: f64) -> f64 {
    let a = x.abs();
    let t = if a < 0.5 {
        let twice = a + a;
        0.5 * (twice + twice * a / (1.0 - a)).ln_1p()
    } else {
        0.5 * ((a + a) / (1.0 - a)).ln_1p()
    };
    t.copysign(x)
}

/// `Math.hypot` of numbers already coerced.
fn hypot_of(numbers: &[f64]) -> f64 {
    // An infinity wins over a `NaN`, the distance is infinite whatever the other legs are.
    if numbers.iter().any(|x| x.is_infinite()) {
        return f64::INFINITY;
    }
    if numbers.iter().any(|x| x.is_nan()) {
        return f64::NAN;
    }
    // Scaled by the largest leg, so that squaring cannot overflow a double that the answer itself
    // would have fitted in, `Math.hypot(1e200, 1e200)` is not `Infinity`.
    let largest = numbers.iter().fold(0.0f64, |a, &b| a.max(b.abs()));
    if largest == 0.0 || !largest.is_finite() {
        return largest;
    }
    // The sum of the squares is Kahan's, so the answer does not depend on the order of the legs.
    let (mut sum, mut compensation) = (0.0f64, 0.0f64);
    for &leg in numbers {
        let scaled = leg.abs() / largest;
        let summand = scaled * scaled - compensation;
        let preliminary = sum + summand;
        compensation = (preliminary - sum) - summand;
        sum = preliminary;
    }
    sum.sqrt() * largest
}

/// `Math.hypot(x, y)` of two numbers, as the built-in answers it.
///
/// C-callable, so a compiled body calls it with no native frame ([`Arithmetic::HYPOT`]).
#[rockjumper_jit::jit_abi]
pub(crate) fn hypot2(x: f64, y: f64) -> f64 {
    hypot_of(&[x, y])
}
