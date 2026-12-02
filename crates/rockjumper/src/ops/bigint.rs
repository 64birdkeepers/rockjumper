// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Where `BigInt` meets the rest of the language.
//!
//! `1n + 1` is a `TypeError`, as mixing an exact integer with a float silently would be wrong
//! where nothing could see. Only the comparisons, whose answer is exact, and `==`, which compares
//! mathematical values, take one of each.

use crate::JsResult;
use crate::engine::Engine;
use crate::heap::bigint::{Asks, BigInt, BigIntId, BigRef, Stop};
use crate::message::Message;
use crate::ops::convert::Hint;
use crate::value::Value;

/// The limbs from which products, quotients and remainders take the long way, in halves.
///
/// The termination word is asked between the pieces.
const LONG_ROOM: usize = 256;

/// The transient bytes from which a long operation asks the budget first ([`ntt::transient_bytes`]).
///
/// [`ntt::transient_bytes`]: crate::heap::ntt::transient_bytes
const TRANSIENT_CHECKED_FROM: usize = 64 << 20;

/// The limbs from which a number's cell asks the budget first ([`Engine::room_for_cell`]), a
/// megabyte.
const CELL_CHECKED_FROM: usize = 1 << 17;

/// The limbs from which a number's cell counts as more than one allocation ([`Engine::count_cell`]),
/// a kilobyte, so that a collection comes no later than about twelve times what its count says.
const COUNTED_FROM: usize = 1 << 7;

/// Whether a text is parsed asking the termination word, its joins taking the long way.
#[inline]
pub(crate) fn is_long_text(text: &str) -> bool {
    text.len() >= 1 << 12
}

/// What a long operation asks, the termination word of the engine's handle, none without one.
pub(crate) fn stop_of(interrupt: Option<&crate::host::Interrupt>) -> Option<Stop<'_>> {
    interrupt.map(|interrupt| Stop(interrupt.stop_atomic()))
}

impl Engine {
    /// The termination handle a long operation asks ([`stop_of`]).
    pub(crate) fn bigint_interrupt(&self) -> Option<crate::host::Interrupt> {
        self.interrupt.clone()
    }

    /// After a long operation, the termination that stopped it, if one did.
    ///
    /// # Errors
    /// Refuses a long operation whose transforms, `bytes` outside the heap that the collector never
    /// sees, would take it past its budget, asked of the counters alone.
    ///
    /// # Errors
    /// A `RangeError` past the budget.
    fn room_for_transforms(&mut self, bytes: usize) -> JsResult<()> {
        if bytes >= TRANSIENT_CHECKED_FROM
            && self.past_budget(self.heap_figure().saturating_add(bytes))
            && (self.heap_limit_holds()
                || self.past_budget(self.heap_figure().saturating_add(bytes)))
        {
            return Err(self.range_error("out of memory: the heap is full"));
        }
        Ok(())
    }

    /// Refuses a number of `room` limbs whose cell would take the heap past its budget, asked before
    /// it is made, since nothing may collect between its operands and its cell.
    ///
    /// # Errors
    /// The engine's out-of-memory error past the budget.
    #[inline(always)]
    fn room_for_cell(&mut self, room: usize) -> JsResult<()> {
        if room < CELL_CHECKED_FROM {
            return Ok(());
        }
        self.room_for_long_cell(room)
    }

    /// [`Engine::room_for_cell`] of a long number.
    #[cold]
    #[inline(never)]
    fn room_for_long_cell(&mut self, room: usize) -> JsResult<()> {
        let bytes = room
            .saturating_add(1)
            .saturating_mul(crate::heap::cage::GRANULE);
        if self.past_budget(self.heap_figure().saturating_add(bytes))
            && (self.heap_limit_holds()
                || self.past_budget(self.heap_figure().saturating_add(bytes)))
        {
            return Err(self.heap_limit_error());
        }
        self.note_large_allocation(self.heap_figure().saturating_add(bytes), bytes);
        Ok(())
    }

    /// The termination, its answer unfinished.
    pub(crate) fn after_long(&mut self) -> JsResult<()> {
        if self.poll_interrupt_in_native() {
            return Err(Value::UNDEFINED);
        }
        Ok(())
    }

    /// A long number's digits in `radix` ([`BigInt::has_long_digits`]), stopped by a termination.
    ///
    /// # Errors
    /// The termination.
    #[cold]
    #[inline(never)]
    pub(crate) fn bigint_digits(&mut self, value: Value, radix: u32) -> JsResult<Vec<u8>> {
        // The top division's products are of half the number's length twice over.
        let len = self.bigint_of(value).limbs.len();
        self.room_for_transforms(crate::heap::ntt::transient_bytes(len / 2, len + 2))?;
        let interrupt = self.bigint_interrupt();
        let digits = self
            .bigint_of(value)
            .long_radix_digits(radix, stop_of(interrupt.as_ref()));
        self.after_long()?;
        Ok(digits)
    }

    /// `StringToBigInt` of a long text ([`is_long_text`]), stopped where the engine is terminated.
    ///
    /// # Errors
    /// The termination.
    #[cold]
    #[inline(never)]
    pub(crate) fn bigint_of_long_text(&mut self, text: &str) -> JsResult<Option<BigInt>> {
        let interrupt = self.bigint_interrupt();
        let parsed = parse_long_literal(text, stop_of(interrupt.as_ref()));
        self.after_long()?;
        Ok(parsed)
    }

    /// Puts a whole number in a cell of its own, as a value.
    ///
    /// Counted as the allocation units its cell takes ([`Engine::count_cell`]), so a loop making
    /// only `BigInt`s still asks for collections.
    pub(crate) fn new_bigint<L: std::ops::Deref<Target = [crate::heap::bigint::Limb]>>(
        &mut self,
        value: &BigInt<L>,
    ) -> Value {
        self.count_cell(value.limbs.len());
        self.note_allocation();
        let id = self.bigints.alloc(value);
        Value::bigint(id.raw())
    }

    /// A number's cell of `room` limbs made, counted as the allocation units its bytes are, so that
    /// long numbers made one after another bring a collection as their bytes say.
    ///
    /// The one unit every cell is is counted where it is handed out ([`Engine::made_bigint`]).
    #[inline(always)]
    fn make_bigint(
        &mut self,
        room: usize,
        write: impl FnOnce(&mut [crate::heap::bigint::Limb]) -> (bool, usize),
    ) -> BigIntId {
        self.count_cell(room);
        self.bigints.make(room, write)
    }

    /// The units past one a cell of `room` limbs takes, counted, where it is long.
    #[inline(always)]
    fn count_cell(&mut self, room: usize) {
        if room >= COUNTED_FROM {
            self.count_long_cell(room);
        }
    }

    /// [`Engine::count_cell`] of a long number.
    #[cold]
    #[inline(never)]
    fn count_long_cell(&mut self, room: usize) {
        let unit = crate::engine::ALLOCATION_GRANULES as usize;
        self.note_allocations((room + 1) / unit);
    }

    /// The number a value holds, which the caller knows it is, read where it lies.
    #[must_use]
    pub(crate) fn bigint_of(&self, value: Value) -> BigRef<'_> {
        self.bigints.get(BigIntId::from_raw(value.as_handle()))
    }

    /// `ToBigInt`, what the language accepts as one.
    ///
    /// # Errors
    /// A `TypeError` for a number, `undefined`, `null` or a symbol, and a `SyntaxError` for a
    /// string that is not exactly an integer, which is stricter than `Number("12px")` on purpose.
    #[expect(
        clippy::wrong_self_convention,
        reason = "the specification's conversions by their names, `ToNumber` is `to_number`, on the engine, which a conversion that calls into the program needs whole"
    )]
    pub(crate) fn to_bigint(&mut self, value: Value) -> JsResult<BigInt> {
        let primitive = self.to_primitive(value, Hint::Number)?;
        if primitive.is_bigint() {
            return Ok(self.bigint_of(primitive).to_owned());
        }
        if primitive == Value::TRUE {
            return Ok(BigInt::from_i64(1));
        }
        if primitive == Value::FALSE {
            return Ok(BigInt::zero());
        }
        if primitive.is_string() {
            let text = self.to_rust_string(primitive)?;
            let parsed = if is_long_text(&text) {
                self.bigint_of_long_text(&text)?
            } else {
                parse_literal(&text)
            };
            return if let Some(number) = parsed {
                Ok(number)
            } else {
                // A thousand characters of it and an ellipsis, a message is no place for a megabyte
                // of input.
                let shown = match text.char_indices().nth(1000) {
                    Some((cut, _)) => format!("{}\u{2026}", &text[..cut]),
                    None => text,
                };
                Err(self.error_from(
                    crate::realm::NativeError::Syntax,
                    Message::BigIntFromObject,
                    &[&shown],
                ))
            };
        }
        let shown = self.describe(primitive);
        self.throw_type_error(Message::BigIntFromObject, &[&shown])
    }

    /// The arithmetic operators, when both sides are `BigInt`s.
    ///
    /// Each operator in a function of its own, one function for all of them was ten kilobytes that
    /// saved ten registers on the way in for a sum of two limbs.
    ///
    /// # Errors
    /// A `RangeError` for a division by zero, a negative exponent, or a shift too large to hold.
    #[inline(always)]
    pub(crate) fn bigint_arithmetic(&mut self, op: Op, left: Value, right: Value) -> JsResult {
        match op {
            Op::Add => self.bigint_sum(left, right, false),
            Op::Sub => self.bigint_sum(left, right, true),
            Op::Mul => self.bigint_product(left, right),
            Op::Rem => self.bigint_remainder(left, right),
            Op::Div => self.bigint_quotient(left, right),
            Op::Pow if *self.bigint_of(right).limbs == [2] && !self.bigint_of(right).negative => {
                self.bigint_product(left, left)
            }
            Op::And => Ok(self.bitwise_of(left, right, |a, b| a & b)),
            Op::Or => Ok(self.bitwise_of(left, right, |a, b| a | b)),
            Op::Xor => Ok(self.bitwise_of(left, right, |a, b| a ^ b)),
            Op::Shl => self.shift_of(left, right, false),
            Op::Shr => self.shift_of(left, right, true),
            Op::Pow => self.bigint_rest(op, left, right),
        }
    }

    /// Both operands, read where they lie, so arithmetic writes its answer straight into its cell.
    ///
    /// # Safety
    /// Both are live numbers, and no collection runs while the views are used, making a cell never
    /// collects.
    #[inline(always)]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    unsafe fn bigint_operands<'a>(&self, left: Value, right: Value) -> (BigRef<'a>, BigRef<'a>) {
        let (a, b) = (
            BigIntId::from_raw(left.as_handle()),
            BigIntId::from_raw(right.as_handle()),
        );
        // SAFETY: as the function's contract.
        unsafe { (self.bigints.detached(a), self.bigints.detached(b)) }
    }

    /// A made number's value, counted as the allocation it is.
    #[inline(always)]
    fn made_bigint(&mut self, made: BigIntId) -> Value {
        self.note_allocation();
        Value::bigint(made.raw())
    }

    // An operand that is the answer is answered with itself, so `x ± 0n` and similar make no cell.

    /// `left + right`, or `left - right` where `minus`.
    #[inline(never)]
    fn bigint_sum(&mut self, left: Value, right: Value, minus: bool) -> JsResult {
        self.sum_of(left, right, minus)
    }

    /// `left * right`.
    #[inline(never)]
    fn bigint_product(&mut self, left: Value, right: Value) -> JsResult {
        self.product_of(left, right)
    }

    /// `left % right`.
    #[inline(never)]
    fn bigint_remainder(&mut self, left: Value, right: Value) -> JsResult {
        self.remainder_of(left, right)
    }

    /// [`Engine::bigint_sum`] where called, in the operator's entry from compiled code.
    ///
    /// `jit::runtime::bigint_add_at`, whose frame is then the only one.
    #[inline(always)]
    pub(crate) fn sum_of(&mut self, left: Value, right: Value, minus: bool) -> JsResult {
        // SAFETY: the operator's live operands. Making the answer's cell is all that happens.
        let (x, y) = unsafe { self.bigint_operands(left, right) };
        if y.is_zero() {
            return Ok(left);
        }
        if x.is_zero() && !minus {
            return Ok(right);
        }
        let room = x.sum_room(&y);
        if room >= COUNTED_FROM {
            return self.sum_long(left, right, minus);
        }
        let made = if minus {
            self.bigints.make(room, |out| x.sub_into(&y, out))
        } else {
            self.bigints.make(room, |out| x.add_into(&y, out))
        };
        Ok(self.made_bigint(made))
    }

    /// [`Engine::sum_of`] of a long answer, counted as its bytes and asking the budget first.
    #[cold]
    #[inline(never)]
    fn sum_long(&mut self, left: Value, right: Value, minus: bool) -> JsResult {
        // SAFETY: as `bigint_sum`.
        let (x, y) = unsafe { self.bigint_operands(left, right) };
        let room = x.sum_room(&y);
        // Where the magnitudes are added, room is made for a carry and refused past the limit,
        // carry or none. A difference of magnitudes is never longer than the longer one.
        if room > crate::heap::bigint::MAX_LIMBS && (x.negative == y.negative) != minus {
            return self.throw_range_error(Message::BigIntTooBig, &[]);
        }
        self.room_for_cell(room)?;
        let made = if minus {
            self.make_bigint(room, |out| x.sub_into(&y, out))
        } else {
            self.make_bigint(room, |out| x.add_into(&y, out))
        };
        Ok(self.made_bigint(made))
    }

    /// [`Engine::bigint_product`] where it is called, as [`Engine::sum_of`].
    #[inline(always)]
    pub(crate) fn product_of(&mut self, left: Value, right: Value) -> JsResult {
        // SAFETY: as `bigint_sum`.
        let (x, y) = unsafe { self.bigint_operands(left, right) };
        if x.is_zero() {
            return Ok(left);
        }
        if y.is_zero() {
            return Ok(right);
        }
        let room = x.product_room(&y);
        if room >= COUNTED_FROM {
            return self.product_counted(left, right);
        }
        let made = self.bigints.make(room, |out| x.mul_into(&y, out));
        Ok(self.made_bigint(made))
    }

    /// [`Engine::product_of`] of an answer past [`COUNTED_FROM`], counted as its bytes, the long
    /// way past [`LONG_ROOM`].
    #[cold]
    #[inline(never)]
    fn product_counted(&mut self, left: Value, right: Value) -> JsResult {
        // SAFETY: as `bigint_sum`.
        let (x, y) = unsafe { self.bigint_operands(left, right) };
        let room = x.product_room(&y);
        if room > LONG_ROOM {
            return self.product_long(left, right);
        }
        let made = self.make_bigint(room, |out| x.mul_into(&y, out));
        Ok(self.made_bigint(made))
    }

    /// [`Engine::product_of`] of long factors, by halves, refused past the limit.
    #[cold]
    #[inline(never)]
    fn product_long(&mut self, left: Value, right: Value) -> JsResult {
        // SAFETY: as `bigint_sum`.
        let (x, y) = unsafe { self.bigint_operands(left, right) };
        let room = x.product_room(&y);
        if room > crate::heap::bigint::MAX_LIMBS {
            return self.throw_range_error(Message::BigIntTooBig, &[]);
        }
        let shorter = x.limbs.len().min(y.limbs.len());
        self.room_for_transforms(crate::heap::ntt::transient_bytes(shorter, room))?;
        self.room_for_cell(room)?;
        let interrupt = self.bigint_interrupt();
        let stop = stop_of(interrupt.as_ref());
        let made = self.make_bigint(room, |out| x.mul_into_until(&y, out, stop));
        self.after_long()?;
        Ok(self.made_bigint(made))
    }

    /// `left % right` or `left / right` of a long dividend, asking the termination word.
    #[cold]
    #[inline(never)]
    fn divided_long(&mut self, left: Value, right: Value, quotient: bool) -> JsResult {
        // SAFETY: as `bigint_sum`.
        let (x, y) = unsafe { self.bigint_operands(left, right) };
        // The reciprocal's products are of the divisor's length twice over.
        let divisor = y.limbs.len();
        self.room_for_transforms(crate::heap::ntt::transient_bytes(divisor, 2 * divisor + 2))?;
        let interrupt = self.bigint_interrupt();
        let stop = stop_of(interrupt.as_ref());
        let made = if quotient {
            self.make_bigint(x.quotient_room(&y), |out| {
                x.quotient_into_until(&y, out, stop)
            })
        } else {
            self.make_bigint(x.remainder_room(&y), |out| {
                x.remainder_into_until(&y, out, stop)
            })
        };
        self.after_long()?;
        Ok(self.made_bigint(made))
    }

    /// `left % right` where called, as [`Engine::sum_of`].
    ///
    /// By the cached modulus where `right` is the divisor the program keeps reducing by.
    #[inline(always)]
    pub(crate) fn remainder_of(&mut self, left: Value, right: Value) -> JsResult {
        // SAFETY: as `bigint_sum`.
        let (x, y) = unsafe { self.bigint_operands(left, right) };
        if y.is_zero() {
            return self.throw_range_error(Message::BigIntDivZero, &[]);
        }
        if x.magnitude_below(&y) {
            return Ok(left);
        }
        let made = match y.power_of_two() {
            Some(bits) => self.make_bigint(x.low_bits_room(bits), |out| x.low_bits_into(bits, out)),
            None if x.limbs.len() > LONG_ROOM => return self.divided_long(left, right, false),
            None => {
                self.count_cell(y.limbs.len());
                self.bigints.remainder(x, y)
            }
        };
        Ok(self.made_bigint(made))
    }

    /// `&`, `|` or `^` made in its cell, as [`Engine::sum_of`] makes a sum.
    ///
    /// Both read in place and the answer written where it will live.
    #[inline(always)]
    pub(crate) fn bitwise_of(
        &mut self,
        left: Value,
        right: Value,
        op: impl Fn(crate::heap::bigint::Limb, crate::heap::bigint::Limb) -> crate::heap::bigint::Limb,
    ) -> Value {
        // SAFETY: as `bigint_sum`.
        let (x, y) = unsafe { self.bigint_operands(left, right) };
        let made = self.make_bigint(x.bitwise_room(&y), |out| x.bitwise_into(&y, op, out));
        self.made_bigint(made)
    }

    /// `left << right`, or `left >> right` where `down`, made in its cell.
    ///
    /// As [`Engine::bitwise_of`]. A count past an `i64` takes the owned way.
    #[inline(always)]
    pub(crate) fn shift_of(&mut self, left: Value, right: Value, down: bool) -> JsResult {
        // SAFETY: as `bigint_sum`.
        let (x, count) = unsafe { self.bigint_operands(left, right) };
        let up = count.to_i64().and_then(|amount| {
            if down {
                amount.checked_neg()
            } else {
                Some(amount)
            }
        });
        let Some(up) = up else {
            return self.bigint_rest(if down { Op::Shr } else { Op::Shl }, left, right);
        };
        if up == 0 || x.is_zero() {
            return Ok(left);
        }
        let made = if up > 0 {
            let bits = usize::try_from(up).unwrap_or(usize::MAX);
            if bits > crate::heap::bigint::MAX_BITS - x.bit_length() {
                return self.throw_range_error(Message::BigIntTooBig, &[]);
            }
            self.room_for_cell(x.shifted_up_room(bits))?;
            self.make_bigint(x.shifted_up_room(bits), |out| x.shifted_up_into(bits, out))
        } else {
            // `unsigned_abs`, the count may be -2^63, whose negation no `i64` holds.
            let bits = usize::try_from(up.unsigned_abs()).unwrap_or(usize::MAX);
            self.make_bigint(x.arithmetic_shifted_down_room(bits), |out| {
                x.arithmetic_shifted_down_into(bits, out)
            })
        };
        Ok(self.made_bigint(made))
    }

    /// `left / right`, truncating toward zero.
    #[inline(never)]
    fn bigint_quotient(&mut self, left: Value, right: Value) -> JsResult {
        // SAFETY: as `bigint_sum`.
        let (x, y) = unsafe { self.bigint_operands(left, right) };
        if y.is_zero() {
            return self.throw_range_error(Message::BigIntDivZero, &[]);
        }
        let made = match y.power_of_two() {
            Some(bits) => {
                let negative = x.negative != y.negative;
                self.make_bigint(x.limbs.len(), |out| {
                    x.shifted_down_into(bits, negative, out)
                })
            }
            None if x.limbs.len() > LONG_ROOM => return self.divided_long(left, right, true),
            None => self.make_bigint(x.quotient_room(&y), |out| x.quotient_into(&y, out)),
        };
        Ok(self.made_bigint(made))
    }

    /// `-x`, `++`, `--` and `~x` of a `BigInt`, made in their cells.
    ///
    /// As binary answers are, compiled code handing them over one at a time.
    pub(crate) fn bigint_unary(
        &mut self,
        op: crate::jit::decode::Unary,
        value: Value,
    ) -> Option<Value> {
        use crate::jit::decode::Unary;
        // SAFETY: the operator's live operand. Making the answer's cell is all that happens.
        let x = unsafe { self.bigints.detached(BigIntId::from_raw(value.as_handle())) };
        let one: BigRef<'_> = BigInt {
            negative: false,
            limbs: &[1],
        };
        let made = match op {
            // `+x` of a `BigInt` is a `TypeError`, which the generic operator throws.
            Unary::ToNumeric => return Some(value),
            Unary::Neg if x.is_zero() => return Some(value),
            Unary::Neg => self.make_bigint(x.limbs.len(), |out| {
                out.copy_from_slice(x.limbs);
                (!x.negative, out.len())
            }),
            Unary::Inc => self.make_bigint(x.sum_room(&one), |out| x.add_into(&one, out)),
            Unary::Dec => self.make_bigint(x.sum_room(&one), |out| x.sub_into(&one, out)),
            // `~x` is `-x - 1`.
            Unary::BitNot => {
                let flipped: BigRef<'_> = BigInt {
                    negative: !x.negative && !x.is_zero(),
                    limbs: x.limbs,
                };
                self.make_bigint(flipped.sum_room(&one), |out| flipped.sub_into(&one, out))
            }
            _ => return None,
        };
        Some(self.made_bigint(made))
    }

    /// `**`, bitwise operators and shifts, making an owned number, then its cell.
    #[inline(never)]
    fn bigint_rest(&mut self, op: Op, left: Value, right: Value) -> JsResult {
        if op == Op::Pow && self.long_power(left, right) {
            return self.power_long(left, right);
        }
        // Arithmetic only reads its operands. Keep them borrowed until the result is ready. Only
        // then may allocating that result grow the heap or create an error object.
        let (left, right) = (self.bigint_of(left), self.bigint_of(right));
        let answer = match op {
            Op::Pow => match left.pow(&right) {
                Some(answer) => answer,
                // A negative exponent. Anything else too large to make is the size refused.
                None if right.negative => {
                    return self.throw_range_error(Message::MustBePositive, &["Exponent"]);
                }
                None => return self.throw_range_error(Message::BigIntTooBig, &[]),
            },
            Op::And => left.bitwise(&right, |a, b| a & b),
            Op::Or => left.bitwise(&right, |a, b| a | b),
            Op::Xor => left.bitwise(&right, |a, b| a ^ b),
            Op::Shl => match left.shift(&right) {
                Some(answer) => answer,
                None => return self.throw_range_error(Message::BigIntTooBig, &[]),
            },
            Op::Shr => match left.shift(&right.negate()) {
                Some(answer) => answer,
                None => return self.throw_range_error(Message::BigIntTooBig, &[]),
            },
            Op::Add | Op::Sub | Op::Mul | Op::Div | Op::Rem => {
                unreachable!("made in its cell by its own function")
            }
        };
        self.room_for_cell(answer.limbs.len())?;
        Ok(self.new_bigint(&answer))
    }

    /// Whether `left ** right` may outgrow a long product, the base's limbs times the exponent.
    #[inline]
    fn long_power(&self, left: Value, right: Value) -> bool {
        match *self.bigint_of(right).limbs {
            [power] => {
                (self.bigint_of(left).limbs.len() as u64).saturating_mul(power) > LONG_ROOM as u64
            }
            _ => true,
        }
    }

    /// `left ** right` of a long answer, its products by halves asking the termination word.
    #[cold]
    #[inline(never)]
    fn power_long(&mut self, left: Value, right: Value) -> JsResult {
        // The last squaring is of half the answer's length, the answer the base's bits as many times
        // as the exponent says, where that fits a limb. A power of two's power is a shift.
        if let [power] = *self.bigint_of(right).limbs
            && self.bigint_of(left).power_of_two().is_none()
        {
            let bits = (self.bigint_of(left).bit_length() as u64).saturating_mul(power);
            let limbs = usize::try_from(bits / 64 + 1).unwrap_or(usize::MAX);
            if limbs <= crate::heap::bigint::MAX_LIMBS {
                self.room_for_transforms(crate::heap::ntt::transient_bytes(limbs / 2, limbs))?;
            }
        }
        let interrupt = self.bigint_interrupt();
        let (base, exponent) = (self.bigint_of(left), self.bigint_of(right));
        let negative = exponent.negative;
        let power = base.pow_until(&exponent, stop_of(interrupt.as_ref()));
        self.after_long()?;
        match power {
            Some(answer) => {
                self.room_for_cell(answer.limbs.len())?;
                Ok(self.new_bigint(&answer))
            }
            None if negative => self.throw_range_error(Message::MustBePositive, &["Exponent"]),
            None => self.throw_range_error(Message::BigIntTooBig, &[]),
        }
    }
}

impl Op {
    /// The `BigInt` form of a binary operator compiled code hands over, if any.
    ///
    /// `>>>` has none, there being no width for its zeroes.
    pub(crate) const fn of_binary(kind: crate::jit::decode::Binary) -> Option<Self> {
        use crate::jit::decode::Binary as B;
        Some(match kind {
            B::Add => Self::Add,
            B::Sub => Self::Sub,
            B::Mul => Self::Mul,
            B::Div => Self::Div,
            B::Rem => Self::Rem,
            B::Pow => Self::Pow,
            B::BitAnd => Self::And,
            B::BitOr => Self::Or,
            B::BitXor => Self::Xor,
            B::Shl => Self::Shl,
            B::Shr => Self::Shr,
            B::UShr => return None,
        })
    }
}

/// Which arithmetic operator is being applied.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Op {
    /// `+`
    Add,
    /// `-`
    Sub,
    /// `*`
    Mul,
    /// `/`
    Div,
    /// `%`
    Rem,
    /// `**`
    Pow,
    /// `&`
    And,
    /// `|`
    Or,
    /// `^`
    Xor,
    /// `<<`
    Shl,
    /// `>>`
    Shr,
}

/// `StringToBigInt`, the whole string, or nothing.
///
/// Stricter than `Number`, `"12px"` is `NaN` as a number and a `SyntaxError` as a `BigInt`, because
/// there is no `NaN` for it to be. An empty string is zero, which is the one leniency.
#[must_use]
pub(crate) fn parse_literal(text: &str) -> Option<BigInt> {
    parse_literal_by(text, |digits, radix| {
        BigInt::parse_until(digits, radix, crate::heap::bigint::Never)
    })
}

/// [`parse_literal`] of a long text ([`is_long_text`]), its joins asking `stop`.
fn parse_long_literal(text: &str, stop: impl Asks) -> Option<BigInt> {
    parse_literal_by(text, |digits, radix| {
        BigInt::parse_until(digits, radix, stop)
    })
}

/// [`parse_literal`], its digits read by `parse`.
#[inline(always)]
fn parse_literal_by(text: &str, parse: impl FnOnce(&str, u32) -> Option<BigInt>) -> Option<BigInt> {
    let trimmed = text.trim_matches(crate::builtins::number::is_trimmable_char);
    if trimmed.is_empty() {
        return Some(BigInt::zero());
    }
    for (prefix, radix) in [
        ("0x", 16),
        ("0X", 16),
        ("0o", 8),
        ("0O", 8),
        ("0b", 2),
        ("0B", 2),
    ] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            // A prefix and no digits is not a number, `BigInt("0b")` is a `SyntaxError`, and only
            // digits follow it, no sign and no space.
            if rest.is_empty() || !rest.chars().all(|c| c.is_digit(radix)) {
                return None;
            }
            return parse(rest, radix);
        }
    }
    let digits = trimmed.strip_prefix(['+', '-']).unwrap_or(trimmed);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    parse(trimmed, 10)
}
