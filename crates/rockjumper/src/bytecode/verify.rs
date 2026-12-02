// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Checking bytecode this engine's compiler did not just produce, as a code cache's.
//!
//! The dispatch loop and the second tier trust what the compiler establishes, so every body a cache
//! produces is checked first and a program with one failing body is refused whole. The tables,
//! every operand, one stack depth at every instruction, the open scopes and the literals' appends
//! are checked, and what the engine checks as it runs is left to it.

use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use super::{Code, CodeFlags, Constant, Instr, Pc};
use crate::function::CodeId;

// What a caller hands over, and what it gets back

/// Why a program was refused, the body, the instruction if one, and the rule.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Refusal {
    /// The body's position in [`Program::bodies`].
    pub(crate) body: usize,
    /// The instruction, where there is one to blame.
    pub(crate) at: Option<Pc>,
    /// What was wrong.
    pub(crate) why: &'static str,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.at {
            Some(at) => write!(f, "body {} at {at}: {}", self.body, self.why),
            None => write!(f, "body {}: {}", self.body, self.why),
        }
    }
}

/// Every body of one compiled script, the root first, what [`verify`] checks.
pub(crate) struct Program<'a> {
    /// The bodies, the script's own first, the rest reached through `Closure` constants.
    pub(crate) bodies: &'a [&'a Code],
    /// Each body's id in the same order, a constant naming any other body being refused.
    pub(crate) ids: &'a [CodeId],
    /// How long the source is in bytes, what a body's and an instruction's spans count in.
    pub(crate) source_bytes: u32,
}

impl std::fmt::Debug for Program<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Program")
            .field("bodies", &self.bodies.len())
            .finish_non_exhaustive()
    }
}

/// What a body will meet where it is made, as its program's check found it.
///
/// Its scope chain, the scopes' sizes, the least chain any closure meets and whether its frame can
/// lack a function, against which stubs are checked ([`verify_deferred`]).
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub(crate) struct Enclosing {
    /// The sizes of the scopes it is closed over, innermost first.
    pub(crate) outer: Box<[u32]>,
    /// Whether its frame can lack a function, a script's own or such an arrow.
    pub(crate) functionless: bool,
}

impl Enclosing {
    /// The lower bound of both, what a function made in two places meets in either.
    #[must_use]
    pub(crate) fn meet(&self, other: &Self) -> Self {
        Self {
            outer: self
                .outer
                .iter()
                .zip(&other.outer)
                .map(|(&a, &b)| a.min(b))
                .collect(),
            functionless: self.functionless || other.functionless,
        }
    }
}

/// What the first body is, a script's own or a function's whose chain is known.
#[derive(Clone, Copy, Debug)]
enum Root<'a> {
    Script,
    Function(&'a Enclosing),
}

/// The flags a stub may carry, those its header decides ([`jit`]), and its mark.
///
/// [`jit`]: crate::compile
const STUB_FLAGS: CodeFlags = CodeFlags::LAZY
    .union(CodeFlags::STRICT)
    .union(CodeFlags::ARROW)
    .union(CodeFlags::GENERATOR)
    .union(CodeFlags::ASYNC)
    .union(CodeFlags::SIMPLE_PARAMS)
    .union(CodeFlags::METHOD)
    .union(CodeFlags::CONSTRUCTOR)
    .union(CodeFlags::DERIVED)
    .union(CodeFlags::IN_FUNCTION)
    .union(CodeFlags::CLASS_FIELD)
    .union(CodeFlags::HOME)
    .union(CodeFlags::SUPER_CALL);

/// Whether a body is a stub, checked once compiled at its first call.
pub(crate) fn is_stub(code: &Code) -> bool {
    code.flags.contains(CodeFlags::LAZY)
}

/// Whether a body compiled from a stub has the header flags its stub promised.
pub(crate) fn as_its_stub_said(stub: CodeFlags, body: CodeFlags) -> bool {
    let header = STUB_FLAGS.bits() & !CodeFlags::LAZY.bits();
    stub.bits() & header == body.bits() & header
}

/// The operand stack's depth before each instruction, `None` where unreachable.
///
/// No answer where two ways in disagree or the body would be refused. The compiler checks the
/// depths it relies on against this, its unwinding and each handler's.
pub(crate) fn depths(code: &Code) -> Option<Vec<Option<u32>>> {
    let len = code.instrs.len();
    let mut depth: Vec<Option<u32>> = vec![None; len];
    let mut pending: Vec<(Pc, u32)> = vec![(code.entry, 0)];
    for handler in &code.handlers {
        if handler.catch != Pc::MAX {
            pending.push((handler.catch, handler.stack_depth + 1));
        }
    }
    // Each path is followed straight on, the other arms queued, order not changing a depth.
    while let Some((mut at, mut here)) = pending.pop() {
        loop {
            let slot = depth.get_mut(at as usize)?;
            match *slot {
                Some(known) if known == here => break,
                Some(_) => return None,
                None => *slot = Some(here),
            }
            let effect = describe(code.instrs[at as usize], &mut NoUses)?;
            let before = u64::from(here);
            if before < effect.reach {
                return None;
            }
            let after = u32::try_from(before - effect.pops + effect.pushes).ok()?;
            match effect.flow {
                Flow::Next | Flow::Suspends => (at, here) = (at + 1, after),
                Flow::Leaves => break,
                Flow::Jump(target) => (at, here) = (target, after),
                Flow::Branch { target, taken } => {
                    pending.push((
                        target,
                        u32::try_from(i64::from(here) + i64::from(taken)).ok()?,
                    ));
                    (at, here) = (at + 1, after);
                }
                Flow::Switch(table) => {
                    let table = code.switches.get(table as usize)?;
                    for target in table
                        .dense
                        .iter()
                        .copied()
                        .chain(table.cases())
                        .chain(std::iter::once(table.default))
                    {
                        pending.push((target, after));
                    }
                    (at, here) = (at + 1, after);
                }
            }
        }
    }
    Some(depth)
}

/// The first instruction whose stack would pass the room the body reserves, by [`depths`].
///
/// What a cached body is refused for, asked of every body the compiler makes in a debug build,
/// whose handlers index the stack unchecked within that room.
pub(crate) fn past_reserve(code: &Code, depths: &[Option<u32>]) -> Option<Pc> {
    let room = u64::from(code.max_stack);
    depths.iter().enumerate().find_map(|(at, depth)| {
        let depth = u64::from((*depth)?);
        let effect = describe(*code.instrs.get(at)?, &mut NoUses)?;
        let after = (depth + effect.pushes).saturating_sub(effect.pops);
        (depth + effect.peak > room || after > room).then(|| Pc::try_from(at).unwrap_or(Pc::MAX))
    })
}

/// The operand stack's deepest at a stop, what a suspended generator keeps of it.
///
/// `max_stack` where the depths cannot be followed.
pub(crate) fn suspend_stack(code: &Code) -> u32 {
    let Some(depths) = depths(code) else {
        return code.max_stack;
    };
    code.instrs
        .iter()
        .zip(depths)
        .filter(|&(&instr, _)| {
            describe(instr, &mut NoUses).is_some_and(|effect| matches!(effect.flow, Flow::Suspends))
        })
        .filter_map(|(_, depth)| depth)
        .max()
        .unwrap_or(0)
}

/// Checks a whole program, and says which rule it broke if it broke one.
///
/// Linear in the program's size, a body needing more refused. Nothing here allocates on the heap or
/// runs the program.
///
/// # Errors
/// The first rule the program breaks.
pub(crate) fn verify(program: &Program<'_>) -> Result<Vec<Enclosing>, Refusal> {
    verify_from(program, Root::Script)
}

/// Checks a cached body compiled at its first call, with every body it reaches.
///
/// Answers the chain of each reached body, as [`verify`] does.
pub(crate) fn verify_deferred(
    program: &Program<'_>,
    chain: &Enclosing,
) -> Result<Vec<Enclosing>, Refusal> {
    verify_from(program, Root::Function(chain))
}

fn verify_from(program: &Program<'_>, root: Root<'_>) -> Result<Vec<Enclosing>, Refusal> {
    let bodies = program.bodies;
    if bodies.is_empty() || bodies.len() != program.ids.len() {
        return Err(Refusal {
            body: 0,
            at: None,
            why: "a program has one id for each of its bodies, and at least one",
        });
    }
    let mut index = FxHashMap::default();
    for (at, id) in program.ids.iter().enumerate() {
        if index.insert(id.raw(), at).is_some() {
            return Err(Refusal {
                body: at,
                at: None,
                why: "two bodies share an id",
            });
        }
    }
    let mut summaries = Vec::with_capacity(bodies.len());
    for (at, &code) in bodies.iter().enumerate() {
        let body = Body {
            code,
            at,
            root: at == 0 && matches!(root, Root::Script),
            index: &index,
            program,
        };
        // A stub has nothing to run until it is compiled, and makes nothing.
        if at != 0 && is_stub(code) {
            body.stub()?;
            summaries.push(Summary::default());
            continue;
        }
        body.tables()?;
        body.operands()?;
        summaries.push(body.flow()?);
    }
    across(bodies, &summaries, root)
}

// What each instruction does

/// Where control goes after an instruction.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Flow {
    /// On to the next instruction.
    Next,
    /// Nowhere in this frame, a return, a throw, a `TypeError` named by the pool.
    Leaves,
    /// Always to the target, with the stack as it would have fallen through.
    Jump(Pc),
    /// On, or to `target` with the stack changed by `taken` instead.
    Branch { target: Pc, taken: i32 },
    /// On, or through the switch table, every arm with the stack as it falls through.
    Switch(u32),
    /// Stops the frame, a resume entering at the next instruction with the brought value counted.
    Suspends,
}

/// How an instruction moves the operand stack, and where control goes after it.
///
/// It may reach `reach` values below the top it found, leaves `pops` fewer and `pushes` more, and
/// may hold `peak` above the top while it runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Effect {
    reach: u64,
    pops: u64,
    pushes: u64,
    peak: u64,
    flow: Flow,
    /// Whether it can throw something this frame's own handlers may catch.
    throws: bool,
}

impl Effect {
    /// An instruction that falls through and may throw.
    const fn of(reach: u64, pops: u64, pushes: u64, peak: u64) -> Self {
        Self {
            reach,
            pops,
            pushes,
            peak,
            flow: Flow::Next,
            throws: true,
        }
    }

    /// The same, where nothing it does can throw.
    const fn quiet(self) -> Self {
        Self {
            throws: false,
            ..self
        }
    }

    /// The same, going somewhere else.
    const fn then(self, flow: Flow) -> Self {
        Self { flow, ..self }
    }
}

/// How an instruction uses a frame slot.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Slot {
    /// Pushes what the slot holds, as it is, a read that only moves the value.
    Copy,
    /// Stores the value on top of the stack into the slot.
    Store,
    /// Reads the slot and does something with the value.
    Read,
    /// Writes a value the instruction worked out.
    Write,
    /// Reads the slot and then writes what it worked out from it.
    Update,
}

/// What a pool entry an instruction names must be.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Want {
    /// A string, a property's, a global's or a binding's name, or a message.
    Name,
    /// A number, which the fused arithmetic reads without asking.
    Number,
    /// What `PushConst` pushes, a number, a string or a bigint.
    Primitive,
    /// A nested body.
    Function,
    /// An object literal's layout.
    Layout,
    /// An array literal's leading values.
    Elements,
    /// A regular expression.
    Pattern,
    /// A tagged template's strings.
    Template,
    /// A well-known symbol the realm has.
    Symbol,
}

/// The operands of one instruction that name something, frame slots and pool entries.
#[derive(Default, Debug)]
struct Operands {
    slots: SmallVec<[(u32, u32, Slot); 3]>,
    constants: SmallVec<[(u32, Want); 2]>,
}

/// Where [`describe`] puts what an instruction reads and writes, [`Operands`] or [`NoUses`].
trait Uses {
    fn slot(&mut self, slot: u32, how: Slot) {
        self.slots(slot, 1, how);
    }
    fn slots(&mut self, from: u32, count: u32, how: Slot);
    fn constant(&mut self, index: u32, want: Want);
}

impl Uses for Operands {
    fn slots(&mut self, from: u32, count: u32, how: Slot) {
        self.slots.push((from, count, how));
    }

    fn constant(&mut self, index: u32, want: Want) {
        self.constants.push((index, want));
    }
}

/// The operands of each instruction, not recorded, what [`depths`] asks [`describe`] with.
struct NoUses;

impl Uses for NoUses {
    #[inline(always)]
    fn slots(&mut self, _: u32, _: u32, _: Slot) {}

    #[inline(always)]
    fn constant(&mut self, _: u32, _: Want) {}
}

/// Everything the checker needs to know about one instruction, for every instruction there is.
///
/// No catch-all, so a new instruction does not compile until described here. `None` is one a
/// checked body may not hold at all.
#[expect(
    clippy::too_many_lines,
    reason = "one arm per instruction, which is the point"
)]
fn describe<U: Uses>(instr: Instr, uses: &mut U) -> Option<Effect> {
    use Instr as I;
    use Slot::{Copy, Read, Store, Update, Write};
    let fx = Effect::of;
    Some(match instr {
        // constants
        I::PushUndefined
        | I::PushNull
        | I::PushTrue
        | I::PushFalse
        | I::PushEmpty
        | I::PushInt(_) => fx(0, 0, 1, 1).quiet(),
        I::PushConst(index) => {
            uses.constant(index, Want::Primitive);
            fx(0, 0, 1, 1).quiet()
        }
        // An engine operation of the engine's own code, which the operand check refuses in a cache.
        I::PushIntrinsic(id) if (id as usize) < crate::builtins::twins::INTRINSICS.len() => {
            fx(0, 0, 1, 1).quiet()
        }
        I::PushIntrinsic(_) => return None,

        // the stack
        I::Pop => fx(1, 1, 0, 0).quiet(),
        I::PopN(n) => fx(u64::from(n), u64::from(n), 0, 0).quiet(),
        I::Dup => fx(1, 0, 1, 1).quiet(),
        I::DupSecond => fx(2, 0, 1, 1).quiet(),
        I::Swap => fx(2, 0, 0, 0).quiet(),
        I::Peek(n) => fx(u64::from(n) + 1, 0, 1, 1).quiet(),
        I::Rot3Down => fx(3, 0, 0, 0).quiet(),

        // frame slots
        I::GetLocal(slot) => {
            uses.slot(slot, Copy);
            fx(0, 0, 1, 1).quiet()
        }
        I::GetLocalForCall(slot) => {
            uses.slot(slot, Copy);
            fx(0, 0, 2, 2).quiet()
        }
        I::GetLocalChecked(slot) => {
            uses.slot(slot, Copy);
            fx(0, 0, 1, 1)
        }
        I::SetLocal(slot) | I::InitLocal(slot) => {
            uses.slot(slot, Store);
            fx(1, 1, 0, 0).quiet()
        }
        I::SetLocalChecked(slot) | I::SetLocalConst(slot) => {
            uses.slot(slot, Store);
            fx(1, 1, 0, 0)
        }
        I::StoreLocal(slot) => {
            uses.slot(slot, Store);
            fx(1, 0, 0, 0).quiet()
        }
        I::IntLocal { local, .. } => {
            uses.slot(u32::from(local), Copy);
            fx(0, 0, 2, 2).quiet()
        }
        I::IntLocalChecked { local, .. } => {
            uses.slot(u32::from(local), Copy);
            fx(0, 0, 2, 2)
        }
        I::StrictEqIntLocal { local, .. } => {
            uses.slot(u32::from(local), Read);
            fx(0, 0, 1, 2).quiet()
        }
        I::StrictEqIntLocalChecked { local, .. } => {
            uses.slot(u32::from(local), Read);
            fx(0, 0, 1, 2)
        }
        I::GetVarForCallLocal { local, .. } => {
            uses.slot(u32::from(local), Copy);
            fx(0, 0, 3, 3).quiet()
        }
        I::GetVarForCallLocalChecked { local, .. } => {
            uses.slot(u32::from(local), Copy);
            fx(0, 0, 3, 3)
        }
        I::IntLocalProp { local, prop, .. } => {
            uses.slot(u32::from(local), Read);
            uses.constant(u32::from(prop), Want::Name);
            fx(0, 0, 2, 2)
        }
        I::Concat(n) => fx(u64::from(n), u64::from(n), 1, u64::from(n == 0)),
        I::ClearLocal(slot) => {
            uses.slot(slot, Write);
            fx(0, 0, 0, 0).quiet()
        }
        I::ClearLocals { from, count } => {
            uses.slots(u32::from(from), u32::from(count), Write);
            fx(0, 0, 0, 0).quiet()
        }

        // captured variables and names
        I::GetVar { .. } => fx(0, 0, 1, 1).quiet(),
        I::GetVarChecked { .. } | I::GetImport { .. } => fx(0, 0, 1, 1),
        I::GetVarForCall { .. } => fx(0, 0, 2, 2).quiet(),
        I::SetVar { .. } | I::InitVar { .. } => fx(1, 1, 0, 0).quiet(),
        I::SetVarChecked { .. } => fx(1, 1, 0, 0),
        I::StoreVar { .. } => fx(1, 0, 0, 0).quiet(),
        I::GetName(index)
        | I::TypeOfName(index)
        | I::GetNameOrArguments(index)
        | I::DeleteName(index) => {
            uses.constant(index, Want::Name);
            fx(0, 0, 1, 1)
        }
        I::GetNameForCall(index) => {
            uses.constant(index, Want::Name);
            fx(0, 0, 2, 2)
        }
        I::GetNameRef(index) => {
            uses.constant(index, Want::Name);
            fx(0, 0, 3, 3)
        }
        I::ResolveName(index) => {
            uses.constant(index, Want::Name);
            fx(0, 0, 2, 2)
        }
        I::SetNameRef(index) => {
            uses.constant(index, Want::Name);
            fx(3, 3, 1, 0)
        }
        I::SetName(index)
        | I::SetNameOrArguments(index)
        | I::DeclareEvalFunction(index)
        | I::SetEvalVar(index) => {
            uses.constant(index, Want::Name);
            fx(1, 1, 0, 0)
        }
        I::DeclareEvalVar(index) => {
            uses.constant(index, Want::Name);
            fx(0, 0, 0, 0)
        }
        I::CheckResolvable(index) => {
            uses.constant(index, Want::Name);
            fx(0, 0, 1, 1)
        }
        I::SetGlobalChecked(index) => {
            uses.constant(index, Want::Name);
            fx(2, 2, 1, 0)
        }

        // disposal
        I::NewDisposal(slot) => {
            uses.slot(slot, Write);
            fx(0, 0, 0, 0)
        }
        I::AddDisposable { slot, .. } => {
            uses.slot(u32::from(slot), Read);
            fx(1, 0, 0, 0)
        }
        I::DisposeNormal(slot) => {
            uses.slot(slot, Read);
            fx(0, 0, 0, 0)
        }
        I::DisposeThrow(slot) => {
            uses.slot(slot, Read);
            fx(1, 1, 0, 0).then(Flow::Leaves)
        }
        I::DisposeSeed(slot) | I::DisposeFail(slot) => {
            uses.slot(slot, Read);
            fx(1, 1, 0, 0).quiet()
        }
        I::DisposeStep(slot) => {
            uses.slot(slot, Read);
            fx(0, 0, 2, 2).quiet()
        }
        I::DisposeFinish(slot) => {
            uses.slot(slot, Read);
            fx(0, 0, 0, 0)
        }
        I::DisposeRethrow(slot) => {
            uses.slot(slot, Read);
            fx(0, 0, 0, 0).then(Flow::Leaves)
        }

        // scopes
        I::PushWith => fx(1, 1, 0, 0),
        I::PushScope(_) | I::CopyScope => fx(0, 0, 0, 0),
        I::PopScope => fx(0, 0, 0, 0).quiet(),

        // globals
        I::GetGlobal(index) | I::GetGlobalOrUndefined(index) => {
            uses.constant(index, Want::Name);
            fx(0, 0, 1, 1)
        }
        I::GetGlobalForCall(index) => {
            uses.constant(index, Want::Name);
            fx(0, 0, 2, 2)
        }
        I::SetGlobal(index) | I::DeclareGlobalFunction(index) | I::InitReplLexical(index) => {
            uses.constant(index, Want::Name);
            fx(1, 1, 0, 0)
        }
        I::CheckGlobalVar(index)
        | I::CheckGlobalLexical(index)
        | I::DeclareGlobalLexical(index)
        | I::CheckGlobalFunction(index)
        | I::DeclareGlobalVar(index) => {
            uses.constant(index, Want::Name);
            fx(0, 0, 0, 0)
        }

        // properties
        I::GetProp(index) | I::DeleteProp(index) => {
            uses.constant(index, Want::Name);
            fx(1, 1, 1, 0)
        }
        // The base over the `this` that is the receiver.
        I::GetPropSuper(index) => {
            uses.constant(index, Want::Name);
            fx(2, 2, 1, 0)
        }
        I::GetThisProp(index) => {
            uses.constant(index, Want::Name);
            fx(0, 0, 1, 1)
        }
        I::GetThisPropForCall(index) => {
            uses.constant(index, Want::Name);
            fx(0, 0, 2, 2)
        }
        I::GetPropForCall(index) => {
            uses.constant(index, Want::Name);
            fx(1, 1, 2, 1)
        }
        I::GetLocalProp { local, prop } => {
            uses.slot(u32::from(local), Read);
            uses.constant(u32::from(prop), Want::Name);
            fx(0, 0, 1, 1)
        }
        I::GetVarProp { prop, .. } => {
            uses.constant(u32::from(prop), Want::Name);
            fx(0, 0, 1, 1)
        }
        I::GetLocalPropKeep { local, prop } | I::GetLocalPropForCall { local, prop } => {
            uses.slot(u32::from(local), Read);
            uses.constant(u32::from(prop), Want::Name);
            fx(0, 0, 2, 2)
        }
        I::GetGlobalPropForCall { global, prop } => {
            uses.constant(u32::from(global), Want::Name);
            uses.constant(u32::from(prop), Want::Name);
            fx(0, 0, 2, 2)
        }
        I::AddLocalProp { local, prop }
        | I::SubLocalProp { local, prop }
        | I::MulLocalProp { local, prop } => {
            uses.slot(u32::from(local), Read);
            uses.constant(u32::from(prop), Want::Name);
            fx(1, 1, 1, 1)
        }
        I::AddLocalsProp { a, local, prop }
        | I::SubLocalsProp { a, local, prop }
        | I::MulLocalsProp { a, local, prop } => {
            uses.slot(u32::from(a), Read);
            uses.slot(u32::from(local), Read);
            uses.constant(u32::from(prop), Want::Name);
            fx(0, 0, 1, 2)
        }
        I::AddLocals { a, b } | I::SubLocals { a, b } | I::MulLocals { a, b } => {
            uses.slot(u32::from(a), Read);
            uses.slot(u32::from(b), Read);
            fx(0, 0, 1, 2)
        }
        I::AddLocalNumber { a, number }
        | I::SubLocalNumber { a, number }
        | I::MulLocalNumber { a, number } => {
            uses.slot(u32::from(a), Read);
            uses.constant(u32::from(number), Want::Number);
            fx(0, 0, 1, 2)
        }
        I::AddLocal { b } | I::SubLocal { b } | I::MulLocal { b } => {
            uses.slot(u32::from(b), Read);
            fx(1, 1, 1, 1)
        }
        I::AddMulLocals { a, b } | I::SubMulLocals { a, b } => {
            uses.slot(u32::from(a), Read);
            uses.slot(u32::from(b), Read);
            fx(1, 1, 1, 2)
        }
        I::AddLocalsToLocal { a, b, out }
        | I::SubLocalsToLocal { a, b, out }
        | I::MulLocalsToLocal { a, b, out } => {
            uses.slot(u32::from(a), Read);
            uses.slot(u32::from(b), Read);
            uses.slot(u32::from(out), Write);
            fx(0, 0, 0, 2)
        }
        I::AddLocalNumberToLocal { a, out, number }
        | I::SubLocalNumberToLocal { a, out, number } => {
            uses.slot(u32::from(a), Read);
            uses.slot(u32::from(out), Write);
            uses.constant(u32::from(number), Want::Number);
            fx(0, 0, 0, 2)
        }
        I::GetLocalElemToLocal { array, index, out } => {
            uses.slot(u32::from(array), Read);
            uses.slot(u32::from(index), Read);
            uses.slot(u32::from(out), Write);
            fx(0, 0, 0, 2)
        }
        I::AddLocalPropToLocal { local, out, prop }
        | I::SubLocalPropToLocal { local, out, prop }
        | I::MulLocalPropToLocal { local, out, prop } => {
            uses.slot(u32::from(local), Read);
            uses.slot(u32::from(out), Write);
            uses.constant(u32::from(prop), Want::Name);
            fx(1, 1, 0, 1)
        }
        I::AddMulLocalsToLocal { a, b, out } | I::SubMulLocalsToLocal { a, b, out } => {
            uses.slot(u32::from(a), Read);
            uses.slot(u32::from(b), Read);
            uses.slot(u32::from(out), Write);
            fx(1, 1, 0, 2)
        }
        I::DivToLocal(out) => {
            uses.slot(out, Write);
            fx(2, 2, 0, 0)
        }
        I::GetLocalPropToLocal { local, out, prop } => {
            uses.slot(u32::from(local), Read);
            uses.slot(u32::from(out), Write);
            uses.constant(u32::from(prop), Want::Name);
            fx(0, 0, 0, 1)
        }
        // The second tier reads it as the slot pushed and then returned, and a frame it hands back
        // there holds the pushed value.
        I::ReturnLocal(slot) => {
            uses.slot(slot, Read);
            fx(0, 0, 0, 1).quiet().then(Flow::Leaves)
        }
        I::GetElem | I::DeleteElem => fx(2, 2, 1, 0),
        I::GetElemSuper => fx(3, 3, 1, 0),
        I::GetLocalElem { array, index } => {
            uses.slot(u32::from(array), Read);
            uses.slot(u32::from(index), Read);
            fx(0, 0, 1, 2)
        }
        I::AddIntoProp(index) | I::SubIntoProp(index) | I::MulIntoProp(index) => {
            uses.constant(index, Want::Name);
            fx(3, 3, 0, 0)
        }
        I::SetPropDrop(index) => {
            uses.constant(index, Want::Name);
            fx(2, 2, 0, 0)
        }
        I::SetProp(index) => {
            uses.constant(index, Want::Name);
            fx(2, 2, 1, 0)
        }
        I::SetPropSuper(index) => {
            uses.constant(index, Want::Name);
            fx(3, 3, 1, 0)
        }
        I::SetElemDrop => fx(3, 3, 0, 0),
        I::SetElem => fx(3, 3, 1, 0),
        I::SetElemSuper => fx(4, 4, 1, 0),

        // building objects
        I::NewObject => fx(0, 0, 1, 1),
        I::NewObjectConst(index) => {
            uses.constant(index, Want::Layout);
            fx(0, 0, 1, 1)
        }
        I::InitProp { .. } => fx(2, 1, 0, 0).quiet(),
        I::NewArray(_) => fx(0, 0, 1, 1),
        I::NewArrayConst(index) => {
            uses.constant(index, Want::Elements);
            fx(0, 0, 1, 1)
        }
        I::DefineProp(index) | I::DefineGetter(index) | I::DefineSetter(index) => {
            uses.constant(index, Want::Name);
            fx(2, 1, 0, 0)
        }
        I::DefineComputed | I::DefineComputedGetter | I::DefineComputedSetter => fx(3, 2, 0, 0),
        I::AppendElem | I::AppendSpread | I::SetProto | I::ObjectSpread => fx(2, 1, 0, 0),
        I::AppendValues(n) => fx(u64::from(n) + 1, u64::from(n), 0, 0),

        // calls
        I::Call(argc) => fx(u64::from(argc) + 2, u64::from(argc) + 2, 1, 0),
        I::CallArguments | I::CallSpread | I::DirectEvalSpread(_) => fx(3, 3, 1, 0),
        I::ReflectArguments => fx(4, 4, 1, 0),
        // The slow path moves the arguments up one to make room for `this` before it enters the
        // callee, and that one is above the top it found.
        I::New(argc) => fx(u64::from(argc) + 1, u64::from(argc) + 1, 1, 1),
        I::NewSpread => fx(2, 2, 1, 0),
        // The function stays. The parent, the arguments and the new target go, and the object made
        // takes their place.
        I::SuperCall(argc) => fx(u64::from(argc) + 3, u64::from(argc) + 2, 1, 0),
        I::SuperCallSpread => fx(4, 3, 1, 0),
        I::BindThis | I::BindThisVar { .. } | I::BindThisImplicit => fx(1, 0, 0, 0),
        I::InitializeInstance => fx(2, 2, 1, 0),
        I::DirectEval(argc) => fx(u64::from(argc) + 2, u64::from(argc) + 2, 1, 0),
        // A derived constructor's refusal of what it returned is thrown once its frame is gone,
        // which makes it the caller's to catch and not this frame's.
        I::Return => fx(1, 1, 0, 0).quiet().then(Flow::Leaves),
        I::ReturnUndefined => fx(0, 0, 0, 1).quiet().then(Flow::Leaves),

        // operators
        I::Add
        | I::Sub
        | I::Mul
        | I::Div
        | I::Rem
        | I::Pow
        | I::BitAnd
        | I::BitOr
        | I::BitXor
        | I::Shl
        | I::Shr
        | I::UShr
        | I::LooseEq
        | I::LooseNe
        | I::Lt
        | I::Le
        | I::Gt
        | I::Ge
        | I::In
        | I::InstanceOf
        | I::ObjectRest => fx(2, 2, 1, 0),
        I::StrictEq | I::StrictNe => fx(2, 2, 1, 0).quiet(),
        I::EqNull | I::NeNull | I::Not | I::TypeOf | I::Void => fx(1, 1, 1, 0).quiet(),
        I::Neg | I::Pos | I::BitNot | I::ToNumeric | I::Inc | I::Dec | I::ToStringOp => {
            fx(1, 1, 1, 0)
        }
        I::StepLocal { slot, .. } => {
            uses.slot(u32::from(slot), Update);
            fx(0, 0, 0, 1)
        }
        I::PostStepLocal { slot, .. } => {
            uses.slot(u32::from(slot), Update);
            fx(0, 0, 1, 2)
        }
        I::StepGlobal { index, .. } => {
            uses.constant(u32::from(index), Want::Name);
            fx(0, 0, 0, 1)
        }
        I::RequireCoercible => fx(1, 0, 0, 0),
        // The object the key belongs to is under it, and is looked at before the key is made.
        I::ToPropertyKey => fx(2, 1, 1, 0),

        // control flow
        I::Jump(target) => fx(0, 0, 0, 0).quiet().then(Flow::Jump(target)),
        I::JumpIfLt(target)
        | I::JumpIfLe(target)
        | I::JumpIfGt(target)
        | I::JumpIfGe(target)
        | I::JumpIfNotLt(target)
        | I::JumpIfNotLe(target)
        | I::JumpIfNotGt(target)
        | I::JumpIfNotGe(target)
        | I::JumpIfStrictEq(target)
        | I::JumpIfNotStrictEq(target) => fx(2, 2, 0, 0).then(Flow::Branch { target, taken: -2 }),
        I::JumpIfTrue(target) | I::JumpIfFalse(target) => {
            fx(1, 1, 0, 0).then(Flow::Branch { target, taken: -1 })
        }
        // Pops along the way that falls through, and keeps the value along the jump.
        I::JumpIfTrueElsePop(target)
        | I::JumpIfFalseElsePop(target)
        | I::JumpIfNullishElsePop(target) => fx(1, 1, 0, 0).then(Flow::Branch { target, taken: 0 }),
        // The other way round, pops along the jump.
        I::JumpIfNullish(target) => fx(1, 0, 0, 0).then(Flow::Branch { target, taken: -1 }),
        I::Switch(table) => fx(1, 0, 0, 0).quiet().then(Flow::Switch(table)),

        // exceptions
        I::Throw => fx(1, 1, 0, 0).then(Flow::Leaves),
        // Never emitted, a `try` is its handler table.
        I::TryStart(_) | I::TryEnd | I::FinallyEnd => return None,

        // iteration
        I::GetIterator(line) | I::GetAsyncIterator(line) => {
            uses.constant(line, Want::Symbol);
            uses.constant(line.saturating_add(1), Want::Name);
            fx(1, 1, 3, 2)
        }
        I::ForInStart => fx(1, 1, 3, 2),
        // The triple the loop stands on is read, and its flag or its position written, in place.
        I::IteratorNext(target) | I::ForInNext(target) => {
            fx(3, 0, 1, 1).then(Flow::Branch { target, taken: 0 })
        }
        I::IteratorNextRaw | I::IteratorRest => fx(3, 0, 1, 1),
        I::IteratorSkip => fx(3, 0, 0, 1),
        I::IteratorStep(target) => fx(2, 1, 1, 0).then(Flow::Branch { target, taken: -1 }),
        I::IteratorClose => fx(3, 3, 0, 0),
        I::AsyncCloseBegin(target) | I::AsyncCloseQuiet(target) => {
            fx(3, 3, 1, 0).then(Flow::Branch { target, taken: -3 })
        }
        I::AsyncCloseCheck => fx(1, 1, 0, 0),
        I::IteratorCloseThrow => fx(4, 4, 0, 0).then(Flow::Leaves),

        // functions and classes
        I::Closure(index) => {
            uses.constant(index, Want::Function);
            fx(0, 0, 1, 1)
        }
        I::TemplateObject(index) => {
            uses.constant(index, Want::Template);
            fx(0, 0, 1, 1)
        }
        I::NewRegExp(index) => {
            uses.constant(index, Want::Pattern);
            fx(0, 0, 1, 1)
        }
        I::SetFunctionName(index) => {
            uses.constant(index, Want::Name);
            fx(1, 0, 0, 0)
        }
        I::NameFromKey(_) => fx(2, 0, 0, 0),
        I::NameLikeCallee => fx(1, 0, 0, 0),
        I::InferClassName(index) => {
            uses.constant(index, Want::Name);
            fx(1, 0, 0, 0)
        }
        // Never emitted, a class is `MakeClassPair` and the members after it.
        I::MakeClass(_) => return None,
        I::GetThis | I::GetArguments | I::RestArgs(_) => fx(0, 0, 1, 1),
        I::GetSuperBase => fx(1, 1, 1, 0),
        I::GetSuperConstructor => fx(1, 0, 1, 1),
        I::GetNewTarget
        | I::GetCallee
        | I::GetHome
        | I::GetArg(_)
        | I::GetInitializer
        | I::FieldKey(_) => fx(0, 0, 1, 1).quiet(),
        I::GetGlobalThis => fx(0, 0, 1, 1).quiet(),
        I::GetImplicit(index) => {
            uses.constant(index, Want::Name);
            fx(0, 0, 1, 1)
        }
        I::SetArguments => fx(1, 1, 0, 0).quiet(),
        I::MakeClassPair => fx(2, 2, 2, 0),
        I::DefineField(_) | I::DeferStatic(_) => {
            if let I::DeferStatic(slot) = instr {
                uses.slot(slot, Read);
            }
            fx(4, 2, 0, 0)
        }
        I::SetInitializer => fx(3, 1, 0, 0),
        I::DefinePrivate(index) => {
            uses.constant(index, Want::Name);
            fx(3, 2, 0, 0)
        }
        I::RunStatics(slot) => {
            uses.slot(slot, Read);
            fx(2, 0, 0, 0)
        }
        I::NewPrivateName(index) => {
            uses.constant(index, Want::Name);
            fx(0, 0, 1, 1).quiet()
        }
        I::GetPrivate(index) | I::HasPrivate(index) => {
            uses.constant(index, Want::Name);
            fx(2, 2, 1, 0)
        }
        // The receiver and the name are both on the stack before the read takes them.
        I::GetThisPrivate { site, .. } => {
            uses.constant(u32::from(site), Want::Name);
            fx(0, 0, 1, 2)
        }
        I::SetPrivate(index) => {
            uses.constant(index, Want::Name);
            fx(3, 3, 1, 0)
        }
        I::SetHome(depth) => fx(u64::from(depth) + 1, 0, 0, 0).quiet(),
        I::DefineMethod(_) => fx(3, 2, 0, 0),

        // generators and async
        // The value handed out goes, and the one the resume sends arrives in its place.
        I::Yield | I::YieldResult | I::Await => fx(1, 1, 1, 0).quiet().then(Flow::Suspends),
        // The first stop, which a resume leaves without sending anything.
        I::GeneratorStart => fx(0, 0, 0, 0).quiet().then(Flow::Suspends),
        // Pops the sent value and throws it, where the resume was a `throw`.
        I::ResumeCheck(on_return) => {
            let flow = if on_return == Pc::MAX {
                Flow::Next
            } else {
                Flow::Branch {
                    target: on_return,
                    taken: 0,
                }
            };
            fx(1, 0, 0, 0).then(flow)
        }
        // Never emitted, `yield*` is written out as its loop.
        I::YieldStar => return None,
        I::ImportCall { argc, .. } => fx(u64::from(argc), u64::from(argc), 1, 0),
        I::ImportMeta => fx(0, 0, 1, 1),
        I::ResumeIgnore => fx(0, 0, 0, 0).quiet(),
        I::DelegateCall(base) => {
            uses.slots(base, 2, Read);
            fx(3, 0, 2, 2)
        }
        I::DelegateResult(target) => fx(1, 1, 1, 0).then(Flow::Branch { target, taken: 0 }),
        I::DelegateResume(base) => {
            uses.slots(base, 2, Write);
            fx(1, 1, 0, 0).quiet()
        }

        // odds and ends
        I::Debugger(_) => fx(0, 0, 0, 0),
        I::ThrowReference(index) | I::ThrowType(index) => {
            uses.constant(index, Want::Name);
            fx(0, 0, 0, 0).then(Flow::Leaves)
        }
        // `ToObject` is in the set for a `with` and a `for…in` that no longer use it.
        I::ToObject => return None,
        I::Nop | I::CountBlock(_) => fx(0, 0, 0, 0).quiet(),
    })
}

/// A captured variable an instruction reads or writes, how many scopes out, and which slot.
fn captured(instr: Instr) -> Option<(u32, u32)> {
    match instr {
        Instr::GetVar { depth, index }
        | Instr::GetVarChecked { depth, index }
        | Instr::GetImport { depth, index }
        | Instr::GetVarForCall { depth, index }
        | Instr::SetVar { depth, index }
        | Instr::SetVarChecked { depth, index }
        | Instr::StoreVar { depth, index }
        | Instr::InitVar { depth, index }
        | Instr::BindThisVar { depth, index } => Some((u32::from(depth), index)),
        Instr::GetVarProp { depth, index, .. }
        | Instr::GetVarForCallLocal { depth, index, .. }
        | Instr::GetVarForCallLocalChecked { depth, index, .. }
        | Instr::GetThisPrivate { depth, index, .. } => Some((u32::from(depth), u32::from(index))),
        _ => None,
    }
}

// One body on its own, its tables and its operands

/// The flags a cached script's body may have at all, any other bit refused.
const KNOWN: CodeFlags = CodeFlags::STRICT
    .union(CodeFlags::GENERATOR)
    .union(CodeFlags::ASYNC)
    .union(CodeFlags::ARROW)
    .union(CodeFlags::METHOD)
    .union(CodeFlags::CONSTRUCTOR)
    .union(CodeFlags::DERIVED)
    .union(CodeFlags::USES_ARGUMENTS)
    .union(CodeFlags::USES_DIRECT_EVAL)
    .union(CodeFlags::SCRIPT)
    .union(CodeFlags::SIMPLE_PARAMS)
    .union(CodeFlags::HAS_SCOPE)
    .union(CodeFlags::CLASS_FIELD)
    .union(CodeFlags::IN_FUNCTION)
    .union(CodeFlags::INDEPENDENT_SCOPE)
    .union(CodeFlags::HOME)
    .union(CodeFlags::SUPER_CALL)
    .union(CodeFlags::NEVER_AWAITS)
    .union(CodeFlags::LOOPS)
    .union(CodeFlags::INSTANCEOF);

/// What a script's own body may say of itself, script, strict, `arguments` and `eval`.
const SCRIPT_FLAGS: CodeFlags = CodeFlags::SCRIPT
    .union(CodeFlags::STRICT)
    .union(CodeFlags::USES_ARGUMENTS)
    .union(CodeFlags::USES_DIRECT_EVAL)
    .union(CodeFlags::HAS_SCOPE)
    .union(CodeFlags::LOOPS)
    .union(CodeFlags::INSTANCEOF);

/// The deepest scope chain a body may be checked against, keeping the check linear.
const DEEPEST: u32 = 1 << 12;

/// One body, with what checking it needs from the rest of the program.
struct Body<'a> {
    code: &'a Code,
    at: usize,
    root: bool,
    index: &'a FxHashMap<u32, usize>,
    program: &'a Program<'a>,
}

impl Body<'_> {
    fn refuse<T>(&self, at: Option<Pc>, why: &'static str) -> Result<T, Refusal> {
        Err(Refusal {
            body: self.at,
            at,
            why,
        })
    }

    /// The tables' own consistency, sizes, positions and flags.
    fn tables(&self) -> Result<(), Refusal> {
        let code = self.code;
        let len = code.instrs.len();
        // The compiler's own bound on a body, and past it a position no longer fits a `Pc`.
        if len == 0 || len > (1 << 22) + 1 {
            return self.refuse(
                None,
                "a body has between one instruction and the most the compiler emits",
            );
        }
        let len = len as Pc;
        if code.spans.len() != code.instrs.len() {
            return self.refuse(None, "a body has one span per instruction");
        }
        // Except the span a `finally`'s rethrow is written with, which says no place at all.
        if let Some(at) = code.spans.iter().position(|span| {
            span > self.program.source_bytes && span != crate::host::report::RETHROW
        }) {
            return self.refuse(
                Some(at as Pc),
                "an instruction's span is outside the source",
            );
        }
        if code.span.0 > code.span.1 || code.span.1 > self.program.source_bytes {
            return self.refuse(None, "a body's span is outside the source");
        }
        if code.entry >= len || code.hoist_end >= len || code.params_end > len {
            return self.refuse(
                None,
                "the entry and the prologue's boundaries are inside the body",
            );
        }
        // A frame's operand stack must fit the fast call path's sixteen bits, its slots what the
        // program names.
        if code.max_stack > u32::from(u16::MAX) {
            return self.refuse(
                None,
                "a body's operand stack fits the call path's sixteen bits",
            );
        }
        let names = u64::from(self.program.source_bytes) + 4 * u64::from(len) + 64;
        if u64::from(code.locals) > names {
            return self.refuse(
                None,
                "a body has no more frame slots than its program could name",
            );
        }
        if code.module_scope != u32::MAX || code.lazy.is_some() || code.eval_ctx.is_some() {
            return self.refuse(
                None,
                "a script's bodies are compiled, and none is a module's or an eval's",
            );
        }
        for table in &code.switches {
            let arms = table.dense.iter().copied().chain(table.cases());
            if table.default >= len || arms.into_iter().any(|target| target >= len) {
                return self.refuse(None, "every arm of a switch table is inside the body");
            }
        }
        let mut priorities = FxHashMap::default();
        for handler in &code.handlers {
            if handler.start > handler.end || handler.end > len {
                return self.refuse(None, "a handler guards a range inside the body");
            }
            if handler.catch != Pc::MAX && handler.catch >= len {
                return self.refuse(None, "a handler lands inside the body");
            }
            let meaning = (handler.catch, handler.stack_depth, handler.scope_depth);
            if let Some(previous) = priorities.insert(handler.priority, meaning)
                && previous != meaning
            {
                return self.refuse(
                    None,
                    "a handler priority identifies one landing and frame state",
                );
            }
        }
        self.flags()
    }

    /// A stub's own record, its header flags, length and text span, nothing to run.
    fn stub(&self) -> Result<(), Refusal> {
        let code = self.code;
        let empty = code.instrs.is_empty()
            && code.spans.is_empty()
            && code.constants.is_empty()
            && code.caches.is_empty()
            && code.handlers.is_empty()
            && code.switches.is_empty()
            && code.scope_names.is_empty()
            && code.mapped_params.is_empty()
            && code.strict_sites.is_empty();
        if !empty || code.lazy.is_none() || code.module_scope != u32::MAX || code.eval_ctx.is_some()
        {
            return self.refuse(None, "a stub holds nothing but what compiling it needs");
        }
        if code.flags.bits() & !STUB_FLAGS.bits() != 0 {
            return self.refuse(None, "a stub's flags are the ones a header decides");
        }
        if code.span.0 > code.span.1 || code.span.1 > self.program.source_bytes {
            return self.refuse(None, "a body's span is outside the source");
        }
        if code.arity > code.param_count || code.param_count > self.program.source_bytes {
            return self.refuse(
                None,
                "a stub has no more parameters than its source could write",
            );
        }
        Ok(())
    }

    /// What the flags may say, on their own and against what the body holds.
    fn flags(&self) -> Result<(), Refusal> {
        let flags = self.code.flags;
        if flags.bits() & !KNOWN.bits() != 0 {
            return self.refuse(None, "a body's flags are ones this engine knows, and none marks it unfinished, a module or an eval");
        }
        if self.root {
            if !flags.contains(CodeFlags::SCRIPT) || flags.bits() & !SCRIPT_FLAGS.bits() != 0 {
                return self.refuse(
                    None,
                    "the root is a script, and nothing that describes a function",
                );
            }
        } else if flags.contains(CodeFlags::SCRIPT) {
            return self.refuse(None, "only the root is a script");
        }
        if flags.contains(CodeFlags::NEVER_AWAITS)
            && (!flags.contains(CodeFlags::ASYNC)
                || flags.contains(CodeFlags::GENERATOR)
                || self.code.instrs.contains(&Instr::Await))
        {
            return self.refuse(
                None,
                "only an async function with no `await` runs as one that never awaits",
            );
        }
        // Each parameter takes some of the source, and compiled code reads one by its place.
        if self.code.param_count > self.program.source_bytes {
            return self.refuse(
                None,
                "a body has no more parameters than its source could write",
            );
        }
        Ok(())
    }

    /// Every operand of every instruction, reached or not.
    fn operands(&self) -> Result<(), Refusal> {
        let code = self.code;
        let len = code.instrs.len() as Pc;
        let mut uses = Operands::default();
        for (at, &instr) in code.instrs.iter().enumerate() {
            let at = at as Pc;
            uses.slots.clear();
            uses.constants.clear();
            let Some(effect) = describe(instr, &mut uses) else {
                return self.refuse(Some(at), "an instruction the compiler never emits");
            };
            for &(first, count, _) in &uses.slots {
                if u64::from(first) + u64::from(count) > u64::from(code.locals) {
                    return self.refuse(Some(at), "a frame slot is past the body's slots");
                }
            }
            for &(index, want) in &uses.constants {
                self.constant(at, index, want)?;
            }
            match effect.flow {
                Flow::Jump(target) | Flow::Branch { target, .. } if target >= len => {
                    return self.refuse(Some(at), "a branch lands outside the body");
                }
                Flow::Switch(table) if table as usize >= code.switches.len() => {
                    return self.refuse(Some(at), "a switch names a table the body does not have");
                }
                _ => {}
            }
            match instr {
                Instr::PushScope(index) if index as usize >= code.scope_names.len() => {
                    return self.refuse(
                        Some(at),
                        "a scope is opened over a description the body does not have",
                    );
                }
                // A capacity is an allocation, no larger than the literal it is for could be.
                Instr::NewArray(capacity) if capacity > self.program.source_bytes => {
                    return self.refuse(Some(at), "an array literal is no longer than its source");
                }
                // An argument is read by its parameter's place, below the parameters written.
                Instr::GetArg(index) | Instr::RestArgs(index) if index >= code.param_count => {
                    return self
                        .refuse(Some(at), "an argument is read past the parameters written");
                }
                Instr::ImportCall { argc, .. } if !matches!(argc, 1 | 2) => {
                    return self.refuse(
                        Some(at),
                        "`import()` takes a specifier and at most its options",
                    );
                }
                // What the compiler writes only for the engine's own source, an `eval`'s text, a
                // module or a console's input, none of them a script a cache holds. The stack
                // depths of those bodies still follow them in `describe`.
                Instr::PushIntrinsic(_)
                | Instr::GetImplicit(_)
                | Instr::DeclareEvalVar(_)
                | Instr::DeclareEvalFunction(_)
                | Instr::SetEvalVar(_)
                | Instr::InitReplLexical(_)
                | Instr::GetImport { .. }
                | Instr::ImportMeta => {
                    return self.refuse(
                        Some(at),
                        "an instruction only a built-in, an eval, a module or a console is compiled to",
                    );
                }
                _ => {}
            }
            if let Some((depth, _)) = captured(instr)
                && depth >= DEEPEST
            {
                return self.refuse(
                    Some(at),
                    "a captured variable is further out than any chain of scopes",
                );
            }
        }
        Ok(())
    }

    /// One pool entry, as the instruction at `at` reads it.
    fn constant(&self, at: Pc, index: u32, want: Want) -> Result<(), Refusal> {
        let Some(constant) = self.code.constants.get(index as usize) else {
            return self.refuse(Some(at), "a constant is past the pool");
        };
        let fits = match (want, constant) {
            (Want::Name, Constant::String(_))
            | (Want::Number, Constant::Number(_))
            | (Want::Primitive, Constant::Number(_) | Constant::String(_) | Constant::BigInt(_))
            | (Want::Elements, Constant::Array(_))
            | (Want::Pattern, Constant::RegExp { .. }) => true,
            (Want::Function, Constant::Function(id)) => {
                self.index.get(&id.raw()).is_some_and(|&body| body != 0)
            }
            (Want::Layout, Constant::Object { keys }) => {
                let mut seen = FxHashSet::default();
                keys.len() < crate::heap::shape::DICTIONARY_THRESHOLD as usize
                    && keys.iter().all(|key| seen.insert(key.raw()))
            }
            (Want::Template, Constant::TemplateStrings(parts)) => {
                parts.cooked.len() == parts.raw.len()
            }
            (Want::Symbol, Constant::Symbol(number)) => {
                usize::from(*number) < crate::realm::WELL_KNOWN_COUNT
            }
            _ => false,
        };
        if !fits {
            return self.refuse(Some(at), match want {
                Want::Function => "a closure names a body of this program other than the script",
                Want::Layout => "an object literal's layout names each key once, and fewer than a dictionary's",
                _ => "a constant is not the kind of value the instruction reads it as",
            });
        }
        if let Constant::Array(array) = constant
            && (array.capacity > self.program.source_bytes
                || array.values.len() > array.capacity as usize)
        {
            return self.refuse(Some(at), "an array literal is no longer than its source");
        }
        Ok(())
    }
}

// One body, followed, the stack, the scopes and what the values are

/// What the checker knows about one value, absent from [`Known`] when nothing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// An object, made by `NewObject` or `MakeClassPair`, or a literal something has since seen.
    Object,
    /// The literal the instruction at this position made, untouched since but moved.
    Fresh(Pc),
}

/// The values the checker knows something about, by stack position or frame slot.
type Known = Vec<(u32, Kind)>;

fn get(known: &Known, at: u32) -> Option<Kind> {
    known
        .iter()
        .find(|(held, _)| *held == at)
        .map(|&(_, kind)| kind)
}

fn set(known: &mut Known, at: u32, kind: Option<Kind>) {
    known.retain(|(held, _)| *held != at);
    if let Some(kind) = kind {
        let place = known
            .iter()
            .position(|(held, _)| *held > at)
            .unwrap_or(known.len());
        known.insert(place, (at, kind));
    }
}

/// Merges what two ways into one place both say, answering whether it changed.
fn join(into: &mut Known, from: &Known) -> bool {
    let before = into.len();
    let mut changed = false;
    into.retain_mut(|(at, kind)| match get(from, *at) {
        Some(other) if other == *kind => true,
        Some(_) => {
            changed |= *kind != Kind::Object;
            *kind = Kind::Object;
            true
        }
        None => false,
    });
    changed || into.len() != before
}

/// What is true on the way into an instruction.
#[derive(Clone, PartialEq, Eq, Debug)]
struct State {
    /// How deep the operand stack is.
    depth: u32,
    /// Which scopes this frame has open, a [`Chain`] node, or a set behind handlers.
    scope: u32,
    /// For a generator, whether its first stop is behind it. True from the start of anything else.
    started: bool,
    stack: Known,
    slots: Known,
}

impl State {
    /// The same state at another depth, forgetting what it knew about values that are gone.
    fn at_depth(&self, depth: u64) -> Self {
        self.clone().into_depth(depth)
    }

    /// [`State::at_depth`] of a state no longer needed as it was, without copying.
    fn into_depth(mut self, depth: u64) -> Self {
        let depth = depth as u32;
        self.stack.retain(|(held, _)| *held < depth);
        self.depth = depth;
        self
    }
}

/// Marks the literal made at `made` as seen, an ordinary object from here on.
fn escape(state: &mut State, made: Pc) {
    for (_, kind) in state.stack.iter_mut().chain(state.slots.iter_mut()) {
        if *kind == Kind::Fresh(made) {
            *kind = Kind::Object;
        }
    }
}

/// The scopes a frame can have open, a tree of `PushScope` and `PushWith` nodes.
///
/// Node zero is none open, equal chains equal numbers. A place only handlers reach may hold a set
/// of nodes, [`Chain::SET`] and up, since unwinding only closes scopes.
struct Chain {
    links: Vec<Link>,
    made: FxHashMap<(u32, u32), u32>,
    sets: Vec<SmallVec<[u32; 2]>>,
    set_ids: FxHashMap<SmallVec<[u32; 2]>, u32>,
}

#[derive(Clone, Copy)]
struct Link {
    parent: u32,
    /// How many of this frame's own scopes are open, counting this one.
    level: u32,
    /// How many variables it holds. A `with` holds none a captured read could name.
    size: u32,
}

impl Chain {
    /// Where the numbers of sets begin, far past any node a body could make.
    const SET: u32 = 1 << 31;

    fn new() -> Self {
        Self {
            links: vec![Link {
                parent: u32::MAX,
                level: 0,
                size: 0,
            }],
            made: FxHashMap::default(),
            sets: Vec::new(),
            set_ids: FxHashMap::default(),
        }
    }

    fn level(&self, node: u32) -> u32 {
        self.links[node as usize].level
    }

    /// The chains a scope stands for, the one node, or every node of a set.
    fn members(&self, scope: u32) -> SmallVec<[u32; 2]> {
        if scope >= Self::SET {
            self.sets[(scope - Self::SET) as usize].clone()
        } else {
            smallvec::smallvec![scope]
        }
    }

    /// The scope standing for all of these chains, where there is one.
    fn set(&mut self, mut members: SmallVec<[u32; 2]>) -> u32 {
        members.sort_unstable();
        members.dedup();
        if let [only] = members[..] {
            return only;
        }
        if let Some(&id) = self.set_ids.get(&members) {
            return id;
        }
        let id = Self::SET + self.sets.len() as u32;
        self.sets.push(members.clone());
        self.set_ids.insert(members, id);
        id
    }

    /// Every chain either scope stands for.
    fn union(&mut self, a: u32, b: u32) -> u32 {
        let mut members = self.members(a);
        members.extend(self.members(b));
        self.set(members)
    }

    /// What an instruction leaves open from each chain it may find, `step` answering for one.
    fn map(&mut self, scope: u32, mut step: impl FnMut(&mut Self, u32) -> u32) -> u32 {
        if scope < Self::SET {
            return step(self, scope);
        }
        let members: SmallVec<[u32; 2]> = self
            .members(scope)
            .into_iter()
            .map(|node| step(self, node))
            .collect();
        self.set(members)
    }

    fn child(&mut self, parent: u32, key: u32, size: u32) -> u32 {
        let level = self.level(parent) + 1;
        let links = &mut self.links;
        *self.made.entry((parent, key)).or_insert_with(|| {
            links.push(Link {
                parent,
                level,
                size,
            });
            (links.len() - 1) as u32
        })
    }

    /// The node `levels` out from `node`, which has at least that many.
    fn up(&self, mut node: u32, levels: u32) -> u32 {
        for _ in 0..levels {
            node = self.links[node as usize].parent;
        }
        node
    }

    /// The sizes of the scopes open at `node`, innermost first.
    fn sizes(&self, mut node: u32) -> Vec<u32> {
        let mut sizes = Vec::with_capacity(self.level(node) as usize);
        while node != 0 {
            let link = self.links[node as usize];
            sizes.push(link.size);
            node = link.parent;
        }
        sizes
    }
}

/// What the rules that span bodies need to know of one.
#[derive(Default, Debug)]
struct Summary {
    /// The bodies it closes over where reached, with the open scopes' sizes, innermost first.
    closures: Vec<(usize, Vec<u32>)>,
    /// The least chain it may be closed over, each scope at least its entry's size.
    needs: Vec<u32>,
    /// Whether it reads the running function, which the script's own frame has none of.
    reads_function: bool,
    /// Whether it binds the running constructor's own `this`, which only a function's frame has.
    reads_constructor: bool,
}

/// Where an operand an instruction insists is an object is, counted from the top.
///
/// Not `DefineProp` and `DefineComputed`, whose field initializers' `this` is whatever they were
/// called with.
fn wants_object(instr: Instr) -> Option<u32> {
    Some(match instr {
        Instr::DirectEvalSpread(_) => 1,
        Instr::DefineGetter(_)
        | Instr::DefineSetter(_)
        | Instr::SetProto
        | Instr::ObjectSpread
        | Instr::RunStatics(_) => 2,
        Instr::DefineComputedGetter
        | Instr::DefineComputedSetter
        | Instr::DefineMethod(_)
        | Instr::SetInitializer => 3,
        Instr::DefineField(_) | Instr::DeferStatic(_) => 4,
        _ => return None,
    })
}

/// Where the literal an instruction fills is, counted from the top.
fn fills(instr: Instr) -> Option<u32> {
    match instr {
        Instr::InitProp { .. } | Instr::AppendElem | Instr::AppendSpread => Some(2),
        Instr::AppendValues(n) => n.checked_add(1),
        _ => None,
    }
}

/// Whether an instruction only moves the values it reaches, leaving a literal unseen.
fn moves(instr: Instr) -> bool {
    matches!(
        instr,
        Instr::Pop
            | Instr::PopN(_)
            | Instr::Dup
            | Instr::DupSecond
            | Instr::Peek(_)
            | Instr::Swap
            | Instr::Rot3Down
            | Instr::SetLocal(_)
            | Instr::InitLocal(_)
            | Instr::SetLocalChecked(_)
            | Instr::SetLocalConst(_)
            | Instr::StoreLocal(_)
    )
}

/// A captured variable's place and its scope's least size, for an instruction using one.
fn reaches_scope(instr: Instr) -> Option<(u32, u32)> {
    match instr {
        Instr::DeclareGlobalLexical(_) => Some((0, 0)),
        other => captured(other).map(|(depth, index)| (depth, index + 1)),
    }
}

/// How much checker time a body of `len` instructions may take before it is refused.
fn budget(len: usize) -> u64 {
    32 * len as u64 + 4096
}

/// Every instruction something lands on, as the start of a block.
struct Blocks {
    /// Each instruction's place among the block starts, or `u32::MAX`.
    start: Vec<u32>,
    count: usize,
}

impl Blocks {
    fn of(code: &Code) -> Self {
        let len = code.instrs.len();
        let mut leader = vec![false; len + 1];
        leader[code.entry as usize] = true;
        let mut uses = Operands::default();
        for (at, &instr) in code.instrs.iter().enumerate() {
            uses.slots.clear();
            uses.constants.clear();
            match describe(instr, &mut uses).map_or(Flow::Leaves, |effect| effect.flow) {
                Flow::Next => continue,
                Flow::Jump(target) | Flow::Branch { target, .. } => leader[target as usize] = true,
                Flow::Switch(_) | Flow::Leaves | Flow::Suspends => {}
            }
            leader[at + 1] = true;
        }
        for table in &code.switches {
            for target in table
                .dense
                .iter()
                .copied()
                .chain(table.cases())
                .chain(std::iter::once(table.default))
            {
                leader[target as usize] = true;
            }
        }
        for handler in code
            .handlers
            .iter()
            .filter(|handler| handler.catch != Pc::MAX)
        {
            leader[handler.catch as usize] = true;
        }
        let mut count = 0;
        let start = leader[..len]
            .iter()
            .map(|&held| {
                if held {
                    count += 1;
                    count as u32 - 1
                } else {
                    u32::MAX
                }
            })
            .collect();
        Self { start, count }
    }

    fn of_pc(&self, at: Pc) -> Option<usize> {
        match self.start.get(at as usize) {
            Some(&index) if index != u32::MAX => Some(index as usize),
            _ => None,
        }
    }
}

/// Which handlers guard each instruction, every enclosing `catch`, flat, one run each.
///
/// Every one rather than the unwinder's narrowest, which only makes the rules stricter.
struct Guards {
    first: Vec<u32>,
    handlers: Vec<u32>,
}

impl Guards {
    fn of(code: &Code, limit: u64) -> Option<Self> {
        let len = code.instrs.len();
        if code.handlers.is_empty() {
            return Some(Self {
                first: Vec::new(),
                handlers: Vec::new(),
            });
        }
        let mut count = vec![0u32; len + 1];
        let mut total = 0u64;
        for handler in code
            .handlers
            .iter()
            .filter(|handler| handler.catch != Pc::MAX)
        {
            total += u64::from(handler.end - handler.start);
            if total > limit {
                return None;
            }
            for at in handler.start..handler.end {
                count[at as usize] += 1;
            }
        }
        let mut first = Vec::with_capacity(len + 1);
        let mut sum = 0u32;
        for held in &count {
            first.push(sum);
            sum += held;
        }
        let mut handlers = vec![0u32; sum as usize];
        let mut fill = first.clone();
        for (index, handler) in code
            .handlers
            .iter()
            .enumerate()
            .filter(|(_, handler)| handler.catch != Pc::MAX)
        {
            for at in handler.start..handler.end {
                handlers[fill[at as usize] as usize] = index as u32;
                fill[at as usize] += 1;
            }
        }
        Some(Self { first, handlers })
    }

    fn at(&self, at: Pc) -> &[u32] {
        match (self.first.get(at as usize), self.first.get(at as usize + 1)) {
            (Some(&from), Some(&to)) => &self.handlers[from as usize..to as usize],
            _ => &[],
        }
    }
}

/// The walk of one body, what it has found so far.
struct Walk<'a> {
    body: &'a Body<'a>,
    blocks: Blocks,
    entries: Vec<Option<State>>,
    /// Whether everything reaching a block so far came through a handler ([`Chain`]).
    behind_handlers: Vec<bool>,
    pending: Vec<Pc>,
    chain: Chain,
    summary: Summary,
    /// Where each switch leaves from, as the walk last reached it.
    switches: FxHashMap<Pc, (u32, State)>,
}

impl Walk<'_> {
    /// Merges `state` into the way into `to`, queueing `to` where that taught it anything.
    fn merge(&mut self, to: Pc, state: State, behind_handlers: bool) -> Result<(), Refusal> {
        let Some(index) = self.blocks.of_pc(to) else {
            return self.body.refuse(
                Some(to),
                "control goes somewhere that is not the start of a block",
            );
        };
        match &mut self.entries[index] {
            slot @ None => {
                *slot = Some(state);
                self.behind_handlers[index] = behind_handlers;
                self.pending.push(to);
            }
            Some(held) => {
                self.behind_handlers[index] &= behind_handlers;
                if held.depth != state.depth {
                    return self.body.refuse(
                        Some(to),
                        "two ways into an instruction with different stacks",
                    );
                }
                if held.started != state.started {
                    return self.body.refuse(
                        Some(to),
                        "two ways into an instruction, one before a generator's start",
                    );
                }
                let mut changed = if held.scope == state.scope {
                    false
                } else {
                    // Only where nothing but handlers leads, anywhere else there is one chain, and
                    // the second tier compiles the place believing so.
                    if !self.behind_handlers[index] {
                        return self.body.refuse(
                            Some(to),
                            "two ways into an instruction with different scopes open",
                        );
                    }
                    held.scope = self.chain.union(held.scope, state.scope);
                    true
                };
                changed |= join(&mut held.stack, &state.stack);
                changed |= join(&mut held.slots, &state.slots);
                if changed {
                    self.pending.push(to);
                }
            }
        }
        Ok(())
    }
}

impl Body<'_> {
    /// Follows every way through the body, from its entry, each handler and each resume.
    fn flow(&self) -> Result<Summary, Refusal> {
        let code = self.code;
        let len = code.instrs.len();
        let Some(guards) = Guards::of(code, budget(len)) else {
            return self.refuse(None, "a body's handlers guard more than its nesting could");
        };
        let blocks = Blocks::of(code);
        let mut walk = Walk {
            body: self,
            entries: vec![None; blocks.count],
            behind_handlers: vec![false; blocks.count],
            blocks,
            pending: Vec::new(),
            chain: Chain::new(),
            summary: Summary::default(),
            switches: FxHashMap::default(),
        };
        let generator = code.flags.contains(CodeFlags::GENERATOR);
        let entry = State {
            depth: 0,
            scope: 0,
            started: !generator,
            stack: Known::new(),
            slots: Known::new(),
        };
        walk.merge(code.entry, entry, false)?;
        // The scope chains each instruction's rules were last asked about, asked again only as they
        // grow.
        let mut asked = vec![u32::MAX; len];
        let mut work = 0u64;
        let mut uses = Operands::default();
        while let Some(start) = walk.pending.pop() {
            let Some(index) = walk.blocks.of_pc(start) else {
                continue;
            };
            let Some(mut state) = walk.entries[index].clone() else {
                continue;
            };
            let behind_handlers = walk.behind_handlers[index];
            let mut at = start;
            loop {
                work += 1;
                if work > budget(len) {
                    return self.refuse(
                        Some(at),
                        "a body takes more checking than its length allows",
                    );
                }
                let instr = code.instrs[at as usize];
                uses.slots.clear();
                uses.constants.clear();
                let Some(effect) = describe(instr, &mut uses) else {
                    return self.refuse(Some(at), "an instruction the compiler never emits");
                };
                let depth = u64::from(state.depth);
                if depth < effect.reach {
                    return self.refuse(
                        Some(at),
                        "an instruction reaches below the bottom of the stack",
                    );
                }
                let after = depth - effect.pops + effect.pushes;
                if depth + effect.peak > u64::from(code.max_stack)
                    || after > u64::from(code.max_stack)
                {
                    return self.refuse(Some(at), "the stack grows past what the body reserves");
                }
                // The turn of a loop is where the step limit and the heap limit are enforced, and a
                // program may catch what either throws, and so may a switch's jump backwards.
                let backwards = match effect.flow {
                    Flow::Jump(target) | Flow::Branch { target, .. } => target <= at,
                    Flow::Switch(_) => true,
                    Flow::Next | Flow::Leaves | Flow::Suspends => false,
                };
                if asked[at as usize] != state.scope {
                    asked[at as usize] = state.scope;
                    self.placed(at, instr, &state, &mut walk)?;
                    if effect.throws || backwards {
                        self.caught(&state, guards.at(at), &mut walk)?;
                    }
                }
                self.values(at, instr, &effect, &uses, &mut state)?;
                // Only an opened scope can nest deeper, so only there is the depth asked.
                let opened = match instr {
                    Instr::PushScope(index) => {
                        let size = code.scope_names[index as usize].info.names.len() as u32;
                        Some(
                            walk.chain
                                .map(state.scope, |chain, node| chain.child(node, index, size)),
                        )
                    }
                    Instr::PushWith => Some(
                        walk.chain
                            .map(state.scope, |chain, node| chain.child(node, u32::MAX, 0)),
                    ),
                    Instr::PopScope => {
                        state.scope = walk
                            .chain
                            .map(state.scope, |chain, node| chain.links[node as usize].parent);
                        None
                    }
                    _ => None,
                };
                if let Some(opened) = opened {
                    state.scope = opened;
                    if walk
                        .chain
                        .members(state.scope)
                        .iter()
                        .any(|&node| walk.chain.level(node) > DEEPEST)
                    {
                        return self
                            .refuse(Some(at), "scopes nest deeper than any chain of scopes");
                    }
                }
                if instr == Instr::GeneratorStart {
                    state.started = true;
                }
                let next = at + 1;
                let falls = match effect.flow {
                    Flow::Next => true,
                    Flow::Leaves => false,
                    Flow::Jump(target) => {
                        walk.merge(target, state.at_depth(after), behind_handlers)?;
                        false
                    }
                    Flow::Branch { target, taken } => {
                        let Some(taken) = depth.checked_add_signed(i64::from(taken)) else {
                            return self.refuse(
                                Some(at),
                                "an instruction reaches below the bottom of the stack",
                            );
                        };
                        walk.merge(target, state.at_depth(taken), behind_handlers)?;
                        true
                    }
                    Flow::Switch(table) => {
                        walk.switches.insert(at, (table, state.at_depth(after)));
                        true
                    }
                    Flow::Suspends => {
                        if next as usize >= len {
                            return self.refuse(Some(at), "control falls off the end of the body");
                        }
                        walk.merge(next, state.at_depth(after), behind_handlers)?;
                        false
                    }
                };
                if !falls {
                    break;
                }
                if next as usize >= len {
                    return self.refuse(Some(at), "control falls off the end of the body");
                }
                state = state.into_depth(after);
                if walk.blocks.of_pc(next).is_some() {
                    walk.merge(next, state, behind_handlers)?;
                    break;
                }
                at = next;
            }
        }
        self.switched(&walk)?;
        Ok(walk.summary)
    }

    /// A switch table's arms, each a place the walk reached without the table.
    ///
    /// The second tier compiles the comparisons after the switch, so each arm must agree with them.
    fn switched(&self, walk: &Walk<'_>) -> Result<(), Refusal> {
        for (&at, (table, state)) in &walk.switches {
            let table = &self.code.switches[*table as usize];
            for target in table
                .dense
                .iter()
                .copied()
                .chain(table.cases())
                .chain(std::iter::once(table.default))
            {
                let held = walk
                    .blocks
                    .of_pc(target)
                    .and_then(|index| walk.entries[index].as_ref());
                let Some(held) = held else {
                    return self.refuse(Some(at), "a switch arm is somewhere only the switch goes");
                };
                let (mut stack, mut slots) = (held.stack.clone(), held.slots.clone());
                if held.depth != state.depth
                    || held.scope != state.scope
                    || held.started != state.started
                    || join(&mut stack, &state.stack)
                    || join(&mut slots, &state.slots)
                {
                    return self.refuse(Some(at), "a switch arm is entered differently from the comparisons that also go there");
                }
            }
        }
        Ok(())
    }

    /// Where a throw lands for every handler guarding its instruction.
    ///
    /// The frame is cut to the handler's depth with the error on top and scopes closed down to its
    /// own, nothing known of any value.
    fn caught(&self, state: &State, guards: &[u32], walk: &mut Walk<'_>) -> Result<(), Refusal> {
        for &index in guards {
            let handler = self.code.handlers[index as usize];
            let depth = u64::from(handler.stack_depth) + 1;
            if depth > u64::from(self.code.max_stack) {
                return self.refuse(
                    Some(handler.catch),
                    "a handler's stack depth is past what the body reserves",
                );
            }
            let scope = walk.chain.map(state.scope, |chain, node| {
                let level = chain.level(node);
                chain.up(node, level - level.min(handler.scope_depth))
            });
            let caught = State {
                depth: depth as u32,
                scope,
                started: state.started,
                stack: Known::new(),
                slots: Known::new(),
            };
            walk.merge(handler.catch, caught, true)?;
        }
        Ok(())
    }

    /// The rules about where an instruction is, asked once per chain it can find.
    fn placed(
        &self,
        at: Pc,
        instr: Instr,
        state: &State,
        walk: &mut Walk<'_>,
    ) -> Result<(), Refusal> {
        let flags = self.code.flags;
        let generator = flags.contains(CodeFlags::GENERATOR);
        let asynchronous = flags.contains(CodeFlags::ASYNC);
        let resumed = (generator || asynchronous) && !flags.contains(CodeFlags::NEVER_AWAITS);
        let members = walk.chain.members(state.scope);
        let lowest = members
            .iter()
            .map(|&node| walk.chain.level(node))
            .min()
            .unwrap_or(0);
        match instr {
            Instr::GeneratorStart if !generator || state.started => {
                return self.refuse(
                    Some(at),
                    "a generator stops at its start once, before anything else stops it",
                );
            }
            Instr::Yield if !generator || !state.started => {
                return self.refuse(Some(at), "`yield` is in a generator, after its start");
            }
            Instr::YieldResult if !generator || asynchronous || !state.started => {
                return self.refuse(
                    Some(at),
                    "a sync generator's `yield*` is in one, after its start",
                );
            }
            Instr::Await if !resumed || !asynchronous || !state.started => {
                return self.refuse(
                    Some(at),
                    "`await` is in an async body that is resumed, after its start",
                );
            }
            // A resume enters the instruction after with the chain the frame was put away with, and
            // the second tier's entry there counts one.
            Instr::GeneratorStart | Instr::Yield | Instr::YieldResult | Instr::Await
                if members.len() > 1 =>
            {
                return self.refuse(Some(at), "a frame stops with one chain of scopes open");
            }
            Instr::ResumeCheck(_)
            | Instr::ResumeIgnore
            | Instr::DelegateCall(_)
            | Instr::DelegateResult(_)
            | Instr::DelegateResume(_)
                if !resumed =>
            {
                return self.refuse(
                    Some(at),
                    "what a resume sends is read only in a body that is resumed",
                );
            }
            // A generator that returned before its start would leave a generator object whose frame
            // was never put away, and its first `next()` would resume a frame over nothing.
            Instr::Return | Instr::ReturnUndefined | Instr::ReturnLocal(_) if !state.started => {
                return self.refuse(Some(at), "a generator returns only after its start");
            }
            Instr::PopScope | Instr::CopyScope if lowest == 0 => {
                return self.refuse(
                    Some(at),
                    "a scope is closed or copied where the body has none open",
                );
            }
            Instr::CheckGlobalVar(_)
            | Instr::CheckGlobalLexical(_)
            | Instr::DeclareGlobalLexical(_)
            | Instr::CheckGlobalFunction(_)
            | Instr::DeclareGlobalVar(_)
            | Instr::DeclareGlobalFunction(_)
            | Instr::InitReplLexical(_)
                if !self.root =>
            {
                return self.refuse(Some(at), "a script's declarations are in the script");
            }
            _ => {}
        }
        let summary = &mut walk.summary;
        summary.reads_function |= matches!(
            instr,
            Instr::GetCallee | Instr::GetHome | Instr::GetInitializer | Instr::FieldKey(_)
        );
        summary.reads_constructor |= matches!(instr, Instr::BindThis);
        for &node in &members {
            let level = walk.chain.level(node);
            if let Some((depth, size)) = reaches_scope(instr) {
                if depth < level {
                    let scope = walk.chain.up(node, depth);
                    if walk.chain.links[scope as usize].size < size {
                        return self
                            .refuse(Some(at), "a captured variable is past the end of its scope");
                    }
                } else {
                    let out = (depth - level) as usize;
                    if summary.needs.len() <= out {
                        summary.needs.resize(out + 1, 0);
                    }
                    summary.needs[out] = summary.needs[out].max(size);
                }
            }
            if let Instr::Closure(index) = instr
                && let Some(Constant::Function(id)) = self.code.constants.get(index as usize)
                && let Some(&body) = self.index.get(&id.raw())
            {
                summary.closures.push((body, walk.chain.sizes(node)));
            }
        }
        Ok(())
    }

    /// What the stack and frame slots hold after an instruction, and its operands' rules.
    fn values(
        &self,
        at: Pc,
        instr: Instr,
        effect: &Effect,
        uses: &Operands,
        state: &mut State,
    ) -> Result<(), Refusal> {
        let depth = state.depth;
        let position = |from_top: u32| depth - from_top;
        // A fresh literal may be moved, filled by its instruction and dropped, anything else sees
        // it.
        let filled = fills(instr).map(position);
        if !moves(instr) {
            let bottom = depth - effect.reach as u32;
            let seen: SmallVec<[Pc; 2]> = state
                .stack
                .iter()
                .filter(|&&(held, _)| held >= bottom && Some(held) != filled)
                .filter_map(|&(_, kind)| {
                    if let Kind::Fresh(made) = kind {
                        Some(made)
                    } else {
                        None
                    }
                })
                .collect();
            for made in seen {
                escape(state, made);
            }
        }
        for &(first, count, how) in &uses.slots {
            if matches!(how, Slot::Read | Slot::Update) {
                let seen: SmallVec<[Pc; 2]> = state
                    .slots
                    .iter()
                    .filter(|&&(slot, _)| slot >= first && slot - first < count)
                    .filter_map(|&(_, kind)| {
                        if let Kind::Fresh(made) = kind {
                            Some(made)
                        } else {
                            None
                        }
                    })
                    .collect();
                for made in seen {
                    escape(state, made);
                }
            }
        }

        // What its operands have to be.
        if let Some(held) = filled {
            let Some(Kind::Fresh(made)) = get(&state.stack, held) else {
                return self.refuse(
                    Some(at),
                    "a literal is filled only while it is the unseen one its instruction made",
                );
            };
            let fits = match (instr, self.code.instrs[made as usize]) {
                // The site is the literal's own, whose line the handler reads by it.
                (Instr::InitProp { slot, site }, Instr::NewObjectConst(index)) => {
                    site == index
                        && matches!(self.code.constants.get(index as usize), Some(Constant::Object { keys }) if (slot as usize) < keys.len())
                }
                (
                    Instr::AppendElem | Instr::AppendSpread | Instr::AppendValues(_),
                    Instr::NewArray(_) | Instr::NewArrayConst(_),
                ) => true,
                _ => false,
            };
            if !fits {
                return self.refuse(
                    Some(at),
                    "a literal is filled only with what its layout has room for",
                );
            }
        }
        if let Some(from_top) = wants_object(instr)
            && get(&state.stack, position(from_top)).is_none()
        {
            return self.refuse(
                Some(at),
                "an operand the instruction reads as an object is not known to be one",
            );
        }

        // The frame slots it writes, before the stack moves, a store takes what is on top.
        for &(first, count, how) in &uses.slots {
            match how {
                Slot::Store => {
                    let kind = get(&state.stack, depth - 1);
                    set(&mut state.slots, first, kind);
                }
                Slot::Write | Slot::Update => state
                    .slots
                    .retain(|&(slot, _)| slot < first || slot - first >= count),
                Slot::Copy | Slot::Read => {}
            }
        }

        // The stack.
        match instr {
            Instr::Dup | Instr::DupSecond | Instr::Peek(_) => {
                let from = match instr {
                    Instr::DupSecond => 2,
                    Instr::Peek(n) => n + 1,
                    _ => 1,
                };
                let kind = get(&state.stack, position(from));
                set(&mut state.stack, depth, kind);
            }
            Instr::Swap => {
                let (a, b) = (get(&state.stack, depth - 2), get(&state.stack, depth - 1));
                set(&mut state.stack, depth - 2, b);
                set(&mut state.stack, depth - 1, a);
            }
            Instr::Rot3Down => {
                let (a, b, c) = (
                    get(&state.stack, depth - 3),
                    get(&state.stack, depth - 2),
                    get(&state.stack, depth - 1),
                );
                set(&mut state.stack, depth - 3, b);
                set(&mut state.stack, depth - 2, c);
                set(&mut state.stack, depth - 1, a);
            }
            _ => {
                let kept = depth - effect.pops as u32;
                state.stack.retain(|&(held, _)| held < kept);
                let made: SmallVec<[Option<Kind>; 3]> = match instr {
                    Instr::NewObject => smallvec::smallvec![Some(Kind::Object)],
                    Instr::MakeClassPair => {
                        smallvec::smallvec![Some(Kind::Object), Some(Kind::Object)]
                    }
                    Instr::NewObjectConst(_) | Instr::NewArray(_) | Instr::NewArrayConst(_) => {
                        // The literal this instruction made last time round is not the one it
                        // makes now.
                        escape(state, at);
                        smallvec::smallvec![Some(Kind::Fresh(at))]
                    }
                    // What a slot holds, pushed as it is, among whatever else the instruction
                    // pushes.
                    Instr::GetLocal(slot) | Instr::GetLocalChecked(slot) => {
                        smallvec::smallvec![get(&state.slots, slot)]
                    }
                    Instr::GetLocalForCall(slot) => {
                        smallvec::smallvec![get(&state.slots, slot), None]
                    }
                    Instr::IntLocal { local, .. } | Instr::IntLocalChecked { local, .. } => {
                        smallvec::smallvec![None, get(&state.slots, u32::from(local))]
                    }
                    Instr::GetVarForCallLocal { local, .. }
                    | Instr::GetVarForCallLocalChecked { local, .. } => {
                        smallvec::smallvec![None, None, get(&state.slots, u32::from(local))]
                    }
                    _ => SmallVec::new(),
                };
                for (offset, kind) in made.into_iter().enumerate() {
                    set(&mut state.stack, kept + offset as u32, kind);
                }
            }
        }
        Ok(())
    }
}

/// The rules that need more than one body, reachability, scope chains and missing functions.
fn across(
    bodies: &[&Code],
    summaries: &[Summary],
    root: Root<'_>,
) -> Result<Vec<Enclosing>, Refusal> {
    let count = bodies.len();
    // Every maker before what it makes, and no body makes itself.
    let mut waiting = vec![0usize; count];
    let mut reached = vec![false; count];
    reached[0] = true;
    let mut queue = vec![0usize];
    while let Some(body) = queue.pop() {
        for &(inner, _) in &summaries[body].closures {
            waiting[inner] += 1;
            if !reached[inner] {
                reached[inner] = true;
                queue.push(inner);
            }
        }
    }
    let mut ready = vec![0usize];
    let mut order = Vec::with_capacity(count);
    while let Some(body) = ready.pop() {
        order.push(body);
        for &(inner, _) in &summaries[body].closures {
            waiting[inner] -= 1;
            if waiting[inner] == 0 {
                ready.push(inner);
            }
        }
    }
    if let Some(body) = (0..count).find(|&body| reached[body] && waiting[body] != 0) {
        return Err(Refusal {
            body,
            at: None,
            why: "a body makes a closure of itself",
        });
    }
    let mut makers: Vec<Vec<(usize, &[u32])>> = vec![Vec::new(); count];
    for &body in &order {
        for (inner, sizes) in &summaries[body].closures {
            makers[*inner].push((body, sizes));
        }
    }
    // The chain of scopes each body is closed over, as the shortest and smallest of the chains at
    // every place it is made, a lower bound on the one any closure of it will meet.
    let mut outer: Vec<Vec<u32>> = vec![Vec::new(); count];
    // Whether its frame can be without a function, the script's own, and an arrow, which reads its
    // function through the one it was made in.
    let mut functionless = vec![false; count];
    match root {
        Root::Script => functionless[0] = true,
        Root::Function(chain) => {
            functionless[0] = chain.functionless;
            if !bodies[0].flags.contains(CodeFlags::INDEPENDENT_SCOPE) {
                outer[0] = chain.outer.to_vec();
            }
        }
    }
    for &body in &order {
        let code = bodies[body];
        if body != 0 {
            let mut chain: Option<Vec<u32>> = None;
            for &(maker, sizes) in &makers[body] {
                let mut here = sizes.to_vec();
                here.extend_from_slice(&outer[maker]);
                here.truncate(DEEPEST as usize);
                chain = Some(match chain {
                    None => here,
                    Some(held) => held.iter().zip(&here).map(|(&a, &b)| a.min(b)).collect(),
                });
                functionless[body] |= code.flags.contains(CodeFlags::ARROW) && functionless[maker];
            }
            if !code.flags.contains(CodeFlags::INDEPENDENT_SCOPE) {
                outer[body] = chain.unwrap_or_default();
            }
        }
        let summary = &summaries[body];
        if summary.needs.len() > outer[body].len()
            || summary
                .needs
                .iter()
                .zip(&outer[body])
                .any(|(&need, &has)| need > has)
        {
            return Err(Refusal {
                body,
                at: None,
                why: "a captured variable is outside the chain of scopes the body is closed over",
            });
        }
        if body == 0 && matches!(root, Root::Script) && summary.reads_function {
            return Err(Refusal {
                body,
                at: None,
                why: "the script's body reads the running function, which it has none of",
            });
        }
        if functionless[body] && summary.reads_constructor {
            return Err(Refusal {
                body,
                at: None,
                why: "a constructor's `this` is bound where there is no constructor",
            });
        }
    }
    Ok(outer
        .into_iter()
        .zip(functionless)
        .map(|(outer, functionless)| Enclosing {
            outer: outer.into(),
            functionless,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytecode::{Handler, ScopeShape, SwitchTable};
    use crate::heap::string::StringId;
    use crate::jit::decode::{Micro, Suspend, decode};
    use Instr as I;

    /// Programs that between them make the compiler write most of what it can.
    const SNIPPETS: &[&str] = &[
        "let a = 1, b = 2; function f(x, y) { let s = 0; for (let i = 0; i < x; i++) s += i * y; return s; } f(a, b);",
        "const o = { a: 1, b: [1, 2, ...[3]], ['c' + 1]: 2, get d() { return 1 }, set d(v) {}, __proto__: null, ...{ e: 1 }, m() { return super.x } };\
         const [p, , q = 3, ...r] = [1, 2]; const { a: s, ...t } = o; ({ a: o.z } = o);",
        "class A { #x = 1; static y = 2; static { this.z = 3 } ['k' + 1] = 4; z = this.#x; get w() { return this.#x } static m() {}\
           #p() {} q() { return #x in this ? this.#p() : 0 } } class B extends A { constructor() { super(); super.q(); } }\
         class C extends B {} new C(); (class { static #s = 1 });",
        "function* g(a = 1) { const x = yield a; yield* [x]; try { yield 2 } finally { return 3 } }\
         async function h() { for await (const x of [1]) { await x; } try { await 1 } catch { } }\
         async function* k() { yield 1; yield* g(); for await (const y of k()) {} } [...g()]; h(); k().next(); (async () => 1)();",
        "function f(xs) { for (const x of xs) { try { if (x) break; } catch (e) { continue; } finally { xs.length; } } } f([1]);",
        "async function f(xs) { for (await using x of xs) {} { using y = null; } for (using z of []) {} } f([]);",
        "function f(o) { for (const k in o) { o.x += 1; try { throw 0 } catch (e) {} } for (const v of [1]) { o[v] *= 2; try {} catch (e) {} } } f({});",
        "function f(xs, ys) { outer: for (const x of xs) { let y = x; g(() => y); for (const z of ys) { if (z) continue outer; if (z) break outer; } } } function g() {} f([1], [2]);",
        "function f(n) { switch (n) { case 1: return 1; case 2: case 3: return 2; default: return 0; } }\
         function g(s) { let r; switch (s) { case 'a': r = 1; break; case 1e9: r = 2; break; case -1: { let q = 3; r = () => q } } return r; } f(1); g('a');",
        "function f(o) { with (o) { x = y + 1; delete z; typeof w; } return eval('o.x') + eval('var v = 1; v'); } f({ x: 1, y: 2 });",
        "const t = (s, ...v) => s.raw.join() + v; t`a${1}b${2}`; `x${1}y${{}}`;",
        "function f(a) { a?.b?.(); a?.[0]; a ??= {}; a.c ||= 1; a.d &&= 2; a.e ??= 3;\
           return Math.max(...[1, 2], ...arguments) + (new.target ? 1 : 0) + arguments.length; } f(null); new f({});",
        "const r = /a(b)?/g; const b = 10n ** 20n; r.exec('ab'); b + 1n; -b; b << 2n; typeof b; void 0; !1; ~2;",
        "var g1 = 1; g1++; g1 += 2; let l1 = 3; l1--; function h(x) { x++; return x-- + ++x; } h(1); if (!('q' in this)) {}",
        "function f() { try { return 1 } finally { g() } } function g() { throw new Error() } try { f() } catch ({ message }) {}",
    ];

    /// Every body a source compiles to, the root first.
    fn compiled(engine: &mut crate::Engine, source: &str) -> Vec<std::rc::Rc<Code>> {
        let (root, _) = engine
            .compile_to_cache(source.as_bytes())
            .expect("it compiles");
        let mut out = Vec::new();
        let mut seen = FxHashSet::default();
        let mut queue = vec![root];
        while let Some(id) = queue.pop() {
            if !seen.insert(id.raw()) {
                continue;
            }
            let code = std::rc::Rc::clone(engine.codes.get(id));
            queue.extend(code.constants.iter().filter_map(|constant| match constant {
                Constant::Function(inner) => Some(*inner),
                _ => None,
            }));
            out.push(code);
        }
        out
    }

    #[test]
    fn everything_the_compiler_writes_is_taken() {
        for source in SNIPPETS {
            let (_, cache) = crate::Engine::new()
                .compile_to_cache(source.as_bytes())
                .expect("it compiles");
            let read = crate::Engine::new()
                .read_cache(source.as_bytes(), &cache, None)
                .map(|_| ());
            assert_eq!(read, Ok(()), "{source}");
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri has no file system to ask")]
    fn every_instruction_moves_the_stack_as_the_second_tier_reads_it() {
        let mut engine = crate::Engine::new();
        let mut checked = 0;
        // The sample programs too.
        let beside = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/programs");
        let mut sources: Vec<String> = SNIPPETS.iter().map(|&source| source.to_string()).collect();
        if let Ok(entries) = std::fs::read_dir(beside) {
            sources.extend(
                entries
                    .flatten()
                    .filter_map(|entry| std::fs::read_to_string(entry.path()).ok()),
            );
        }
        for source in &sources {
            for code in compiled(&mut engine, source) {
                for &instr in &code.instrs {
                    let micros = decode(instr);
                    // What the second tier takes whole it does not model, and refuses.
                    if micros
                        .iter()
                        .any(|micro| matches!(micro, Micro::Generic { .. }))
                    {
                        continue;
                    }
                    let effect =
                        describe(instr, &mut Operands::default()).expect("the compiler emitted it");
                    let (mut height, mut peak, mut reach) = (0i64, 0i64, 0i64);
                    let mut jump = None;
                    for &micro in &micros {
                        let (pops, pushes) = micro.effect();
                        reach = reach.max(i64::from(pops) - height);
                        if let Some(target) = micro.target() {
                            jump = Some((target, height + i64::from(micro.taken_delta())));
                        }
                        height += i64::from(pushes) - i64::from(pops);
                        peak = peak.max(height);
                    }
                    let net = effect.pushes as i64 - effect.pops as i64;
                    assert!(
                        effect.reach as i64 >= reach,
                        "{instr:?} reaches {reach} below the top"
                    );
                    assert!(
                        effect.peak as i64 >= peak,
                        "{instr:?} reaches {peak} above it"
                    );
                    match (effect.flow, micros.last()) {
                        (Flow::Leaves, last) => {
                            assert!(last.is_some_and(|micro| micro.ends()), "{instr:?} leaves");
                        }
                        (Flow::Suspends, Some(&Micro::Suspend { kind })) => {
                            assert_eq!(net, height + i64::from(Suspend::sends(kind)), "{instr:?}");
                        }
                        (Flow::Suspends, _) => panic!("{instr:?} stops the frame"),
                        (flow, _) => assert_eq!(net, height, "{instr:?} along {flow:?}"),
                    }
                    match effect.flow {
                        Flow::Branch { target, taken } => {
                            assert_eq!(jump, Some((target, i64::from(taken))), "{instr:?}");
                        }
                        Flow::Jump(target) => {
                            assert_eq!(jump.map(|(to, _)| to), Some(target), "{instr:?}");
                        }
                        _ => assert_eq!(jump, None, "{instr:?}"),
                    }
                    // And the jumps the compiler's own passes rewrite are the ones this follows.
                    let follows = match effect.flow {
                        Flow::Jump(target) | Flow::Branch { target, .. } => Some(target),
                        _ => None,
                    };
                    let rewritten =
                        crate::compile::fuse::target_of(instr).filter(|&target| target != Pc::MAX);
                    assert_eq!(follows, rewritten, "{instr:?}");
                    checked += 1;
                }
            }
        }
        assert!(checked > 2000, "only {checked} instructions were compared");
    }

    // Bodies no compiler writes, one rule at a time

    #[test]
    fn cached_handler_fragments_cannot_change_a_logical_handlers_meaning() {
        let mut code = body(&[I::PushInt(1), I::Throw, I::Return, I::Return], 0, 8);
        let handler = Handler {
            start: 0,
            end: 2,
            catch: 2,
            priority: 7,
            stack_depth: 0,
            scope_depth: 0,
        };
        code.handlers.push(handler);
        code.handlers.push(Handler {
            catch: 3,
            ..handler
        });
        assert_eq!(
            check(&[code]),
            Err("a handler priority identifies one landing and frame state")
        );
    }

    /// A script's body of `instrs`, with `locals` slots and room for `max_stack` values.
    fn body(instrs: &[Instr], locals: u32, max_stack: u32) -> Code {
        let mut code = Code::new(StringId::NONE, StringId::NONE);
        code.instrs = instrs.to_vec();
        code.spans = crate::bytecode::Spans::Wide(vec![0; instrs.len()]);
        code.locals = locals;
        code.max_stack = max_stack;
        code.flags = CodeFlags::SCRIPT;
        code
    }

    /// The same body with a pool.
    fn with_pool(mut code: Code, constants: Vec<Constant>) -> Code {
        code.constants = constants;
        code
    }

    /// A nested body, an ordinary function's.
    fn function(instrs: &[Instr], locals: u32, max_stack: u32) -> Code {
        let mut code = body(instrs, locals, max_stack);
        code.flags = CodeFlags::STRICT;
        code
    }

    fn id(body: u32) -> CodeId {
        CodeId::from_raw(1000 + body)
    }

    /// Which rule, if any, a program of these bodies breaks.
    fn check(bodies: &[Code]) -> Result<(), &'static str> {
        let refs: Vec<&Code> = bodies.iter().collect();
        let ids: Vec<CodeId> = (0..bodies.len() as u32).map(id).collect();
        verify(&Program {
            bodies: &refs,
            ids: &ids,
            source_bytes: 1 << 16,
        })
        .map(drop)
        .map_err(|refusal| refusal.why)
    }

    fn name() -> Constant {
        Constant::String(StringId::from_raw(7))
    }

    fn scope(names: usize) -> ScopeShape {
        let names = (0..names as u32).map(StringId::from_raw).collect();
        ScopeShape {
            info: std::rc::Rc::new(crate::heap::scope::ScopeInfo::of_parts(
                names,
                Vec::new(),
                Vec::new(),
                crate::host::ScopeKind::Block,
                StringId::NONE,
            )),
            variable_environment: false,
        }
    }

    #[test]
    fn a_body_like_the_compilers_is_taken() {
        let program = body(
            &[
                I::PushInt(1),
                I::SetLocal(0),
                I::GetLocal(0),
                I::Return,
                I::ReturnUndefined,
            ],
            1,
            8,
        );
        assert_eq!(check(&[program]), Ok(()));
    }

    #[test]
    fn what_only_a_built_in_an_eval_a_module_or_a_console_compiles_to_is_refused_in_a_script() {
        // A cache holds a script, and a script never compiles to these, though the bodies that do
        // still have their stack depths followed.
        let pushing = [
            I::PushIntrinsic(0),
            I::GetImplicit(0),
            I::GetImport { depth: 0, index: 0 },
            I::ImportMeta,
        ];
        let popping = [
            I::DeclareEvalFunction(0),
            I::SetEvalVar(0),
            I::InitReplLexical(0),
        ];
        let made = pushing
            .iter()
            .map(|&instr| body(&[instr, I::Return], 0, 8))
            .chain(
                popping
                    .iter()
                    .map(|&instr| body(&[I::PushUndefined, instr, I::ReturnUndefined], 0, 8)),
            )
            .chain(std::iter::once(body(
                &[I::DeclareEvalVar(0), I::ReturnUndefined],
                0,
                8,
            )));
        for code in made {
            let code = with_pool(code, vec![name()]);
            assert_eq!(
                check(std::slice::from_ref(&code)),
                Err(
                    "an instruction only a built-in, an eval, a module or a console is compiled to"
                ),
                "{:?}",
                code.instrs
            );
            assert!(depths(&code).is_some(), "{:?} followed", code.instrs);
        }
    }

    #[test]
    fn every_instruction_naming_a_slot_scopes_out_is_bounded_by_its_scope() {
        // `captured` ends in a catch-all, so a variant with a `depth` that it does not list would
        // read a scope slot the verifier never bounds.
        let source = include_str!("instr.rs");
        let start = source.find("pub(crate) enum Instr {").expect("the enum");
        let mut named = Vec::new();
        let (mut nesting, mut variant) = (0_i32, "");
        for line in source[start..].lines().skip(1) {
            let text = line.trim();
            if nesting == 0 {
                if text.starts_with('}') {
                    break;
                }
                if let Some(first) = text.split(|c: char| !c.is_alphanumeric()).next()
                    && first.starts_with(|c: char| c.is_ascii_uppercase())
                {
                    variant = first;
                }
            }
            if nesting > 0 && text.starts_with("depth:") && named.last() != Some(&variant) {
                named.push(variant);
            }
            nesting += line.matches('{').count() as i32 - line.matches('}').count() as i32;
        }
        assert!(named.len() >= 13, "{named:?}");
        let this = include_str!("verify.rs");
        let listed = &this[this.find("fn captured(").expect("the function")..];
        let listed = &listed[..listed.find("\n}\n").expect("its end")];
        for variant in named {
            assert!(
                listed.contains(&format!("Instr::{variant} ")),
                "{variant} names a slot scopes out and `captured` does not list it"
            );
        }
    }

    #[test]
    fn operands_out_of_range_are_refused() {
        assert_eq!(
            check(&[body(&[I::GetLocal(1), I::Return], 1, 8)]),
            Err("a frame slot is past the body's slots")
        );
        assert_eq!(
            check(&[body(
                &[I::ClearLocals { from: 1, count: 2 }, I::ReturnUndefined],
                2,
                8
            )]),
            Err("a frame slot is past the body's slots")
        );
        assert_eq!(
            check(&[body(&[I::Jump(9), I::ReturnUndefined], 0, 8)]),
            Err("a branch lands outside the body")
        );
        assert_eq!(
            check(&[body(&[I::PushConst(0), I::Return], 0, 8)]),
            Err("a constant is past the pool")
        );
        assert_eq!(
            check(&[with_pool(
                body(&[I::GetGlobal(0), I::Return], 0, 8),
                vec![Constant::Number(1.0)]
            )]),
            Err("a constant is not the kind of value the instruction reads it as")
        );
        assert_eq!(
            check(&[with_pool(
                body(&[I::AddLocalNumber { a: 0, number: 0 }, I::Return], 1, 8),
                vec![name()]
            )]),
            Err("a constant is not the kind of value the instruction reads it as")
        );
        assert_eq!(
            check(&[body(&[I::PushScope(0), I::ReturnUndefined], 0, 8)]),
            Err("a scope is opened over a description the body does not have")
        );
        assert_eq!(
            check(&[body(&[I::PushInt(1), I::Switch(0), I::Return], 0, 8)]),
            Err("a switch names a table the body does not have")
        );
        assert_eq!(
            check(&[body(&[I::TryStart(0), I::ReturnUndefined], 0, 8)]),
            Err("an instruction the compiler never emits")
        );
        assert_eq!(
            check(&[body(&[I::NewArray(u32::MAX), I::Return], 0, 8)]),
            Err("an array literal is no longer than its source")
        );
    }

    #[test]
    fn the_tables_have_to_agree_with_the_stream() {
        let mut short = body(&[I::ReturnUndefined], 0, 8);
        short.spans.building().clear();
        assert_eq!(check(&[short]), Err("a body has one span per instruction"));
        let mut entry = body(&[I::ReturnUndefined], 0, 8);
        entry.entry = 3;
        assert_eq!(
            check(&[entry]),
            Err("the entry and the prologue's boundaries are inside the body")
        );
        let mut table = body(&[I::PushInt(1), I::Switch(0), I::Return], 0, 8);
        table.switches.push(SwitchTable {
            default: 9,
            base: 0,
            dense: Box::new([]),
            sparse: Box::new([]),
            bindings: Box::new([]),
        });
        assert_eq!(
            check(&[table]),
            Err("every arm of a switch table is inside the body")
        );
        let mut handler = body(&[I::ReturnUndefined], 0, 8);
        handler.handlers.push(Handler {
            start: 0,
            end: 1,
            catch: 5,
            priority: 0,
            stack_depth: 0,
            scope_depth: 0,
        });
        assert_eq!(check(&[handler]), Err("a handler lands inside the body"));
        let mut huge = body(&[I::ReturnUndefined], 0, 70_000);
        assert_eq!(
            check(&[huge]),
            Err("a body's operand stack fits the call path's sixteen bits")
        );
        huge = body(&[I::ReturnUndefined], u32::MAX, 8);
        assert_eq!(
            check(&[huge]),
            Err("a body has no more frame slots than its program could name")
        );
    }

    #[test]
    fn a_stop_keeps_the_stack_as_deep_as_it_is_there() {
        let code = body(
            &[
                I::PushInt(1),
                I::PushInt(2),
                I::Await,
                I::Pop,
                I::PushInt(3),
                I::PushInt(4),
                I::PushInt(5),
                I::Pop,
                I::Pop,
                I::Pop,
                I::Return,
            ],
            0,
            8,
        );
        assert_eq!(suspend_stack(&code), 2);
        assert_eq!(
            suspend_stack(&body(&[I::PushInt(1), I::Return], 0, 8)),
            0,
            "no stop, nothing kept"
        );
    }

    #[test]
    fn the_stack_is_one_depth_inside_its_room() {
        assert_eq!(
            check(&[body(&[I::Pop, I::ReturnUndefined], 0, 8)]),
            Err("an instruction reaches below the bottom of the stack")
        );
        assert_eq!(
            check(&[body(
                &[I::PushUndefined, I::PushUndefined, I::Call(3), I::Return],
                0,
                8
            )]),
            Err("an instruction reaches below the bottom of the stack")
        );
        assert_eq!(
            check(&[body(
                &[I::PushInt(1), I::PushInt(2), I::Pop, I::Return],
                0,
                1
            )]),
            Err("the stack grows past what the body reserves")
        );
        // A loop that leaves one more value every time round.
        assert_eq!(
            check(&[body(&[I::PushInt(1), I::Jump(0)], 0, 8)]),
            Err("two ways into an instruction with different stacks")
        );
        assert_eq!(
            check(&[body(&[I::PushInt(1), I::Pop], 0, 8)]),
            Err("control falls off the end of the body")
        );
        // A catch lands on the handler's depth and the error, whatever the throw found.
        let mut deep = body(&[I::GetGlobal(0), I::Return, I::Return], 0, 8);
        deep.handlers.push(Handler {
            start: 0,
            end: 1,
            catch: 2,
            priority: 0,
            stack_depth: 8,
            scope_depth: 0,
        });
        assert_eq!(
            check(&[with_pool(deep, vec![name()])]),
            Err("a handler's stack depth is past what the body reserves")
        );
    }

    #[test]
    fn a_literal_is_filled_only_while_nothing_else_has_seen_it() {
        let layout = || Constant::Object {
            keys: Box::new([StringId::from_raw(3)]),
        };
        let fill = |instrs: &[Instr]| with_pool(body(instrs, 1, 8), vec![layout(), name()]);
        assert_eq!(
            check(&[fill(&[
                I::NewObjectConst(0),
                I::PushInt(1),
                I::InitProp { slot: 0, site: 0 },
                I::Return
            ])]),
            Ok(())
        );
        // Moved, copied and put in a slot is still unseen. Read through, it is not.
        assert_eq!(
            check(&[fill(&[
                I::NewObjectConst(0),
                I::Dup,
                I::SetLocal(0),
                I::PushInt(1),
                I::InitProp { slot: 0, site: 0 },
                I::Return
            ])]),
            Ok(())
        );
        assert_eq!(
            check(&[fill(&[
                I::NewObjectConst(0),
                I::Dup,
                I::GetProp(1),
                I::Pop,
                I::PushInt(1),
                I::InitProp { slot: 0, site: 0 },
                I::Return
            ])]),
            Err("a literal is filled only while it is the unseen one its instruction made")
        );
        assert_eq!(
            check(&[fill(&[
                I::NewObjectConst(0),
                I::SetLocal(0),
                I::GetLocalProp { local: 0, prop: 1 },
                I::Pop,
                I::GetLocal(0),
                I::PushInt(1),
                I::InitProp { slot: 0, site: 0 },
                I::Return
            ])]),
            Err("a literal is filled only while it is the unseen one its instruction made")
        );
        assert_eq!(
            check(&[fill(&[
                I::NewObjectConst(0),
                I::PushInt(1),
                I::InitProp { slot: 1, site: 0 },
                I::Return
            ])]),
            Err("a literal is filled only with what its layout has room for")
        );
        // The site it names is its literal's, whose line the handler reads.
        assert_eq!(
            check(&[fill(&[
                I::NewObjectConst(0),
                I::PushInt(1),
                I::InitProp { slot: 0, site: 1 },
                I::Return
            ])]),
            Err("a literal is filled only with what its layout has room for")
        );
        assert_eq!(
            check(&[fill(&[
                I::NewObject,
                I::PushInt(1),
                I::InitProp { slot: 0, site: 0 },
                I::Return
            ])]),
            Err("a literal is filled only while it is the unseen one its instruction made")
        );
        // An array grows in place only while it is the one its literal made.
        assert_eq!(
            check(&[fill(&[
                I::NewArray(1),
                I::SetLocal(0),
                I::GetLocal(0),
                I::PushInt(1),
                I::AppendElem,
                I::Return
            ])]),
            Ok(())
        );
        assert_eq!(
            check(&[fill(&[
                I::NewArray(1),
                I::Dup,
                I::Dup,
                I::Call(0),
                I::Pop,
                I::PushInt(1),
                I::AppendElem,
                I::Return
            ])]),
            Err("a literal is filled only while it is the unseen one its instruction made")
        );
        assert_eq!(
            check(&[fill(&[
                I::GetLocal(0),
                I::PushInt(1),
                I::AppendElem,
                I::Return
            ])]),
            Err("a literal is filled only while it is the unseen one its instruction made")
        );
        // The object a literal's accessor or a class's method goes on is an object.
        assert_eq!(
            check(&[fill(&[
                I::PushInt(1),
                I::PushUndefined,
                I::DefineGetter(1),
                I::Return
            ])]),
            Err("an operand the instruction reads as an object is not known to be one")
        );
        assert_eq!(
            check(&[fill(&[
                I::NewObject,
                I::PushUndefined,
                I::DefineGetter(1),
                I::Return
            ])]),
            Ok(())
        );
    }

    #[test]
    fn a_captured_variable_is_inside_the_chain_it_meets() {
        let open = |instrs: &[Instr], names: usize| {
            let mut code = body(instrs, 0, 8);
            code.scope_names.push(scope(names));
            code
        };
        let read = [
            I::PushScope(0),
            I::GetVar { depth: 0, index: 1 },
            I::PopScope,
            I::Return,
        ];
        assert_eq!(check(&[open(&read, 2)]), Ok(()));
        assert_eq!(
            check(&[open(&read, 1)]),
            Err("a captured variable is past the end of its scope")
        );
        assert_eq!(
            check(&[open(&[I::GetVar { depth: 0, index: 0 }, I::Return], 1)]),
            Err("a captured variable is outside the chain of scopes the body is closed over")
        );
        assert_eq!(
            check(&[open(&[I::PopScope, I::ReturnUndefined], 1)]),
            Err("a scope is closed or copied where the body has none open")
        );
        assert_eq!(
            check(&[open(&[I::PushScope(0), I::Jump(0)], 1)]),
            Err("two ways into an instruction with different scopes open")
        );
        // A nested body reads through the scopes open where it is made, and no further.
        let maker = |instrs: &[Instr]| with_pool(open(instrs, 2), vec![Constant::Function(id(1))]);
        let inner = function(&[I::GetVar { depth: 0, index: 1 }, I::Return], 0, 8);
        assert_eq!(
            check(&[
                maker(&[I::PushScope(0), I::Closure(0), I::PopScope, I::Return]),
                function(&inner.instrs, 0, 8)
            ]),
            Ok(())
        );
        assert_eq!(
            check(&[
                maker(&[I::Closure(0), I::Return]),
                function(&inner.instrs, 0, 8)
            ]),
            Err("a captured variable is outside the chain of scopes the body is closed over")
        );
        let mut independent = function(&inner.instrs, 0, 8);
        independent.flags.insert(CodeFlags::INDEPENDENT_SCOPE);
        assert_eq!(
            check(&[
                maker(&[I::PushScope(0), I::Closure(0), I::PopScope, I::Return]),
                independent
            ]),
            Err("a captured variable is outside the chain of scopes the body is closed over")
        );
    }

    #[test]
    fn a_handler_may_be_entered_with_two_chains_where_its_code_does_not_look() {
        let program = |landing: &[Instr]| {
            let mut instrs = vec![
                I::PushScope(0),
                I::GetGlobal(0),
                I::Pop,
                I::PopScope,
                I::GetGlobal(0),
                I::Pop,
                I::ReturnUndefined,
            ];
            instrs.extend_from_slice(landing);
            let mut code = with_pool(body(&instrs, 0, 8), vec![name()]);
            code.scope_names.push(scope(1));
            code.handlers.push(Handler {
                start: 1,
                end: 6,
                catch: 7,
                priority: 0,
                stack_depth: 0,
                scope_depth: 1,
            });
            code
        };
        assert_eq!(check(&[program(&[I::Throw])]), Ok(()));
        assert_eq!(
            check(&[program(&[
                I::Pop,
                I::GetVar { depth: 0, index: 0 },
                I::Return
            ])]),
            Err("a captured variable is outside the chain of scopes the body is closed over")
        );
        assert_eq!(
            check(&[program(&[I::Pop, I::Jump(6)])]),
            Err("two ways into an instruction with different scopes open")
        );
    }

    #[test]
    fn a_switch_arm_is_also_where_the_comparisons_go() {
        let mut only = body(
            &[
                I::PushInt(1),
                I::Switch(0),
                I::Pop,
                I::ReturnUndefined,
                I::Pop,
                I::ReturnUndefined,
            ],
            0,
            8,
        );
        only.switches.push(SwitchTable {
            default: 2,
            base: 1,
            dense: Box::new([4]),
            sparse: Box::new([]),
            bindings: Box::new([]),
        });
        assert_eq!(
            check(&[only]),
            Err("a switch arm is somewhere only the switch goes")
        );
        let mut chained = body(
            &[
                I::PushInt(1),
                I::Switch(0),
                I::Dup,
                I::PushInt(1),
                I::JumpIfStrictEq(7),
                I::Pop,
                I::ReturnUndefined,
                I::Pop,
                I::ReturnUndefined,
            ],
            0,
            8,
        );
        chained.switches.push(SwitchTable {
            default: 5,
            base: 1,
            dense: Box::new([7]),
            sparse: Box::new([]),
            bindings: Box::new([]),
        });
        assert_eq!(check(&[chained]), Ok(()));
    }

    #[test]
    fn suspensions_are_where_a_resume_can_find_them() {
        let with = |flags: CodeFlags, instrs: &[Instr]| {
            let root = with_pool(
                body(&[I::Closure(0), I::Return], 0, 8),
                vec![Constant::Function(id(1))],
            );
            let mut inner = function(instrs, 0, 8);
            inner.flags = inner.flags.union(flags);
            [root, inner]
        };
        let generator = CodeFlags::GENERATOR;
        assert_eq!(
            check(&with(
                generator,
                &[I::GeneratorStart, I::PushInt(1), I::Yield, I::Return]
            )),
            Ok(())
        );
        assert_eq!(
            check(&with(generator, &[I::ReturnUndefined])),
            Err("a generator returns only after its start")
        );
        assert_eq!(
            check(&with(generator, &[I::PushInt(1), I::Yield, I::Return])),
            Err("`yield` is in a generator, after its start")
        );
        assert_eq!(
            check(&with(
                CodeFlags::empty(),
                &[I::PushInt(1), I::Yield, I::Return]
            )),
            Err("`yield` is in a generator, after its start")
        );
        assert_eq!(
            check(&with(
                CodeFlags::ASYNC.union(CodeFlags::NEVER_AWAITS),
                &[I::PushInt(1), I::Await, I::Return]
            )),
            Err("only an async function with no `await` runs as one that never awaits")
        );
        assert_eq!(
            check(&with(
                CodeFlags::ASYNC,
                &[I::PushInt(1), I::Await, I::ResumeCheck(Pc::MAX), I::Return]
            )),
            Ok(())
        );
    }

    #[test]
    fn what_reads_the_running_function_is_in_a_function() {
        assert_eq!(
            check(&[body(&[I::GetCallee, I::Return], 0, 8)]),
            Err("the script's body reads the running function, which it has none of")
        );
        let arrow = |instrs: &[Instr]| {
            let root = with_pool(
                body(&[I::Closure(0), I::Return], 0, 8),
                vec![Constant::Function(id(1))],
            );
            let mut inner = function(instrs, 0, 8);
            inner.flags.insert(CodeFlags::ARROW);
            [root, inner]
        };
        assert_eq!(check(&arrow(&[I::GetCallee, I::Return])), Ok(()));
        assert_eq!(
            check(&arrow(&[I::PushUndefined, I::BindThis, I::Return])),
            Err("a constructor's `this` is bound where there is no constructor")
        );
    }

    #[test]
    fn the_bodies_are_a_script_and_the_functions_it_makes() {
        let mut module = body(&[I::ReturnUndefined], 0, 8);
        module.flags.insert(CodeFlags::MODULE);
        assert_eq!(
            check(&[module]),
            Err(
                "a body's flags are ones this engine knows, and none marks it unfinished, a module or an eval"
            )
        );
        assert_eq!(
            check(&[function(&[I::ReturnUndefined], 0, 8)]),
            Err("the root is a script, and nothing that describes a function")
        );
        let root = || {
            with_pool(
                body(&[I::Closure(0), I::Return], 0, 8),
                vec![Constant::Function(id(1))],
            )
        };
        assert_eq!(
            check(&[root(), body(&[I::ReturnUndefined], 0, 8)]),
            Err("only the root is a script")
        );
        let itself = with_pool(
            function(&[I::Closure(0), I::Return], 0, 8),
            vec![Constant::Function(id(1))],
        );
        assert_eq!(
            check(&[root(), itself]),
            Err("a body makes a closure of itself")
        );
        let script = with_pool(
            body(&[I::Closure(0), I::Return], 0, 8),
            vec![Constant::Function(id(0))],
        );
        assert_eq!(
            check(&[script]),
            Err("a closure names a body of this program other than the script")
        );
    }
}
