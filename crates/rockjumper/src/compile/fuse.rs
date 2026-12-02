// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The peephole pass, adjacent instructions that are one instruction.
//!
//! It runs after a function is finished, when every jump is known, and a jump landing between two
//! instructions keeps them apart. Removing one moves everything after it, so jumps, handlers and
//! entries are rewritten through a map of positions.

use crate::bytecode::{Code, CodeFlags, Constant, Instr, Pc};

/// Whether instructions are folded at all, `ROCKJUMPER_BYTECODE_FUSION=0` saying not. Asked once.
pub(super) fn enabled() -> bool {
    static NO_FUSE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !*NO_FUSE.get_or_init(|| {
        crate::switches::env("ROCKJUMPER_BYTECODE_FUSION").is_some_and(|held| held == "0")
    })
}

/// The folds ending at the instruction just emitted, made as it is emitted.
///
/// As [`fuse`] folds a finished body, by the same rules in the same order, without a second walk.
pub(super) fn fold_tail(code: &mut Code, landed: Pc) {
    let keeps_this = keeps_this(code);
    loop {
        let len = code.instrs.len();
        let instrs = &code.instrs;
        let folded = if len >= 3
            && (len - 2) as Pc > landed
            && (!keeps_this || instrs[len - 3] != Instr::GetThis)
            && let Some(one) = discarded_store(instrs[len - 3], instrs[len - 2], instrs[len - 1])
                .or_else(|| comparison(instrs[len - 3], instrs[len - 2], instrs[len - 1]))
                .or_else(|| this_private(instrs[len - 3], instrs[len - 2], instrs[len - 1]))
        {
            Some((3, one))
        } else if len >= 2
            && (len - 1) as Pc > landed
            && (!keeps_this || instrs[len - 2] != Instr::GetThis)
            && let Some(one) = pair(instrs[len - 2], instrs[len - 1]).or_else(|| {
                match (instrs[len - 2], instrs[len - 1]) {
                    (Instr::PushConst(index), Instr::GetElem)
                        if matches!(
                            code.constants.get(index as usize),
                            Some(Constant::String(_))
                        ) =>
                    {
                        Some(Instr::GetProp(index))
                    }
                    _ => None,
                }
            })
        {
            Some((2, one))
        } else {
            None
        };
        let Some((taken, one)) = folded else { return };
        if places_an_error(code.instrs[len - 1]) {
            let spans = code.spans.building();
            spans[len - taken] = spans[len - 1];
        }
        code.instrs[len - taken] = one;
        code.instrs.truncate(len - taken + 1);
        code.spans.building().truncate(len - taken + 1);
    }
}

/// Whether `this` stays an instruction of its own, as in a derived constructor, where reading it
/// before `super()` throws at `this` and a read fused with it throws at its own place.
fn keeps_this(code: &Code) -> bool {
    code.flags.contains(CodeFlags::DERIVED)
}

/// Whether an instruction is the one of a fused group whose place its errors show.
///
/// The operator or the read, not the operand pushed before.
const fn places_an_error(instr: Instr) -> bool {
    matches!(
        instr,
        Instr::Add
            | Instr::Sub
            | Instr::Mul
            | Instr::Div
            | Instr::Rem
            | Instr::Pow
            | Instr::BitAnd
            | Instr::BitOr
            | Instr::BitXor
            | Instr::Shl
            | Instr::Shr
            | Instr::UShr
            | Instr::Lt
            | Instr::Le
            | Instr::Gt
            | Instr::Ge
            | Instr::In
            | Instr::InstanceOf
            | Instr::GetProp(_)
            | Instr::GetElem
            | Instr::GetPrivate(_)
            | Instr::GetLocalChecked(_)
            | Instr::GetLocalProp { .. }
            | Instr::GetPropForCall(_)
            | Instr::AddLocal { .. }
            | Instr::SubLocal { .. }
            | Instr::MulLocal { .. }
    )
}

/// Rewrites a finished function, including combinations an earlier fold exposed.
///
/// In place, asking about a fold only where the instruction copied can end one ([`ends_a_fold`]). A
/// body with nothing folded stays as it was.
pub(super) fn fuse(code: &mut Code, jumps: &[Pc], mapped_unwritten: bool) {
    let landed_on = targets(code, jumps);
    let forward_arguments = can_forward_arguments(code, mapped_unwritten);
    let keeps_this = keeps_this(code);
    let total = code.instrs.len();
    // `o["a"]` is `o.a`, as each name of a destructuring pattern reads. `moved[k]` is output `k`'s
    // original start, giving the position map without a second vector.
    let mut moved: Vec<Pc> = Vec::with_capacity(total + 1);
    let mut len = 0;
    let mut folded_any = false;
    for at in 0..total {
        let instr = code.instrs[at];
        code.instrs[len] = instr;
        let spans = code.spans.building();
        spans[len] = spans[at];
        moved.push(at as Pc);
        len += 1;
        if !ends_a_fold(instr) {
            continue;
        }
        loop {
            let instrs = &code.instrs[..len];
            let folded = if len >= 3
                && !landed_on.contains(moved[len - 2])
                && !landed_on.contains(moved[len - 1])
                && (!keeps_this || instrs[len - 3] != Instr::GetThis)
                && let Some(one) =
                    discarded_store(instrs[len - 3], instrs[len - 2], instrs[len - 1])
                        .or_else(|| comparison(instrs[len - 3], instrs[len - 2], instrs[len - 1]))
                        .or_else(|| this_private(instrs[len - 3], instrs[len - 2], instrs[len - 1]))
            {
                Some((3, one))
            } else if len >= 2
                && !landed_on.contains(moved[len - 1])
                && (!keeps_this || instrs[len - 2] != Instr::GetThis)
                && let Some(one) = pair(instrs[len - 2], instrs[len - 1])
                    .or_else(|| {
                        if !forward_arguments || instrs[len - 2] != Instr::GetArguments {
                            return None;
                        }
                        // `f.apply(t, arguments)` and `Reflect.apply(f, t, arguments)`, or any
                        // other call of their shape, which the runtime tells apart.
                        match instrs[len - 1] {
                            Instr::Call(2) => Some(Instr::CallArguments),
                            Instr::Call(3) => Some(Instr::ReflectArguments),
                            _ => None,
                        }
                    })
                    .or_else(|| match (instrs[len - 2], instrs[len - 1]) {
                        (Instr::PushConst(index), Instr::GetElem)
                            if matches!(
                                code.constants.get(index as usize),
                                Some(Constant::String(_))
                            ) =>
                        {
                            Some(Instr::GetProp(index))
                        }
                        _ => None,
                    })
            {
                Some((2, one))
            } else {
                None
            };
            let Some((taken, one)) = folded else { break };
            if matches!(one, Instr::CallArguments | Instr::ReflectArguments)
                || places_an_error(code.instrs[len - 1])
            {
                let spans = code.spans.building();
                spans[len - taken] = spans[len - 1];
            }
            code.instrs[len - taken] = one;
            len = len - taken + 1;
            moved.truncate(len);
            folded_any = true;
            // Every successful fold removes an instruction, so all cascades together are linear.
        }
    }
    if !folded_any {
        return;
    }
    code.instrs.truncate(len);
    code.spans.building().truncate(len);
    // Fill backwards, each original start is at or after its output position, so filling a source
    // range cannot overwrite the earlier starts still needed to build the map.
    let mut end = total;
    moved.resize(end + 1, len as Pc);
    for new in (0..len).rev() {
        let start = moved[new] as usize;
        moved[start..end].fill(new as Pc);
        end = start;
    }

    // A jump the compiler left unpatched holds `Pc::MAX` and means "nowhere", a `break` in a
    // program that is already being rejected, a handler that has no `finally`. It stays as it is.
    let follow = |old: Pc| moved.get(old as usize).copied().unwrap_or(old);
    // A jump is never folded away nor into another instruction, no rule begins or continues with
    // one, so each is where the map puts its old position.
    for &at in jumps {
        let instr = &mut code.instrs[follow(at) as usize];
        if let Some(target) = target_mut(instr) {
            *target = follow(*target);
        }
    }
    // A `switch` table's clause starts move with everything else, and nothing else in the pass can
    // see them, they are the one set of positions that does not appear in an instruction.
    for table in &mut code.switches {
        table.default = follow(table.default);
        for target in &mut table.dense {
            *target = follow(*target);
        }
        for target in table.cases_mut() {
            *target = follow(*target);
        }
    }
    for handler in &mut code.handlers {
        handler.start = follow(handler.start);
        handler.end = follow(handler.end);
        if handler.catch != Pc::MAX {
            handler.catch = follow(handler.catch);
        }
    }
    // A class's strict part keeps its instructions, the last of them mapped to the fused one that
    // holds it, a store folded together with what follows the part is still the part's.
    for site in &mut code.strict_sites {
        let last = site.1.saturating_sub(1).max(site.0);
        site.0 = follow(site.0);
        site.1 = follow(last) + 1;
    }
    code.params_end = follow(code.params_end);
    code.hoist_end = follow(code.hoist_end);
    code.entry = follow(code.entry);
}

/// One bit per instruction tag, a tag set, for two questions every instruction is asked.
struct Tags([u64; 8]);

impl Tags {
    const fn of(instrs: &[Instr]) -> Self {
        let mut words = [0; 8];
        let mut at = 0;
        while at < instrs.len() {
            let tag = instrs[at].tag() as usize;
            assert!(tag < 512, "a tag set holds 512 tags");
            words[tag / 64] |= 1 << (tag % 64);
            at += 1;
        }
        Self(words)
    }

    /// Whether the tag is in the set, or past what a set holds.
    ///
    /// The latter answers yes, so a grown instruction set is asked the long way.
    #[inline]
    fn has(&self, instr: Instr) -> bool {
        let tag = instr.tag() as usize;
        self.0
            .get(tag / 64)
            .is_none_or(|word| word & (1 << (tag % 64)) != 0)
    }
}

/// Every instruction that can end a fold, as [`pair`], [`discarded_store`] or [`comparison`].
///
/// Also `Call` and `GetElem`, which the pass folds itself. A fold is looked for only at these.
const FOLD_ENDS: Tags = Tags::of(&[
    Instr::Add,
    Instr::Sub,
    Instr::Mul,
    Instr::AddLocal { b: 0 },
    Instr::SubLocal { b: 0 },
    Instr::MulLocal { b: 0 },
    Instr::GetLocal(0),
    Instr::GetLocalChecked(0),
    Instr::Void,
    Instr::Not,
    Instr::SetLocal(0),
    Instr::SetVar { depth: 0, index: 0 },
    Instr::Pop,
    Instr::Return,
    Instr::GetProp(0),
    Instr::GetPropForCall(0),
    Instr::GetPrivate(0),
    Instr::PushUndefined,
    Instr::StrictEq,
    Instr::GetLocalProp { local: 0, prop: 0 },
    Instr::InitLocal(0),
    Instr::ClearLocal(0),
    Instr::LooseEq,
    Instr::LooseNe,
    Instr::Call(0),
    Instr::GetElem,
]);

/// Whether a fold can end at this instruction.
#[inline]
pub(super) fn ends_a_fold(instr: Instr) -> bool {
    FOLD_ENDS.has(instr)
}

/// Whether an instruction jumps, asked of each emitted, keeping places for [`fuse`].
#[inline]
pub(super) fn is_jump(instr: Instr) -> bool {
    JUMPS.has(instr)
}

/// Whether a function with its own `arguments` may hand its caller's words on in their place.
///
/// The words stay as passed, since a call copies the parameters out of them, so they are what an
/// unmapped `arguments` holds whatever the body assigned since. A sloppy function's parameters
/// are its mapped `arguments`, which follows them, so it forwards only without any, or where the
/// program writes none of them by name (`mapped_unwritten`), when the object, not made yet, holds
/// the words as they were passed too. The runtime handles an object exposed by an earlier read.
/// Arrows and eval resolve the binding.
fn can_forward_arguments(code: &Code, mapped_unwritten: bool) -> bool {
    let excluded = CodeFlags::ARROW
        .union(CodeFlags::SCRIPT)
        .union(CodeFlags::MODULE)
        .union(CodeFlags::EVAL)
        .union(CodeFlags::USES_DIRECT_EVAL);
    (code.param_count == 0 || code.flags.contains(CodeFlags::STRICT) || mapped_unwritten)
        && code
            .flags
            .contains(CodeFlags::SIMPLE_PARAMS.union(CodeFlags::USES_ARGUMENTS))
        && !code.flags.intersects(excluded)
        && code.eval_ctx.is_none()
        && !code.instrs.iter().any(|instr| {
            matches!(
                instr,
                Instr::SetArguments | Instr::GetNameOrArguments(_) | Instr::SetNameOrArguments(_)
            )
        })
}

/// The assignment's value is copied only to be discarded after a popping store.
///
/// Checked bindings keep their store, with its dead zone and const checks.
fn discarded_store(first: Instr, store: Instr, last: Instr) -> Option<Instr> {
    if !matches!((first, last), (Instr::Dup, Instr::Pop)) {
        return None;
    }
    match store {
        Instr::SetLocal(_)
        | Instr::SetLocalChecked(_)
        | Instr::SetLocalConst(_)
        | Instr::SetVar { .. }
        | Instr::SetVarChecked { .. }
        | Instr::SetGlobal(_) => Some(store),
        _ => None,
    }
}

/// `local === k`, three instructions in source order.
///
/// A triple, since folding the read and push alone would break the `a[0]` pair the second tier
/// reads as an element.
fn comparison(first: Instr, second: Instr, third: Instr) -> Option<Instr> {
    if third != Instr::StrictEq {
        return None;
    }
    let Instr::PushInt(number) = second else {
        return None;
    };
    let number = i16::try_from(number).ok()?;
    // Strict equality is symmetric, so the constant-first form answers for both orders.
    match first {
        Instr::GetLocal(local) => Some(Instr::StrictEqIntLocal {
            number,
            local: u16::try_from(local).ok()?,
        }),
        Instr::GetLocalChecked(local) => Some(Instr::StrictEqIntLocalChecked {
            local: u16::try_from(local).ok()?,
            number,
        }),
        _ => None,
    }
}

/// `this.#x`, the receiver, the name from the class's scope and the read, three in source order.
fn this_private(first: Instr, second: Instr, third: Instr) -> Option<Instr> {
    let (Instr::GetThis, Instr::GetVar { depth, index }, Instr::GetPrivate(site)) =
        (first, second, third)
    else {
        return None;
    };
    Some(Instr::GetThisPrivate {
        depth,
        index: u16::try_from(index).ok()?,
        site: u16::try_from(site).ok()?,
    })
}

/// The two instructions that are one, if they are.
///
/// Folded only when every slot it names fits a byte, as instructions are eight bytes.
fn pair(first: Instr, second: Instr) -> Option<Instr> {
    // The pairs that are not a store and the thing that fills it.
    match (first, second) {
        (Instr::GetLocal(b), Instr::Add) => {
            return Some(Instr::AddLocal {
                b: u16::try_from(b).ok()?,
            });
        }
        (Instr::GetLocal(b), Instr::Sub) => {
            return Some(Instr::SubLocal {
                b: u16::try_from(b).ok()?,
            });
        }
        (Instr::GetLocal(b), Instr::Mul) => {
            return Some(Instr::MulLocal {
                b: u16::try_from(b).ok()?,
            });
        }
        (Instr::GetLocal(a), Instr::AddLocal { b }) => {
            return Some(Instr::AddLocals {
                a: u16::try_from(a).ok()?,
                b,
            });
        }
        (Instr::GetLocal(a), Instr::SubLocal { b }) => {
            return Some(Instr::SubLocals {
                a: u16::try_from(a).ok()?,
                b,
            });
        }
        (Instr::GetLocal(a), Instr::MulLocal { b }) => {
            return Some(Instr::MulLocals {
                a: u16::try_from(a).ok()?,
                b,
            });
        }
        // `let x = <expr>` then `x` pops into the slot and pushes back, and either form of the read
        // folds, as a just-declared binding is out of its dead zone.
        (Instr::InitLocal(into), Instr::GetLocal(from) | Instr::GetLocalChecked(from))
            if into == from =>
        {
            return Some(Instr::StoreLocal(into));
        }
        // `void <a number>`, which is what a minifier writes for `undefined`. The push and the
        // discard are both gone, not just the dispatch between them.
        (Instr::PushInt(_), Instr::Void) => return Some(Instr::PushUndefined),
        // `!<a number>` is a constant, and five million of them run on typescript-lib.
        (Instr::PushInt(number), Instr::Not) => {
            return Some(if number == 0 {
                Instr::PushTrue
            } else {
                Instr::PushFalse
            });
        }
        (Instr::Dup, Instr::SetLocal(slot)) => return Some(Instr::StoreLocal(slot)),
        (Instr::StoreLocal(slot), Instr::Pop) => return Some(Instr::SetLocal(slot)),
        (Instr::Dup, Instr::SetVar { depth, index }) => {
            return Some(Instr::StoreVar { depth, index });
        }
        (Instr::StoreVar { depth, index }, Instr::Pop) => {
            return Some(Instr::SetVar { depth, index });
        }
        (Instr::GetLocal(slot), Instr::Return) => return Some(Instr::ReturnLocal(slot)),
        // `this.x`, as a method body does for every field it touches, the most run pair in
        // object-oriented programs.
        (Instr::GetThis, Instr::GetProp(index)) => return Some(Instr::GetThisProp(index)),
        (Instr::GetThis, Instr::GetPropForCall(index)) => {
            return Some(Instr::GetThisPropForCall(index));
        }
        // An assignment statement drops the value it produces, so the rest of the drops the emitter
        // missed fold here, as every `this.x = y;`.
        (Instr::SetProp(index), Instr::Pop) => return Some(Instr::SetPropDrop(index)),
        (Instr::SetElem, Instr::Pop) => return Some(Instr::SetElemDrop),
        // `x == null` asks directly rather than pushing `null` to compare, right only where the two
        // are adjacent.
        (Instr::GetVar { depth, index }, Instr::PushUndefined) => {
            return Some(Instr::GetVarForCall { depth, index });
        }
        // `x.name` where `x` is a captured name, an arrow's `this.name` among them.
        (Instr::GetVar { depth, index }, Instr::GetProp(site)) => {
            return Some(Instr::GetVarProp {
                depth,
                index: u16::try_from(index).ok()?,
                prop: u16::try_from(site).ok()?,
            });
        }
        // The two operands of a comparison, in the order a scanner writes them, and then the
        // comparison itself. `ch === CharacterCodes.a || …` is what a lexer is made of.
        (Instr::PushInt(number), Instr::GetLocal(local)) => {
            let number = i16::try_from(number).ok()?;
            return Some(Instr::IntLocal {
                number,
                local: u16::try_from(local).ok()?,
            });
        }
        (Instr::PushInt(number), Instr::GetLocalChecked(local)) => {
            let number = i16::try_from(number).ok()?;
            return Some(Instr::IntLocalChecked {
                number,
                local: u16::try_from(local).ok()?,
            });
        }
        (Instr::IntLocal { number, local }, Instr::StrictEq) => {
            return Some(Instr::StrictEqIntLocal { number, local });
        }
        (Instr::PushInt(number), Instr::GetLocalProp { local, prop }) => {
            let number = i16::try_from(number).ok()?;
            return Some(Instr::IntLocalProp {
                number,
                local,
                prop,
            });
        }
        (Instr::GetVarForCall { depth, index }, Instr::GetLocalChecked(local)) => {
            return Some(Instr::GetVarForCallLocalChecked {
                depth,
                index: u16::try_from(index).ok()?,
                local: u16::try_from(local).ok()?,
            });
        }
        (Instr::GetVarForCall { depth, index }, Instr::GetLocal(local)) => {
            return Some(Instr::GetVarForCallLocal {
                depth,
                index: u16::try_from(index).ok()?,
                local: u16::try_from(local).ok()?,
            });
        }
        // `let x;`, the hole is pushed only for the store that takes it straight off again.
        (Instr::PushEmpty, Instr::SetLocal(slot) | Instr::InitLocal(slot)) => {
            return Some(Instr::ClearLocal(slot));
        }
        // `let a, b, c;` stores one value into consecutive slots, which the compiler hands out in
        // order, so three stores fold.
        (Instr::ClearLocal(first), Instr::ClearLocal(second))
            if second == first + 1 && u16::try_from(first).is_ok() =>
        {
            return Some(Instr::ClearLocals {
                from: first as u16,
                count: 2,
            });
        }
        (Instr::ClearLocals { from, count }, Instr::ClearLocal(next))
            if u32::from(from) + u32::from(count) == next && count < u16::MAX =>
        {
            return Some(Instr::ClearLocals {
                from,
                count: count + 1,
            });
        }
        (Instr::PushNull, Instr::LooseEq) => return Some(Instr::EqNull),
        (Instr::PushNull, Instr::LooseNe) => return Some(Instr::NeNull),
        _ => {}
    }
    let Instr::SetLocal(slot) = second else {
        return None;
    };
    let out = u8::try_from(slot).ok()?;
    Some(match first {
        Instr::AddLocals { a, b } => Instr::AddLocalsToLocal {
            a: byte(a)?,
            b: byte(b)?,
            out,
        },
        Instr::SubLocals { a, b } => Instr::SubLocalsToLocal {
            a: byte(a)?,
            b: byte(b)?,
            out,
        },
        Instr::MulLocals { a, b } => Instr::MulLocalsToLocal {
            a: byte(a)?,
            b: byte(b)?,
            out,
        },
        Instr::AddLocalNumber { a, number } => Instr::AddLocalNumberToLocal {
            a: byte(a)?,
            out,
            number,
        },
        Instr::SubLocalNumber { a, number } => Instr::SubLocalNumberToLocal {
            a: byte(a)?,
            out,
            number,
        },
        Instr::GetLocalElem { array, index } => Instr::GetLocalElemToLocal {
            array: byte(array)?,
            index: byte(index)?,
            out,
        },
        Instr::AddLocalProp { local, prop } => Instr::AddLocalPropToLocal { local, out, prop },
        Instr::SubLocalProp { local, prop } => Instr::SubLocalPropToLocal { local, out, prop },
        Instr::MulLocalProp { local, prop } => Instr::MulLocalPropToLocal { local, out, prop },
        Instr::AddMulLocals { a, b } => Instr::AddMulLocalsToLocal {
            a: byte(a)?,
            b: byte(b)?,
            out,
        },
        Instr::SubMulLocals { a, b } => Instr::SubMulLocalsToLocal {
            a: byte(a)?,
            b: byte(b)?,
            out,
        },
        Instr::Div => Instr::DivToLocal(slot),
        Instr::GetLocalProp { local, prop } => Instr::GetLocalPropToLocal {
            local: byte(local)?,
            out,
            prop,
        },
        _ => return None,
    })
}

/// A frame slot that fits in a byte.
fn byte(slot: u16) -> Option<u8> {
    u8::try_from(slot).ok()
}

/// Every position anything jumps to, lands on, or begins at.
///
/// Such an instruction cannot fold into the one before, since arrival expects to run it.
fn targets(code: &Code, jumps: &[Pc]) -> Landed {
    let mut found = Landed::new(code.instrs.len());
    for &at in jumps {
        if let Some(target) = target_of(code.instrs[at as usize]) {
            found.insert(target);
        }
    }
    for table in &code.switches {
        found.insert(table.default);
        for &target in &table.dense {
            found.insert(target);
        }
        for target in table.cases() {
            found.insert(target);
        }
    }
    for handler in &code.handlers {
        found.insert(handler.start);
        found.insert(handler.end);
        if handler.catch != Pc::MAX {
            found.insert(handler.catch);
        }
    }
    found.insert(code.params_end);
    found.insert(code.hoist_end);
    found.insert(code.entry);
    found
}

/// Which positions something jumps to, one bit each.
///
/// A bitset rather than a hash set, since every copied instruction asks about two positions.
struct Landed {
    words: Vec<u64>,
}

impl Landed {
    fn new(len: usize) -> Self {
        // One past the end is a position, a handler's `end` and `params_end` may both name it.
        Self {
            words: vec![0; (len + 1).div_ceil(64)],
        }
    }

    /// An unpatched jump holds `Pc::MAX` and lands nowhere, so it is not recorded.
    #[inline]
    fn insert(&mut self, at: Pc) {
        let at = at as usize;
        if let Some(word) = self.words.get_mut(at / 64) {
            *word |= 1 << (at % 64);
        }
    }

    #[inline]
    fn contains(&self, at: Pc) -> bool {
        let at = at as usize;
        self.words
            .get(at / 64)
            .is_some_and(|word| word & (1 << (at % 64)) != 0)
    }
}

/// The position an instruction jumps to, if it jumps.
#[inline]
pub(crate) fn target_of(instr: Instr) -> Option<Pc> {
    let mut copy = instr;
    target_mut(&mut copy).map(|target| *target)
}

/// Every instruction that jumps, what [`target_mut`] asks by one bit before it asks which.
const JUMPS: Tags = Tags::of(&[
    Instr::Jump(0),
    Instr::JumpIfLt(0),
    Instr::JumpIfLe(0),
    Instr::JumpIfGt(0),
    Instr::JumpIfGe(0),
    Instr::JumpIfNotLt(0),
    Instr::JumpIfNotLe(0),
    Instr::JumpIfNotGt(0),
    Instr::JumpIfNotGe(0),
    Instr::JumpIfTrue(0),
    Instr::JumpIfFalse(0),
    Instr::JumpIfTrueElsePop(0),
    Instr::JumpIfFalseElsePop(0),
    Instr::JumpIfNullishElsePop(0),
    Instr::JumpIfNullish(0),
    Instr::JumpIfStrictEq(0),
    Instr::JumpIfNotStrictEq(0),
    Instr::IteratorNext(0),
    Instr::IteratorStep(0),
    Instr::AsyncCloseBegin(0),
    Instr::AsyncCloseQuiet(0),
    Instr::ForInNext(0),
    Instr::ResumeCheck(0),
    Instr::DelegateResult(0),
]);

/// The same, to be rewritten.
#[inline]
pub(crate) fn target_mut(instr: &mut Instr) -> Option<&mut Pc> {
    if !JUMPS.has(*instr) {
        return None;
    }
    target_of_jump(instr)
}

/// [`target_mut`] of an instruction [`JUMPS`] holds.
fn target_of_jump(instr: &mut Instr) -> Option<&mut Pc> {
    match instr {
        Instr::Jump(target)
        | Instr::JumpIfLt(target)
        | Instr::JumpIfLe(target)
        | Instr::JumpIfGt(target)
        | Instr::JumpIfGe(target)
        | Instr::JumpIfNotLt(target)
        | Instr::JumpIfNotLe(target)
        | Instr::JumpIfNotGt(target)
        | Instr::JumpIfNotGe(target)
        | Instr::JumpIfTrue(target)
        | Instr::JumpIfFalse(target)
        | Instr::JumpIfTrueElsePop(target)
        | Instr::JumpIfFalseElsePop(target)
        | Instr::JumpIfNullishElsePop(target)
        | Instr::JumpIfNullish(target)
        | Instr::JumpIfStrictEq(target)
        | Instr::JumpIfNotStrictEq(target)
        | Instr::IteratorNext(target)
        | Instr::IteratorStep(target)
        | Instr::AsyncCloseBegin(target)
        | Instr::AsyncCloseQuiet(target)
        | Instr::ForInNext(target)
        | Instr::ResumeCheck(target)
        | Instr::DelegateResult(target) => Some(target),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One of every instruction the rules name, with operands that fit every rule's bytes.
    const SAMPLES: &[Instr] = &[
        Instr::Add,
        Instr::Sub,
        Instr::Mul,
        Instr::Div,
        Instr::Void,
        Instr::Not,
        Instr::Pop,
        Instr::Dup,
        Instr::Return,
        Instr::StrictEq,
        Instr::LooseEq,
        Instr::LooseNe,
        Instr::PushUndefined,
        Instr::PushNull,
        Instr::PushEmpty,
        Instr::GetThis,
        Instr::GetArguments,
        Instr::GetElem,
        Instr::SetElem,
        Instr::Call(2),
        Instr::PushInt(3),
        Instr::PushConst(0),
        Instr::GetLocal(1),
        Instr::GetLocalChecked(1),
        Instr::SetLocal(1),
        Instr::InitLocal(1),
        Instr::StoreLocal(1),
        Instr::ClearLocal(1),
        Instr::ClearLocal(2),
        Instr::ClearLocals { from: 0, count: 2 },
        Instr::SetLocalChecked(1),
        Instr::SetLocalConst(1),
        Instr::SetGlobal(0),
        Instr::SetVar { depth: 0, index: 1 },
        Instr::SetVarChecked { depth: 0, index: 1 },
        Instr::StoreVar { depth: 0, index: 1 },
        Instr::GetVar { depth: 0, index: 1 },
        Instr::GetVarForCall { depth: 0, index: 1 },
        Instr::GetProp(0),
        Instr::GetPropForCall(0),
        Instr::GetPrivate(0),
        Instr::SetProp(0),
        Instr::AddLocal { b: 1 },
        Instr::SubLocal { b: 1 },
        Instr::MulLocal { b: 1 },
        Instr::AddLocals { a: 1, b: 2 },
        Instr::SubLocals { a: 1, b: 2 },
        Instr::MulLocals { a: 1, b: 2 },
        Instr::IntLocal {
            number: 3,
            local: 1,
        },
        Instr::GetLocalProp { local: 1, prop: 0 },
        Instr::GetVarProp {
            depth: 0,
            index: 1,
            prop: 0,
        },
        Instr::AddLocalNumber { a: 1, number: 3 },
        Instr::SubLocalNumber { a: 1, number: 3 },
        Instr::GetLocalElem { array: 1, index: 2 },
        Instr::AddLocalProp { local: 1, prop: 0 },
        Instr::SubLocalProp { local: 1, prop: 0 },
        Instr::MulLocalProp { local: 1, prop: 0 },
        Instr::AddMulLocals { a: 1, b: 2 },
        Instr::SubMulLocals { a: 1, b: 2 },
        Instr::Jump(4),
        Instr::Nop,
    ];

    #[test]
    fn every_fold_ends_where_the_pass_looks() {
        for &first in SAMPLES {
            for &second in SAMPLES {
                if pair(first, second).is_some()
                    || (first == Instr::GetArguments && matches!(second, Instr::Call(2 | 3)))
                    || (matches!(first, Instr::PushConst(_)) && second == Instr::GetElem)
                {
                    assert!(
                        ends_a_fold(second),
                        "{first:?} then {second:?} folds and {second:?} is not asked"
                    );
                }
                for &third in SAMPLES {
                    if discarded_store(first, second, third).is_some()
                        || comparison(first, second, third).is_some()
                        || this_private(first, second, third).is_some()
                    {
                        assert!(
                            ends_a_fold(third),
                            "{first:?} {second:?} {third:?} folds and {third:?} is not asked"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_private_read_of_this_is_one_instruction() {
        // As `this.x` is, so a method reading private fields dispatches once for each read.
        let mut engine = crate::Engine::new();
        let method = engine
            .eval(
                "class P { #a = 1; #b = 2; sum() { return this.#a + this.#b; } }
                 new P().sum();
                 P.prototype.sum",
            )
            .expect("the class");
        let crate::heap::object::ObjectData::Function { code, .. } = *engine
            .objects
            .get(crate::heap::object::ObjectId::from_raw(method.as_handle()))
            .data()
        else {
            panic!("sum is a function");
        };
        let instrs = &engine.codes.get(code).instrs;
        let fused = instrs
            .iter()
            .filter(|instr| matches!(instr, Instr::GetThisPrivate { .. }))
            .count();
        let apart = instrs
            .iter()
            .filter(|instr| matches!(instr, Instr::GetPrivate(_)))
            .count();
        assert_eq!((fused, apart), (2, 0), "{instrs:?}");
    }

    #[test]
    fn the_jump_set_is_the_jumps() {
        for &instr in SAMPLES.iter().chain(&[
            Instr::JumpIfFalse(7),
            Instr::ForInNext(7),
            Instr::DelegateResult(7),
        ]) {
            let mut copy = instr;
            assert_eq!(
                target_mut(&mut copy).is_some(),
                target_of_jump(&mut copy).is_some(),
                "{instr:?}"
            );
        }
    }
}
