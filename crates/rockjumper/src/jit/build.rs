// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Bytecode and feedback into the graph.
//!
//! One pass of abstract interpretation over the stack machine, so every node is made knowing its
//! inputs. A loop header has a phi for every live value ([`Liveness`]), and a node that can deopt
//! carries the frame from before its instruction. Bets come from feedback ([`feedback`]),
//! and an operation with no node refuses the body.

use std::collections::{BTreeMap, BTreeSet};

use rockjumper_jit::abi::special;
use rockjumper_jit::layout::{EMPTY_BITS, FALSE, NULL, TRUE, UNDEFINED};
use rockjumper_jit::opt::graph::{
    ARGUMENTS_MOST, Admit, BaseCase, BlockId, Dependency, End, FastKind, FieldCase, Graph, Hole,
    NodeId, Op, Repr, RuntimeCall, Site, StoreCase, Type,
};

use super::decode::{Binary, Binding, Compare, Micro, Test, Unary, decode};
use super::feedback::{self, Failed};
use super::plan::{
    Plan, budget as inline_budget_limit, depth as inline_depth, depth_small as inline_depth_small,
    most as inline_most, small as inline_small, small_total as inline_small_total,
    tracing as inline_tracing,
};
use crate::Engine;
use crate::bytecode::{Code, Constant, Instr, Learned, Pc};
use crate::function::CodeId;
use crate::heap::object::{PropertyKey, kind};
use crate::heap::ordered::IterKind;
use crate::realm::ClosureLayout;
use crate::value::Value;

/// Why a body was not built, for the report.
pub(crate) type Refusal = String;

/// The last argument a body reads by its frame offset, which is a word count in thirty-one bits.
const ARGUMENT_MOST: u32 = ((i32::MAX - 32) / 8) as u32;

macro_rules! refuse {
    ($($why:tt)*) => { return Err(format!($($why)*)) };
}

/// The frame as the builder holds it, a node for each local and operand.
///
/// The activation's own values are locals too, so at a loop entry they become phis.
#[derive(Debug)]
struct Frame {
    locals: Vec<NodeId>,
    stack: Vec<NodeId>,
    /// [`CALLEE`], [`NEW_TARGET`], [`ARGC`], then `this` and the closed-over scope where read.
    special: Vec<NodeId>,
    /// The scopes the body has opened itself, outermost first.
    pushed: Vec<NodeId>,
}

/// Cloned into the copy's room, since the builder takes the frame before every instruction.
impl Clone for Frame {
    fn clone(&self) -> Self {
        Self {
            locals: self.locals.clone(),
            stack: self.stack.clone(),
            special: self.special.clone(),
            pushed: self.pushed.clone(),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        self.locals.clone_from(&source.locals);
        self.stack.clone_from(&source.stack);
        self.special.clone_from(&source.special);
        self.pushed.clone_from(&source.pushed);
    }
}

const CALLEE: usize = 0;
const NEW_TARGET: usize = 1;
const ARGC: usize = 2;

impl Frame {
    fn position(&self, at: usize) -> NodeId {
        let (locals, special, pushed) = (self.locals.len(), self.special.len(), self.pushed.len());
        if at < locals {
            self.locals[at]
        } else if at < locals + special {
            self.special[at - locals]
        } else if at < locals + special + pushed {
            self.pushed[at - locals - special]
        } else {
            self.stack[at - locals - special - pushed]
        }
    }
}

/// What the builder knows about the heap where it stands.
///
/// Anything the program could see clears it. It flows into a block with one predecessor and starts
/// empty at a join.
#[derive(Clone, Default, PartialEq)]
struct Known {
    shapes: BTreeMap<Held, u32>,
    fields: BTreeMap<(Held, u32), NodeId>,
    /// The value last read of each captured variable, until something writes a scope.
    vars: BTreeMap<(NodeId, u32), NodeId>,
    generation: bool,
    /// The values checked to be strings, which nothing the program does can change.
    strings: BTreeSet<Held>,
    /// The values checked to be objects.
    objects: BTreeSet<Held>,
    /// The values checked to be compared by their bits ([`Op::CheckIdentity`]).
    identities: BTreeSet<Held>,
    /// The values read from a field of objects, see [`FieldFact`].
    fields_of_objects: BTreeMap<Held, FieldFact>,
    /// The objects that may grow a property in place ([`Op::CheckPlain`]).
    plain: BTreeSet<Held>,
    /// The layouts an object may have after a polymorphic dispatch with nothing run since.
    ///
    /// A later access needs no dispatch, and a method call can split on the layout.
    layouts: BTreeMap<Held, Layouts>,
    /// The element kind classes each object is known to have, which a call forgets.
    kinds: BTreeMap<Held, u8>,
    /// Where each array's run is and how long, until a run may move or resize.
    runs: BTreeMap<Held, (NodeId, NodeId)>,
    /// The largest constant index checked against each length.
    bounded: BTreeMap<NodeId, i32>,
    /// The typed arrays checked, with their element base and count, until a call.
    views: BTreeMap<Held, View>,
    /// The layout bases an object is known to have.
    bases: BTreeMap<Held, Layouts>,
    /// The untagged integer each value was checked to be.
    ints: BTreeMap<Held, NodeId>,
    /// The double each value was checked to be.
    floats: BTreeMap<Held, NodeId>,
    /// Each step through the scopes, made once per starting node ([`Walk`]).
    walks: BTreeMap<(Walk, Held), NodeId>,
}

/// A step through the scopes ([`Known::walks`]).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Walk {
    Closure,
    Parent,
    Values,
}

/// A checked typed array, its kind, whether writable, and its base and count nodes.
#[derive(Clone, Copy, PartialEq, Eq)]
struct View {
    kind: u8,
    write: bool,
    base: NodeId,
    length: NodeId,
}

/// The layouts an object may have, in order.
type Layouts = smallvec::SmallVec<[u32; 4]>;

/// A host function described by a spec, which a call enters directly ([`Op::CallSpec`]).
struct DirectSpec {
    /// The spec, a `static`, as an address.
    spec: u64,
    /// The brand its receiver is checked against and its depth, `None` for no class.
    brand: Option<(u32, u32)>,
    /// Its function object, and its realm.
    function: u32,
    realm: u32,
}

/// What a value read from a field of objects is, and the fields' owners.
///
/// The body depends on the owners where it uses the fact, not where it reads the field.
#[derive(Clone, PartialEq, Eq, Debug)]
struct FieldFact {
    /// The layout every object it can be has, or `NONE_ID` for any.
    layout: u32,
    owners: smallvec::SmallVec<[u32; 2]>,
    /// Whether it can be `null` or `undefined` too.
    nullable: bool,
    /// Whether every object it can be is an array, by the field's type.
    array: bool,
}

/// The most object layouts whose `instanceof` answer is made in place ([`Builder::instance_is`]).
const INSTANCE_LAYOUTS: usize = 1;

/// How many layouts a join keeps an object to be one of.
const LAYOUTS_MOST: usize = Code::SEEN + 1;

impl Known {
    /// What a loop header may assume of its peeled turn.
    ///
    /// Only what the turn's `effects` cannot have changed. A way round that knows less fails
    /// [`Known::within`], and the body is built again without the peel.
    fn carried_over(mut self, effects: &rockjumper_jit::opt::effects::Effects) -> Self {
        let calls = effects.calls;
        if calls || effects.moves_runs {
            self.runs.clear();
            self.bounded.clear();
        }
        if calls {
            self.views.clear();
            self.generation = false;
        }
        if calls || effects.writes_field {
            self.fields.clear();
            self.fields_of_objects.clear();
        }
        if calls || effects.writes_scope {
            self.vars.clear();
        }
        self
    }

    /// What stays true of a value whatever runs, its kind and its checked representations.
    fn lasting(&self) -> Self {
        Self {
            strings: self.strings.clone(),
            objects: self.objects.clone(),
            identities: self.identities.clone(),
            ints: self.ints.clone(),
            floats: self.floats.clone(),
            ..Self::default()
        }
    }

    /// Only the facts of values the loop proper can name, its header's frame among them.
    fn named_by(
        mut self,
        named: impl Iterator<Item = Held>,
        held: impl Fn(NodeId) -> Held,
    ) -> Self {
        let mut named: BTreeSet<Held> = named.collect();
        loop {
            let before = named.len();
            let fields = self
                .fields
                .iter()
                .filter(|((object, _), _)| named.contains(object))
                .map(|(_, &value)| held(value));
            let vars = self
                .vars
                .iter()
                .filter(|((scope, _), _)| named.contains(&held(*scope)))
                .map(|(_, &value)| held(value));
            let handed: Vec<Held> = fields.chain(vars).collect();
            named.extend(handed);
            if named.len() == before {
                break;
            }
        }
        let kept = |key: &Held| matches!(key, Held::Constant(_)) || named.contains(key);
        self.shapes.retain(|key, _| kept(key));
        self.fields.retain(|(object, _), _| kept(object));
        self.vars.retain(|(scope, _), _| kept(&held(*scope)));
        self.strings.retain(kept);
        self.objects.retain(kept);
        self.identities.retain(kept);
        self.fields_of_objects.retain(|key, _| kept(key));
        self.plain.retain(kept);
        self.layouts.retain(|key, _| kept(key));
        self.kinds.retain(|key, _| kept(key));
        self.runs.retain(|key, _| kept(key));
        let lengths: BTreeSet<NodeId> = self.runs.values().map(|&(_, length)| length).collect();
        self.bounded.retain(|length, _| lengths.contains(length));
        self.views.retain(|key, _| kept(key));
        self.bases.retain(|key, _| kept(key));
        self
    }

    /// Whether `other` knows everything this does.
    fn within(&self, other: &Self) -> bool {
        self.meet(other) == *self
    }

    /// The layouts `key` may have, checked or left by a dispatch.
    fn possible(&self, key: Held) -> Option<Layouts> {
        match self.shapes.get(&key) {
            Some(&shape) => Some(smallvec::smallvec![shape]),
            None => self.layouts.get(&key).cloned(),
        }
    }

    /// `key` has exactly this layout.
    fn exact(&mut self, key: Held, shape: u32) {
        self.shapes.insert(key, shape);
        self.layouts.remove(&key);
    }

    /// `key` has one of these layouts. Exactly one where there is one.
    fn one_of(&mut self, key: Held, mut layouts: Layouts) {
        layouts.sort_unstable();
        layouts.dedup();
        match layouts.len() {
            0 => {}
            1 => self.exact(key, layouts[0]),
            _ => {
                self.shapes.remove(&key);
                self.layouts.insert(key, layouts);
            }
        }
    }

    /// The layouts each object may have on either way in, the union of both.
    fn layouts_met(&self, other: &Self) -> BTreeMap<Held, Layouts> {
        let mut met = BTreeMap::new();
        for &key in self.shapes.keys().chain(self.layouts.keys()) {
            if self
                .shapes
                .get(&key)
                .is_some_and(|shape| other.shapes.get(&key) == Some(shape))
            {
                continue;
            }
            let (Some(mine), Some(theirs)) = (self.possible(key), other.possible(key)) else {
                continue;
            };
            let mut both: Layouts = mine.iter().chain(theirs.iter()).copied().collect();
            both.sort_unstable();
            both.dedup();
            if both.len() <= LAYOUTS_MOST {
                met.insert(key, both);
            }
        }
        met
    }

    /// What two ways into one block both know.
    fn meet(&self, other: &Self) -> Self {
        Self {
            shapes: self
                .shapes
                .iter()
                .filter(|&(key, shape)| other.shapes.get(key) == Some(shape))
                .map(|(key, shape)| (*key, *shape))
                .collect(),
            fields: self
                .fields
                .iter()
                .filter(|&(key, value)| other.fields.get(key) == Some(value))
                .map(|(key, value)| (*key, *value))
                .collect(),
            vars: self
                .vars
                .iter()
                .filter(|&(key, value)| other.vars.get(key) == Some(value))
                .map(|(key, value)| (*key, *value))
                .collect(),
            generation: self.generation && other.generation,
            strings: self.strings.intersection(&other.strings).copied().collect(),
            objects: self.objects.intersection(&other.objects).copied().collect(),
            identities: self
                .identities
                .intersection(&other.identities)
                .copied()
                .collect(),
            fields_of_objects: self
                .fields_of_objects
                .iter()
                .filter(|&(key, held)| other.fields_of_objects.get(key) == Some(held))
                .map(|(key, held)| (*key, held.clone()))
                .collect(),
            plain: self.plain.intersection(&other.plain).copied().collect(),
            layouts: self.layouts_met(other),
            kinds: self
                .kinds
                .iter()
                .filter_map(|(&key, &classes)| Some((key, classes | *other.kinds.get(&key)?)))
                .collect(),
            runs: self
                .runs
                .iter()
                .filter(|&(key, held)| other.runs.get(key) == Some(held))
                .map(|(key, held)| (*key, *held))
                .collect(),
            bounded: self
                .bounded
                .iter()
                .filter_map(|(&length, &max)| Some((length, max.min(*other.bounded.get(&length)?))))
                .collect(),
            views: self
                .views
                .iter()
                .filter(|&(key, view)| other.views.get(key) == Some(view))
                .map(|(key, view)| (*key, *view))
                .collect(),
            bases: self
                .bases
                .iter()
                .filter(|&(key, held)| other.bases.get(key) == Some(held))
                .map(|(key, held)| (*key, held.clone()))
                .collect(),
            ints: self
                .ints
                .iter()
                .filter(|&(key, int)| other.ints.get(key) == Some(int))
                .map(|(key, int)| (*key, *int))
                .collect(),
            floats: self
                .floats
                .iter()
                .filter(|&(key, double)| other.floats.get(key) == Some(double))
                .map(|(key, double)| (*key, *double))
                .collect(),
            walks: self
                .walks
                .iter()
                .filter(|&(key, step)| other.walks.get(key) == Some(step))
                .map(|(key, step)| (*key, *step))
                .collect(),
        }
    }
}

/// A built-in compiled code does itself, see [`Builder::known_native`].
#[derive(Clone)]
enum Native {
    FunctionCall,
    CharCodeAt,
    /// `String.prototype.charAt` of one argument, the unit's one-unit string, bet to be inside.
    CharAt,
    /// `String.prototype.toString` or `valueOf` of no argument, the receiver, bet to be a string.
    StringItself,
    Math(Op),
    /// `Array.prototype.push` of one value, with the plain array's layout.
    ArrayPush(u32),
    /// `Array.prototype.pop`, the same.
    ArrayPop(u32),
    ArrayShift(u32),
    /// `Array.prototype.slice` of nothing or of `0`, the same, the copy made in place.
    ArraySlice(u32),
    /// `Array.prototype.slice(0, end)`, the first part of the run copied in place.
    ArraySlicePrefix(u32),
    /// `Object.prototype.toString` of no argument, its receiver's tag asked of the engine.
    ObjectTag,
    /// `a.values()` and `a[Symbol.iterator]()` of a plain array, the iterator made in place.
    ArrayValues(u32),
    /// `it.next()` of the realm's array iterator, step and result made in place.
    ArrayIteratorNext,
    CodePointAt,
    IsArray,
    /// One of node's `util.types` checks one data tag tells, by its number.
    TypeTest(u8),
    /// A `Date` reader, its index, and whether it reads the host's zone.
    DateRead(u8, bool),
    /// `String(x)` of a value known to be a number or a string.
    StringOf,
    /// `Boolean(x)`.
    BooleanOf,
    /// `Number(n)` of a value known to be a number.
    NumberOf,
    /// `String.fromCharCode` of one unit, a load from the engine's one-unit strings.
    FromCharCode,
    /// `Array(length)` of an integer length, with the plain array's layout.
    ArrayOfLength(u32),
    /// `Array()` or `Array(a, b, …)`, anything but one argument, the same.
    ArrayOf(u32),
    /// `Number.isInteger(x)`, of the argument's bits.
    IsInteger,
    /// `Math.imul(a, b)`, both cut to thirty-two bits and multiplied with wrapping.
    Imul,
    /// `isNaN`, `isFinite`, `Number.isNaN`, `Number.isFinite`, by their arithmetic's kind.
    NumberTest(u32),
    /// `Object.is(x, y)`.
    ObjectIs,
    /// A generator's own `next` of at most one argument, with the layout of `{value, done}`.
    GeneratorNext(u32),
    /// `Map.prototype.get`, of a collection of this kind (`layout::TABLE_*`).
    TableGet(u32),
    /// `Map.prototype.has` or `Set.prototype.has`.
    TableHas(u32),
    /// `Map.prototype.set` or `Set.prototype.add`.
    TableSet(u32),
    /// `map.delete(k)` or `set.delete(k)`, the receiver checked to be a collection of the kind.
    TableDelete(u32),
    /// A map's or a set's iterator method, handing out what `kind` says.
    TableIterator {
        set: bool,
        kind: IterKind,
        layout: u32,
    },
    /// `DataView.prototype.getInt16` and its kin, of the element kind a window names.
    ViewGet(u8),
    /// `DataView.prototype.setInt16` and its kin.
    ViewSet(u8),
    /// `RegExp.prototype.exec`, or `RegExp.prototype.test` where `test`.
    RegExp {
        test: bool,
    },
    /// `String.prototype.match` of one argument.
    StringMatch,
    /// `String.prototype.replace` of two arguments.
    StringReplace,
    /// `Promise.prototype.then` of up to two handlers.
    PromiseThen,
    /// `Promise.prototype.catch` of one handler.
    PromiseCatch,
    /// `Promise.resolve` of one value.
    PromiseResolve,
    /// `startsWith`, `endsWith`, `includes`, `indexOf` (0 to 3) or `localeCompare` (4).
    StringSearch(u8),
    /// The same of `startsWith`, `includes` and `indexOf` (`which` 0, 2, 3) from a position.
    StringSearchFrom(u8),
    /// `s.substr(start, length)`, made the `substring` it is.
    StringSubstr,
    /// `String.prototype.slice`, or `substring`, of one or two arguments.
    StringSlice {
        substring: bool,
    },
    /// `String.prototype.split` of one argument.
    StringSplit,
    /// The same of a separator not known to be a string, a regular expression mostly.
    StringSplitBy,
    /// `parseInt(x)` of one argument, bet to be an integer.
    ParseInt,
    /// `String.prototype.toLowerCase` or `toUpperCase` (`upper`), of none.
    ChangeCase {
        upper: bool,
    },
    /// `Array.prototype.indexOf` of one argument.
    ArrayIndexOf,
    /// `Array.prototype.includes` of one argument.
    ArrayIncludes,
    /// `Array.prototype.at` of one argument.
    ArrayAt,
    /// `Array.prototype.join` of at most one argument.
    ArrayJoin,
    /// `Object.keys` of one argument.
    ObjectKeys,
    /// `Reflect.get(target, key)`, of two arguments.
    ReflectGet,
    /// `Object.prototype.hasOwnProperty` of one argument, out of the shared table.
    HasOwn,
    /// `Object.hasOwn(object, key)`, the same once the object is checked to be one.
    HasOwnOf,
    /// `Reflect.has(object, key)`, `key in object` once the object is checked to be one.
    ReflectHas,
    /// `Object(value)`, an object as it is, anything else made one.
    ObjectOf,
}

/// The window kind of each `DataView` accessor, in the order the realm holds them.
const VIEW_KINDS: [u8; 8] = [0, 1, 3, 4, 5, 6, 7, 8];

/// Where constructing a known constructor ends, see [`Builder::ending`].
enum Ends {
    Body(crate::heap::object::ObjectId),
    /// A base class's supplied constructor, which runs nothing, the function the chain ends at.
    Empty(crate::heap::object::ObjectId),
    /// The realm's `Array`, which makes an array for `new.target` from the arguments.
    Array,
    /// The realm's `Object`, which makes a fresh object under `new.target.prototype`.
    Object,
    /// One of the realm's typed array constructors, by element kind, which builds its own.
    Typed(u8),
}

/// What `new` of a constructor makes, see [`Builder::known_constructor`].
#[derive(Clone)]
struct Creation {
    constructor: crate::heap::object::ObjectId,
    constructor_shape: crate::heap::shape::ShapeId,
    prototype_slot: u32,
    prototype: crate::heap::object::ObjectId,
    shape: crate::heap::shape::ShapeId,
    /// A class's private methods, as the additions that put them on an instance.
    private: Vec<(u32, crate::heap::shape::ShapeId, Value)>,
    /// A derived class's constructor, no object is made for it, its `super()` makes one.
    derived: bool,
    /// A base class with nothing to construct, so `new` only makes the object.
    empty: bool,
    /// Its `prototype` can never change ([`Engine::prototype_is_fixed`]).
    fixed: bool,
}

/// What a fact in [`Known`] is about, a node or a constant by its bits.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Held {
    Node(NodeId),
    Constant(u64),
}

/// What the activation's own values are, decided by a scan before anything is built.
#[derive(Clone, Copy, Debug)]
struct Uses {
    /// Whether the body reads `this`, and where in [`Frame::special`] it is.
    this: Option<usize>,
    /// How many scopes out the body reads, and where the innermost is.
    scopes: usize,
    scopes_at: usize,
    /// Where in [`Frame::special`] a suspendable body's generator object is.
    generator: Option<usize>,
    /// Where in [`Frame::special`] the activation's `arguments` object is, the hole until asked.
    arguments: Option<usize>,
    /// A rest parameter the body only hands on whole ([`forwarded_rest`]).
    rest: Option<ForwardedRest>,
}

/// A rest parameter only ever handed on whole, its local and where it begins.
///
/// Neither the array nor the argument list is made. A hand-back finds
/// [`rockjumper_jit::layout::REST_FORWARDED`] and makes the array then.
#[derive(Clone, Copy, Debug)]
struct ForwardedRest {
    local: u32,
    from: u32,
}

/// How many layouts make a base wide enough to read through (`Builder::read_by_base`).
const WIDE_BASE: u32 = 16;

/// Whether the rest parameter is only ever spread into a call's arguments, or is the last argument
/// of a call, the list `Reflect.apply(f, t, rest)` and `f.apply(t, rest)` hand on.
///
/// A body with a loop is left alone, since an entry at its header brings the frame's array. A call
/// that is no `apply` makes the array where it is ([`Builder::call_handing_rest`]), so a rest handed
/// to a call is mentioned nowhere else, where the array's identity or a change to it would show.
fn forwarded_rest(code: &Code, shape: &Shape) -> Option<ForwardedRest> {
    use crate::bytecode::CodeFlags;
    if shape.headers.iter().any(|&header| header)
        || code.flags.intersects(
            CodeFlags::GENERATOR
                .union(CodeFlags::ASYNC)
                .union(CodeFlags::USES_DIRECT_EVAL),
        )
    {
        return None;
    }
    let bound = code
        .instrs
        .iter()
        .position(|instr| matches!(instr, Instr::RestArgs(_)))?;
    let Instr::RestArgs(from) = code.instrs[bound] else {
        return None;
    };
    let local = match code.instrs.get(bound + 1)? {
        Instr::InitLocal(local) | Instr::SetLocal(local) => *local,
        _ => return None,
    };
    let at = |pc: usize| code.instrs.get(pc).copied();
    let (mut uses, mut called) = (0_usize, false);
    for (pc, &instr) in code.instrs.iter().enumerate() {
        let mentions = decode(instr).iter().any(|micro| match *micro {
            Micro::Local { slot, .. } | Micro::SetLocal { slot, .. } => slot == local,
            Micro::ClearLocals { from, count } => (from..from + count).contains(&local),
            _ => false,
        });
        // The prologue's clearing of the locals, the rest's among them, before it is bound.
        if !mentions
            || pc == bound + 1
            || (pc < bound && matches!(instr, Instr::ClearLocal(_) | Instr::ClearLocals { .. }))
        {
            continue;
        }
        if instr != Instr::GetLocal(local)
            || !matches!(at(pc + 1), Some(Instr::AppendSpread | Instr::Call(2 | 3)))
        {
            return None;
        }
        uses += 1;
        called |= matches!(at(pc + 1), Some(Instr::Call(_)));
    }
    (!called || uses == 1).then_some(ForwardedRest { local, from })
}

/// The header a Peak body's entry poll names for a call rather than a loop.
pub(crate) const CALLED: u32 = u32::MAX - 1;

/// How many loops the loop at `header` lies inside.
fn loops_around(code: &Code, header: Pc) -> usize {
    let mut outer: Vec<Pc> = code
        .instrs
        .iter()
        .enumerate()
        .skip(header as usize)
        .flat_map(|(_, &instr)| {
            decode(instr)
                .into_iter()
                .filter_map(Micro::target)
                .filter(|&target| target < header)
                .collect::<Vec<_>>()
        })
        .collect();
    outer.sort_unstable();
    outer.dedup();
    outer.len()
}

/// The body's shape before anything is built, its blocks, stack depths and loop headers.
struct Shape {
    /// The reachable blocks in reverse postorder.
    ///
    /// The bytecode puts a loop's test after its body, so instruction order is not enough.
    order: Vec<(Pc, Pc)>,
    /// Whether a block beginning at each instruction is a loop header.
    headers: Vec<bool>,
    /// The stack's depth at each instruction, where it is reached at all.
    depth: Vec<Option<u32>>,
    /// Where a resume enters a suspendable body, with its stack depth and open scopes.
    resumes: Vec<(Pc, u32, u32)>,
    /// The instructions only a throw reaches, left out where no call catches into them.
    thrown_only: Vec<bool>,
    /// The loops nothing enters but at their headers ([`closed_loops`]).
    loops: BTreeMap<Pc, Loop>,
}

impl Shape {
    fn depth_at(&self, at: Pc) -> Option<u32> {
        self.depth.get(at as usize).copied().flatten()
    }
}

/// A loop as the instructions give it, its blocks and the locals it writes.
///
/// A header takes a phi only for a local the loop writes.
struct Loop {
    /// Where each of its blocks begins, in instruction order, the header's among them.
    blocks: Vec<Pc>,
    /// The locals an instruction in it writes, a bit each.
    written: Vec<u64>,
    /// Whether a `super()` in it binds `this`.
    binds_this: bool,
}

impl Loop {
    /// Whether an instruction of the loop writes `local`. One past the body's locals is no local.
    fn writes(&self, local: usize) -> bool {
        self.written
            .get(local / 64)
            .is_none_or(|word| word & (1 << (local % 64)) != 0)
    }

    /// Whether the block beginning at `at` is one of the loop's.
    fn holds(&self, at: Pc) -> bool {
        self.blocks.binary_search(&at).is_ok()
    }
}

/// The loops entered at their headers alone ([`Shape::loops`]).
///
/// A loop entered from outside the body's own edges is left out.
fn closed_loops(
    code: &Code,
    blocks: &[(usize, usize)],
    order: &[usize],
    rank: &[usize],
    entered: &[bool],
    ways_on: impl Fn(usize) -> Vec<usize>,
) -> BTreeMap<Pc, Loop> {
    let mut ways_in: Vec<Vec<usize>> = vec![Vec::new(); blocks.len()];
    for &from in order {
        for to in ways_on(from) {
            ways_in[to].push(from);
        }
    }
    let words = (code.locals as usize).div_ceil(64).max(1);
    // What each block writes, its locals, and whether it binds `this`, read once, a block is in
    // every loop around it.
    let mut writes: Vec<Option<(Vec<u32>, bool)>> = vec![None; blocks.len()];
    // The header whose walk last took each block.
    let mut taken = vec![usize::MAX; blocks.len()];
    let mut loops = BTreeMap::new();
    for &header in order {
        let mut pending: Vec<usize> = ways_in[header]
            .iter()
            .copied()
            .filter(|&from| rank[from] >= rank[header])
            .collect();
        if pending.is_empty() {
            continue;
        }
        taken[header] = header;
        let mut held = vec![header];
        let mut closed = true;
        while let Some(block) = pending.pop() {
            if taken[block] == header {
                continue;
            }
            if entered[block] {
                closed = false;
                break;
            }
            taken[block] = header;
            held.push(block);
            pending.extend_from_slice(&ways_in[block]);
        }
        if !closed {
            continue;
        }
        let mut written = vec![0u64; words];
        let mut binds_this = false;
        for &block in &held {
            let (start, end) = blocks[block];
            let (slots, this) = writes[block].get_or_insert_with(|| {
                let micros = || {
                    code.instrs[start..end]
                        .iter()
                        .flat_map(|&instr| decode(instr))
                };
                (
                    micros().flat_map(Micro::written).collect(),
                    micros().any(|micro| micro == Micro::BindThis),
                )
            });
            binds_this |= *this;
            for &slot in slots.iter() {
                if let Some(word) = written.get_mut(slot as usize / 64) {
                    *word |= 1 << (slot % 64);
                }
            }
        }
        let mut starts: Vec<Pc> = held.iter().map(|&block| blocks[block].0 as Pc).collect();
        starts.sort_unstable();
        loops.insert(
            blocks[header].0 as Pc,
            Loop {
                blocks: starts,
                written,
                binds_this,
            },
        );
    }
    loops
}

/// A loop the builder writes out once before itself.
///
/// The checks that turn makes stand for the whole loop.
#[derive(Clone)]
struct PeelLoop {
    blocks: Vec<(Pc, Pc)>,
}

/// The most arguments whose `arguments[i]` is a choice among their nodes.
const ARGUMENTS_CHOSEN: usize = 4;

/// The most instructions a peeled loop may have.
const PEEL_MOST: u32 = 200;

/// The deepest operand stack a compiled body may have.
///
/// Every hand-back keeps the whole stack, so the frames grow as its square.
const MOST_STACK: u32 = 1024;

/// The most instructions a body's peeled loops may have together.
const PEEL_TOTAL: u32 = 450;

/// The loops worth writing out once ([`PeelLoop`]), innermost, small and closed.
///
/// Entered only at the header and left by no call, `catch`, stop or instruction this compiler
/// refuses.
fn peel_loops(code: &Code, shape: &Shape, calls: &[Calling]) -> BTreeMap<Pc, PeelLoop> {
    let mut found = BTreeMap::new();
    let mut total: Pc = 0;
    // Where each block's ends go, by the index of the block in the shape's order.
    let index: BTreeMap<Pc, usize> = shape
        .order
        .iter()
        .enumerate()
        .map(|(at, &(start, _))| (start, at))
        .collect();
    let targets = |end: Pc| -> Vec<Pc> {
        let last = end - 1;
        let micros = decode(code.instrs[last as usize]);
        let mut held: Vec<Pc> = micros.iter().filter_map(|micro| micro.target()).collect();
        if !micros.iter().any(|micro| micro.ends()) {
            held.push(end);
        }
        held
    };
    let mut sources: BTreeMap<Pc, Vec<usize>> = BTreeMap::new();
    for (at, &(_, end)) in shape.order.iter().enumerate() {
        for target in targets(end) {
            sources.entry(target).or_default().push(at);
        }
    }
    for (first, &(header, _)) in shape.order.iter().enumerate() {
        if !shape.headers[header as usize] {
            continue;
        }
        let Some(&last) = sources
            .get(&header)
            .and_then(|from| from.iter().filter(|&&at| at >= first).max())
        else {
            continue;
        };
        let blocks = &shape.order[first..=last];
        let instructions: Pc = blocks.iter().map(|&(start, end)| end - start).sum();
        let inner = blocks
            .iter()
            .skip(1)
            .all(|&(start, _)| !shape.headers[start as usize]);
        // Entered at the header alone, every other block's ways in come from the loop's blocks.
        let one_way_in = blocks.iter().skip(1).all(|&(start, _)| {
            sources
                .get(&start)
                .is_none_or(|from| from.iter().all(|&at| (first..=last).contains(&at)))
        });
        if instructions > PEEL_MOST
            || total + instructions > PEEL_TOTAL
            || !inner
            || !one_way_in
            || blocks
                .iter()
                .any(|&(start, _)| shape.thrown_only[start as usize] || !index.contains_key(&start))
        {
            continue;
        }
        let plain = blocks
            .iter()
            .flat_map(|&(start, end)| start..end)
            .all(|at| {
                !calls.iter().any(|call| call.at == at && !call.step)
                    && catches(code, at).is_none()
                    && !decode(code.instrs[at as usize]).iter().any(|micro| {
                        matches!(
                            micro,
                            Micro::Generic { .. }
                                | Micro::Suspend { .. }
                                | Micro::DelegateCall { .. }
                                | Micro::DelegateResume { .. }
                        )
                    })
            });
        if plain {
            total += instructions;
            found.insert(
                header,
                PeelLoop {
                    blocks: blocks.to_vec(),
                },
            );
        }
    }
    found
}

/// `ROCKJUMPER_JIT_PEEL=0` builds every loop once, its first turn not peeled.
fn peeling_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        !crate::switches::env_text("ROCKJUMPER_JIT_PEEL").is_ok_and(|held| held.trim() == "0")
    })
}

/// The loop being written out once, a block for each block but the header.
struct Peeling {
    blocks: BTreeMap<Pc, Option<BlockId>>,
    effects: rockjumper_jit::opt::effects::Effects,
}

/// The most words a body's [`Liveness`] takes, 32 megabytes, past which no tier builds it.
///
/// Past what a body of sixty kilobytes of bytecode can need, its locals each declared at the cost
/// of an instruction.
const LIVENESS_MOST: usize = 1 << 22;

/// Which locals are live at each instruction.
///
/// A header takes no phi and a deopt frame carries no value for a dead local. Sound since no
/// `arguments` alias or direct `eval` reaches a local, both of which the builder refuses.
struct Liveness {
    /// Words per instruction.
    words: usize,
    live: Vec<u64>,
}

impl Liveness {
    fn of(code: &Code, shape: &Shape) -> Self {
        let count = code.instrs.len();
        let words = (code.locals as usize).div_ceil(64).max(1);
        let mut live = vec![0u64; count * words];
        let mut set = vec![0u64; words];
        // Backwards to a fixpoint, a loop's reads reach its header once its back edge is seen.
        loop {
            let mut changed = false;
            for at in (0..count).rev() {
                let micros = decode(code.instrs[at]);
                // Code the shape does not reach is walked too, a `catch` that only a throw enters
                // may read locals, and an instruction this compiler does not take may read any.
                let opaque = shape.depth[at].is_none()
                    && micros
                        .iter()
                        .any(|micro| matches!(micro, Micro::Generic { .. }));
                set.fill(0);
                let mut falls = true;
                for &micro in &micros {
                    if let Some(target) = micro.target() {
                        let from = target as usize * words;
                        for (word, &held) in set.iter_mut().zip(&live[from..from + words]) {
                            *word |= held;
                        }
                    }
                    // A stop leaves, but the resume after it reads the same frame, the one the
                    // generator keeps.
                    falls &= !micro.ends() || matches!(micro, Micro::Suspend { .. });
                }
                if falls && at + 1 < count {
                    let from = (at + 1) * words;
                    for (word, &held) in set.iter_mut().zip(&live[from..from + words]) {
                        *word |= held;
                    }
                }
                let bit = |slot: u32| (slot as usize / 64, 1u64 << (slot % 64));
                for &micro in micros.iter().rev() {
                    match micro {
                        // A class's statics list is read where its members are deferred and run.
                        Micro::Local { slot, .. }
                        | Micro::DeferStatic { slot }
                        | Micro::RunStatics { slot } => {
                            let (word, mask) = bit(slot);
                            set[word] |= mask;
                        }
                        Micro::SetLocal { slot, binding, .. } => {
                            let (word, mask) = bit(slot);
                            set[word] &= !mask;
                            // A checked store reads the binding for its dead zone first.
                            if matches!(binding, Binding::Checked | Binding::Const) {
                                set[word] |= mask;
                            }
                        }
                        Micro::ClearLocals { from, count } => {
                            for slot in from..from + count {
                                let (word, mask) = bit(slot);
                                set[word] &= !mask;
                            }
                        }
                        Micro::DelegateCall { base } => {
                            for slot in base..base + 2 {
                                let (word, mask) = bit(slot);
                                set[word] |= mask;
                            }
                        }
                        Micro::DelegateResume { base } => {
                            for slot in base..base + 2 {
                                let (word, mask) = bit(slot);
                                set[word] &= !mask;
                            }
                        }
                        _ => {}
                    }
                }
                // Inside a `try`, what its `catch` reads is live too.
                if let Some(handler) = catches(code, at as Pc) {
                    let from = handler as usize * words;
                    for (word, &held) in set.iter_mut().zip(&live[from..from + words]) {
                        *word |= held;
                    }
                }
                if opaque {
                    for slot in 0..code.locals {
                        let (word, mask) = bit(slot);
                        set[word] |= mask;
                    }
                }
                let into = &mut live[at * words..(at + 1) * words];
                if into != set.as_slice() {
                    into.copy_from_slice(&set);
                    changed = true;
                }
            }
            if !changed {
                return Self { words, live };
            }
        }
    }

    fn live(&self, at: Pc, slot: usize) -> bool {
        self.live[at as usize * self.words + slot / 64] & (1 << (slot % 64)) != 0
    }
}

/// The handler a throw at `at` lands in, by the interpreter's unwinding rule.
fn catches(code: &Code, at: Pc) -> Option<Pc> {
    code.handler_at(at).map(|handler| handler.catch)
}

/// The most elements a literal's array is made in place with, two kilobytes.
const LITERAL_ROOM: u32 = 256;
/// The room `new Array()` makes an empty array with.
const PREALLOCATED_ELEMENTS: u32 = 4;

/// Which callees a build of `id` writes out in place, decided at the request.
///
/// The Fast tier inlines small callees under a shared budget, never Peak's recursive plan.
#[expect(
    clippy::print_stderr,
    reason = "a diagnostic switch writes its report to standard error"
)]
pub(crate) fn plan(engine: &Engine, id: CodeId, tier: rockjumper_jit::CompilationTier) -> Plan {
    let engine = super::view::View::of(engine);
    let mut plan = if tier == rockjumper_jit::CompilationTier::Peak {
        Plan::of(engine, id)
    } else {
        Plan::without_inlining(id)
    };
    plan.caught = engine.codes.get(id).caught.get();
    if super::plan::tracing(id.raw()) {
        super::plan::trace(format!("[plan] #{}: {}", id.raw(), plan.describe(engine)));
    }
    if super::tracing() >= 2 {
        eprintln!("[jit] plan #{}: {}", id.raw(), plan.describe(engine));
    }
    plan
}

/// An entry from the interpreter at a loop header, with the scopes open there.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Osr {
    pub(crate) header: Pc,
    pub(crate) scopes: u32,
    /// Another loop the interpreter asked to enter at, with its scopes.
    pub(crate) also: Option<(Pc, u32)>,
}

/// Builds the graph of a body, with an entry at loop header `osr` where asked.
///
/// A body built for its one function reads immutable bindings as constants.
#[expect(
    clippy::too_many_arguments,
    reason = "the request's parts, which the worker's build is handed one by one"
)]
pub(crate) fn build(
    engine: &Engine,
    id: CodeId,
    osr: Option<Osr>,
    closure: Option<crate::heap::object::ObjectId>,
    table: u64,
    refused_inline: &mut Option<CodeId>,
    tier: rockjumper_jit::CompilationTier,
    plan: Plan,
    copies: Option<&super::view::Copies>,
    byte: Option<u32>,
) -> Result<Graph, Refusal> {
    build_in(
        super::view::View::with_copies(engine, copies),
        id,
        osr,
        closure,
        table,
        refused_inline,
        tier,
        plan,
        byte,
    )
}

/// [`build`] through the engine's view or the builder thread's ([`View::on_worker`]).
///
/// [`View::on_worker`]: super::view::View::on_worker
#[expect(clippy::too_many_arguments, reason = "build's arguments")]
pub(crate) fn build_in(
    engine: super::view::View<'_>,
    id: CodeId,
    osr: Option<Osr>,
    closure: Option<crate::heap::object::ObjectId>,
    table: u64,
    refused_inline: &mut Option<CodeId>,
    tier: rockjumper_jit::CompilationTier,
    plan: Plan,
    byte: Option<u32>,
) -> Result<Graph, Refusal> {
    use crate::bytecode::CodeFlags as F;
    let code = engine.codes.get(id);
    if tier == rockjumper_jit::CompilationTier::Fast
        && !rockjumper_jit::fast_takes(code.instrs.len(), code.locals)
    {
        refuse!("past the fast compiler's bytecode/local limit");
    }
    if tier == rockjumper_jit::CompilationTier::Peak
        && !runs_once(code)
        && code.instrs.len() > rockjumper_jit::CompilationTier::PEAK_BYTECODES
    {
        refuse!("past the peak compiler's bytecode limit");
    }
    // A body whose operand stack runs deeper than this is the interpreter's, in every tier, since
    // each point a hand-back can leave from keeps the whole stack.
    if code.max_stack > MOST_STACK {
        refuse!("an operand stack deeper than a compile keeps a frame of");
    }
    // Not a body a direct `eval` can reach into. A script's, a module's or an `eval`'s own code runs
    // once and is built from a loop's header alone (`Builder::once`), but not a module that awaits
    // at its top level, whose body suspends.
    if code.flags.contains(F::USES_DIRECT_EVAL) {
        refuse!("an eval-reachable body");
    }
    if code.flags.contains(F::MODULE) && code.flags.contains(F::ASYNC) {
        refuse!("a module awaiting at its top level");
    }
    if code.flags.contains(F::LAZY) {
        refuse!("a body not compiled yet, which has never run");
    }
    let once = runs_once(code);
    if once && osr.is_none() {
        refuse!("a script's, a module's or an eval's own code, which only a loop's header enters");
    }
    // Such code is built from the loop's header it is entered at, once.
    let fresh;
    let analysis = match osr {
        Some(entry) if once => {
            fresh = Analysis::of(code, Some(entry.header))?;
            &fresh
        }
        _ => engine.analysis(id)?,
    };
    let uses = analysis.uses;
    let plan = std::rc::Rc::new(plan);
    let configured = |peel: bool| {
        let mut builder = Builder::new(
            engine,
            id,
            code,
            &analysis.shape,
            &analysis.liveness,
            uses,
            osr,
        );
        builder.graph.tier = tier;
        builder.graph.handles = !code.handlers.is_empty();
        // A step budget counts each turn at its poll, so no loop may lose one.
        let counted = engine.counted;
        builder.graph.unroll = engine.config.loop_unrolling && !counted;
        builder.graph.counted = counted;
        if peel {
            builder.peel_loops = peel_loops(code, &analysis.shape, &analysis.calls);
        }
        builder.offered = byte;
        builder.generic = engine.jit.compiles(id) > engine.jit.generic_after();
        builder.table = table;
        builder.requested = closure.filter(|&function| {
            !once
                && !feedback::failed(engine, id, feedback::BODY, Failed::CLOSURE)
                && matches!(engine.objects.try_get(function).map(super::super::heap::object::Object::data), Some(&crate::heap::object::ObjectData::Function { code: made, .. }) if made == id)
        });
        builder.closure = closure.filter(|&function| {
            !once
                && uses.generator.is_none()
                && engine.feedback(id).one_closure()
                && !feedback::failed(engine, id, feedback::BODY, Failed::CLOSURE)
                && matches!(engine.objects.try_get(function).map(super::super::heap::object::Object::data), Some(&crate::heap::object::ObjectData::Function { code: made, scope, .. })
                    if made == id && holds_only_constants(engine, scope))
        });
        builder.asked = builder.closure.or_else(|| {
            builder
                .requested
                .filter(|_| engine.feedback(id).one_closure())
        });
        builder.graph.checks_stay = feedback::failed(engine, id, feedback::BODY, Failed::HOISTED);
        builder.graph.narrows = !feedback::failed(engine, id, feedback::BODY, Failed::NARROWED);
        builder
            .inline_budget
            .set(if tier == rockjumper_jit::CompilationTier::Peak {
                Budget {
                    general: inline_budget_limit().saturating_sub(plan.general),
                    small: inline_small_total().saturating_sub(plan.small),
                }
            } else {
                Budget {
                    general: if engine.config.fast_inline {
                        rockjumper_jit::fast_inline().1
                    } else {
                        0
                    },
                    small: 0,
                }
            });
        builder.plan = std::rc::Rc::clone(&plan);
        builder.graph.catches_in_place = plan.caught;
        builder.plan_node = (tier == rockjumper_jit::CompilationTier::Peak).then_some(0);
        builder
    };
    // The Fast tier peels its loops only where no optimizing tier follows, and no step budget
    // counts the first turn it takes out of the loop.
    let peel = tier == rockjumper_jit::CompilationTier::Fast
        && engine.config.compiler_policy == rockjumper_jit::CompilationTier::Fast
        && !engine.counted
        && !once
        && uses.generator.is_none()
        && peeling_on();
    let mut builder = configured(peel);
    let mut built = builder.run();
    if built.is_ok() && !builder.peels_held() {
        builder = configured(false);
        built = builder.run();
    }
    *refused_inline = builder.refused_inline;
    built?;
    builder.graph.inlined =
        inline_budget_limit().saturating_sub(builder.inline_budget.get().general) as u32;
    // The carried values that have lost a bet (`Graph::lost_locals`), of this body and of every
    // callee written out in it, whose phis stay as built.
    let mut bodies: Vec<u32> = Vec::new();
    for node in &builder.graph.nodes {
        if bodies.last() != Some(&node.bet.0) && !bodies.contains(&node.bet.0) {
            bodies.push(node.bet.0);
        }
    }
    // One walk of each body's losses, on a worker each is a read of the copies made at the request.
    for &held in &bodies {
        for (&site, lost) in engine
            .jit
            .lost(CodeId::from_raw(held))
            .into_iter()
            .flatten()
        {
            if site.is_local() {
                if lost.bits & Failed::NUMBER.0 != 0 {
                    builder
                        .graph
                        .lost_locals
                        .insert((held, site), Repr::Float64);
                } else if lost.bits & Failed::INT32.0 != 0 {
                    builder.graph.lost_locals.insert((held, site), Repr::Int32);
                }
            } else if lost.bits & Failed::INT32.0 != 0 {
                builder.graph.lost_ints.insert((held, site));
                if lost.again > 0 {
                    builder.graph.lost_integers.insert((held, site));
                }
            }
        }
    }
    // The validity checks, numbered where the body holds a slot as a constant, taken out where it
    // holds none.
    if let Some(body) = builder.validity {
        for &(_, node) in &builder.checks {
            builder.graph.node_mut(node).op = Op::CheckValid { body };
        }
    } else {
        let mut checks = std::mem::take(&mut builder.checks);
        checks.sort_unstable();
        for group in checks.chunk_by(|a, b| a.0 == b.0) {
            builder
                .graph
                .at_mut(group[0].0)
                .nodes
                .retain(|held| group.binary_search_by(|&(_, node)| node.cmp(held)).is_err());
            for &(_, node) in group {
                builder.graph.deopt_frame.remove(&node);
            }
        }
    }
    builder.graph.validity = builder.validity;
    Ok(builder.graph)
}

/// Whether a function's closed-over scopes hold only bindings that never change.
///
/// A body built for the function keeps these alive, so a scope with a `let` would leak.
fn holds_only_constants(
    engine: super::view::View<'_>,
    mut scope: crate::heap::scope::ScopeId,
) -> bool {
    while scope.is_some() && scope != engine.realm.global_scope {
        let held = engine.scopes.get(scope);
        // A script's own lexical scope, which lives as long as the realm whatever its code holds.
        if held.info().names.iter().any(|name| {
            engine
                .realm
                .global_lexicals
                .get(name)
                .is_some_and(|&(lexical, _)| lexical == scope)
        }) {
            return true;
        }
        if !held.extra().is_empty() || held.object.is_some() {
            return false;
        }
        // A slot no closure names is kept only if it holds a function, a private name or nothing.
        for (index, &value) in held.values.iter().enumerate() {
            let name = held
                .info()
                .names
                .get(index)
                .copied()
                .unwrap_or(crate::heap::string::StringId::NONE);
            if name != crate::heap::string::StringId::NONE
                && !held
                    .info()
                    .immutable
                    .iter()
                    .any(|&(fixed, _)| fixed == name)
            {
                return false;
            }
            if name == crate::heap::string::StringId::NONE
                && value.is_object()
                && !matches!(
                    *engine
                        .objects
                        .get(crate::heap::object::ObjectId::from_raw(value.as_handle()))
                        .data(),
                    crate::heap::object::ObjectData::Function { .. }
                )
            {
                return false;
            }
        }
        scope = held.parent;
    }
    true
}

/// Whether a body stops and is resumed, a generator's or an async function's.
fn suspends(code: &Code) -> bool {
    code.flags
        .intersects(crate::bytecode::CodeFlags::GENERATOR.union(crate::bytecode::CodeFlags::ASYNC))
}

/// Whether a call enters the body compiled, which then makes its own generator.
///
/// Only a generator whose body begins with its `GeneratorStart`.
pub(super) fn makes_its_generator(code: &Code) -> bool {
    code.flags.contains(crate::bytecode::CodeFlags::GENERATOR)
        && matches!(
            code.instrs.get(code.entry as usize),
            Some(Instr::GeneratorStart)
        )
}

/// What the builder works out about a body before building it.
///
/// Kept on the body ([`Code::analysis`](crate::bytecode::Code)), since its instructions never
/// change.
pub(crate) struct Analysis {
    shape: Shape,
    uses: Uses,
    liveness: Liveness,
    /// Every instruction whose last micro is a call or a `new`, the sites [`plan`] weighs.
    ///
    /// [`plan`]: super::plan
    calls: Vec<Calling>,
}

/// A site [`plan`] weighs.
///
/// [`plan`]: super::plan
pub(super) struct Calling {
    pub(super) at: Pc,
    /// Whether it is a `new`.
    pub(super) constructing: bool,
    /// Whether arithmetic only numbers take makes an argument or takes the answer ([`numbers_at`]).
    pub(super) numeric: bool,
    /// The additions that do, numbers' where their feedback saw no string.
    pub(super) adds: smallvec::SmallVec<[Pc; 2]>,
    /// Whether it is a `for…of` step's call of `next`, which leaves no loop.
    pub(super) step: bool,
}

/// Whether the `IteratorNext` at `at` is followed by its paired `IteratorStep`.
fn paired_at(code: &Code, at: usize, target: Pc) -> bool {
    matches!(code.instrs.get(at + 1), Some(&Instr::IteratorStep(held)) if held == target)
}

impl Analysis {
    /// The analysis of a body entered at its start, or, for a script, at `root`.
    pub(super) fn of(code: &Code, root: Option<Pc>) -> Result<Self, Refusal> {
        // The liveness is a word for each 64 locals at every instruction, and a body with both
        // many locals and many instructions would take their product.
        let words = (code.locals as usize).div_ceil(64).max(1);
        if code.instrs.len().saturating_mul(words) > LIVENESS_MOST {
            refuse!("a body whose locals at each instruction take too much to follow");
        }
        let shape = shape_of(code, root)?;
        let mut uses = uses_of(code);
        uses.rest = forwarded_rest(code, &shape);
        let liveness = Liveness::of(code, &shape);
        let mut starts = vec![false; code.instrs.len()];
        for &(start, _) in &shape.order {
            starts[start as usize] = true;
        }
        let calls = code
            .instrs
            .iter()
            .enumerate()
            .filter_map(|(at, &instr)| {
                let step = matches!(decode(instr).last(), Some(&Micro::IteratorNext { .. }));
                let constructing = match decode(instr).last() {
                    // A spread call or `f.apply(t, arguments)` is a call the builder can lay out in
                    // place.
                    Some(
                        Micro::Call { .. }
                        | Micro::CallSpread
                        | Micro::CallArguments
                        | Micro::ReflectArguments,
                    ) => false,
                    Some(Micro::New { .. } | Micro::NewSpread) => true,
                    // A `for…of` step, which calls a program's own `next` as a call does.
                    Some(&Micro::IteratorNext { target }) if paired_at(code, at, target) => false,
                    _ => return None,
                };
                let (numeric, adds) = numbers_at(code, &starts, at);
                Some(Calling {
                    at: at as Pc,
                    constructing,
                    numeric,
                    adds,
                    step,
                })
            })
            .collect();
        Ok(Self {
            shape,
            uses,
            liveness,
            calls,
        })
    }

    /// The instructions that call, in order.
    pub(super) fn calls(&self) -> &[Calling] {
        &self.calls
    }
}

/// The arithmetic beside the call at `at` in its block.
///
/// Whether it takes only numbers, and the additions whose feedback saw no string.
fn numbers_at(code: &Code, starts: &[bool], at: usize) -> (bool, smallvec::SmallVec<[Pc; 2]>) {
    // Past this many micros either way the walk gives up, an argument made that far back is a long
    // expression, not arithmetic.
    const STEPS: usize = 32;
    let mut numeric = false;
    let mut adds = smallvec::SmallVec::new();
    let mut note = |micro: Micro, pc: usize| match micro {
        Micro::Binary(Binary::Add) => adds.push(pc as Pc),
        Micro::Binary(_) | Micro::Unary(Unary::Neg | Unary::BitNot | Unary::Inc | Unary::Dec) => {
            numeric = true;
        }
        _ => {}
    };
    let mut micros = decode(code.instrs[at]);
    // The arguments, the call's top slots, each made by the last micro before it that pushed it.
    let mut wanted: smallvec::SmallVec<[u32; 8]> = match micros.last() {
        Some(&Micro::Call { argc } | &Micro::New { argc }) => (0..argc).collect(),
        _ => smallvec::SmallVec::new(),
    };
    let (mut pc, mut n, mut steps) = (at, micros.len() - 1, 0);
    while !wanted.is_empty() && steps < STEPS {
        if n == 0 {
            if starts[pc] || pc == 0 {
                break;
            }
            pc -= 1;
            micros = decode(code.instrs[pc]);
            n = micros.len();
            continue;
        }
        n -= 1;
        steps += 1;
        let micro = micros[n];
        let (pops, pushes) = micro.effect();
        wanted.retain(|slot| {
            if *slot < pushes {
                note(micro, pc);
                return false;
            }
            *slot = *slot - pushes + pops;
            true
        });
    }
    // The answer, on top after the call, until a micro takes it.
    let (mut pc, mut slot, mut steps) = (at + 1, 0, 0);
    'answer: while pc < code.instrs.len() && !starts[pc] && steps < STEPS {
        for micro in decode(code.instrs[pc]) {
            steps += 1;
            let (pops, pushes) = micro.effect();
            if slot < pops {
                note(micro, pc);
                break 'answer;
            }
            slot = slot - pops + pushes;
            if micro.ends() || micro.target().is_some() {
                break 'answer;
            }
        }
        pc += 1;
    }
    (numeric, adds)
}

impl std::fmt::Debug for Analysis {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Analysis")
            .field("instructions", &self.shape.depth.len())
            .finish_non_exhaustive()
    }
}

/// A body's analysis, worked out once and kept on the body, a refusal too.
///
/// # Errors
/// Why the body cannot be built.
pub(super) fn analysis_of(code: &Code) -> Result<&Analysis, Refusal> {
    // On the bytecode's tables, which a copy of the body for another realm shares, so it is worked
    // out once for every realm.
    code.tables
        .0
        .analysis
        .get_or_init(|| std::rc::Rc::new(Analysis::of(code, None)))
        .as_ref()
        .as_ref()
        .map_err(Clone::clone)
}

/// Which of the activation's own values the body reads.
fn uses_of(code: &Code) -> Uses {
    let (mut this, mut depth, mut arguments) = (false, 0usize, false);
    for &instr in &code.instrs {
        for micro in decode(instr) {
            match micro {
                Micro::This | Micro::BindThis => this = true,
                Micro::GetArguments
                | Micro::SetArguments
                | Micro::CallArguments
                | Micro::ReflectArguments => {
                    arguments = true;
                }
                // Every walk out starts at the closed-over scope, further walks made where needed.
                Micro::Var { .. }
                | Micro::Import { .. }
                | Micro::SetVar { .. }
                | Micro::Name { .. }
                | Micro::PushScope { .. }
                | Micro::CopyScope
                | Micro::Closure { .. }
                | Micro::MakeClassPair => depth = 1,
                _ => {}
            }
        }
    }

    let this_at = this.then_some(ARGC + 1);
    let scopes_at = ARGC + 1 + usize::from(this);
    let generator = suspends(code).then_some(scopes_at + depth);
    let arguments = arguments.then_some(scopes_at + depth + usize::from(generator.is_some()));
    Uses {
        this: this_at,
        scopes: depth,
        scopes_at,
        generator,
        arguments,
        rest: None,
    }
}

/// A way into the body, its activation values and locals.
///
/// A body that runs `once` puts the frame's scope in the closed-over scope's place.
#[expect(
    clippy::too_many_arguments,
    reason = "the block it builds into, and the plain facts about the body that decide its shape"
)]
fn prologue(
    graph: &mut Graph,
    block: BlockId,
    code: &Code,
    uses: Uses,
    osr: bool,
    strict: bool,
    global: u32,
    once: bool,
) -> Frame {
    let at = code.entry;
    let add = |graph: &mut Graph, op: Op, inputs: Vec<NodeId>, repr: Repr, ty: Type| {
        let node = graph.add(op, inputs, repr, ty, at);
        graph.at_mut(block).nodes.push(node);
        node
    };
    let callee = add(
        graph,
        Op::LoadCallee,
        Vec::new(),
        Repr::Tagged,
        Type::Object,
    );
    let new_target = add(graph, Op::NewTarget, Vec::new(), Repr::Tagged, Type::Any);
    let argc = add(
        graph,
        Op::ArgumentCount,
        Vec::new(),
        Repr::Int32,
        Type::Int32,
    );
    let locals: Vec<NodeId> = if osr {
        let frame = add(graph, Op::OsrFrame, Vec::new(), Repr::Address, Type::Any);
        (0..code.locals)
            .map(|slot| {
                add(
                    graph,
                    Op::FrameLoad { slot },
                    vec![frame],
                    Repr::Tagged,
                    Type::Any,
                )
            })
            .collect()
    } else {
        let undefined = add(
            graph,
            Op::Constant(UNDEFINED),
            Vec::new(),
            Repr::Tagged,
            Type::Undefined,
        );
        let parameters = code.param_count.min(code.locals);
        (0..code.locals)
            .map(|slot| {
                if slot < parameters {
                    add(
                        graph,
                        Op::Parameter(slot),
                        vec![argc],
                        Repr::Tagged,
                        Type::Any,
                    )
                } else {
                    undefined
                }
            })
            .collect()
    };
    let mut special = vec![callee, new_target, argc];
    if uses.this.is_some() {
        let receiver = add(graph, Op::Receiver, Vec::new(), Repr::Tagged, Type::Any);
        let this = if strict {
            receiver
        } else {
            add(
                graph,
                Op::CoerceThis { global },
                vec![receiver],
                Repr::Tagged,
                Type::Object,
            )
        };
        special.push(this);
    }
    if uses.scopes > 0 {
        let scope = if once {
            add(
                graph,
                Op::Constant(UNDEFINED),
                Vec::new(),
                Repr::Tagged,
                Type::Undefined,
            )
        } else {
            add(
                graph,
                Op::ClosureScope,
                vec![callee],
                Repr::Tagged,
                Type::Any,
            )
        };
        special.push(scope);
    }
    // The generator a resume entered for. The ordinary entry is never taken by one.
    if uses.generator.is_some() {
        let generator = if osr {
            add(
                graph,
                Op::OsrGenerator,
                Vec::new(),
                Repr::Tagged,
                Type::Object,
            )
        } else {
            add(
                graph,
                Op::Constant(UNDEFINED),
                Vec::new(),
                Repr::Tagged,
                Type::Undefined,
            )
        };
        special.push(generator);
    }
    // No `arguments` object yet on an ordinary entry, the hole, until the body first asks for it,
    // and the interpreter frame's, made or not, on the way in at a loop's header or a resume.
    if uses.arguments.is_some() {
        let held = if osr {
            add(graph, Op::OsrArguments, Vec::new(), Repr::Tagged, Type::Any)
        } else {
            add(
                graph,
                Op::Constant(EMPTY_BITS),
                Vec::new(),
                Repr::Tagged,
                Type::Any,
            )
        };
        special.push(held);
    }
    Frame {
        locals,
        stack: Vec::new(),
        special,
        pushed: Vec::new(),
    }
}

/// How many blocks a compiled body may have.
///
/// The passes after the builder grow faster than the body, so a huge `switch` stays interpreted.
const MAX_BLOCKS: usize = 8192;

/// The body's shape, or what a loop entry of a body run once reaches.
///
/// From the ordinary entry `for (…) {}` jumps to its condition first, which makes it the header.
fn shape_of(code: &Code, root: Option<Pc>) -> Result<Shape, Refusal> {
    // A `catch` the body runs itself where its handlers can be built. Otherwise a throw hands the
    // frame to the interpreter.
    let suspends = code
        .flags
        .intersects(crate::bytecode::CodeFlags::GENERATOR.union(crate::bytecode::CodeFlags::ASYNC));
    if !suspends
        && code
            .handlers
            .iter()
            .any(|handler| handler.catch != u32::MAX)
        && let Ok(shape) = shape_with(code, root, true)
    {
        return Ok(shape);
    }
    shape_with(code, root, false)
}

/// Where a throw from a call, or a `throw` itself, inside a `try` with a `catch` lands.
fn caught_at(code: &Code, at: Pc) -> Option<&crate::bytecode::Handler> {
    let handler = code.handler_at(at).filter(|handler| {
        handler.catch != u32::MAX && (handler.catch as usize) < code.instrs.len()
    })?;
    decode(code.instrs[at as usize])
        .iter()
        .any(|micro| matches!(micro, Micro::Call { .. } | Micro::Throw))
        .then_some(handler)
}

/// Whether `code` is a script's, a module's or an `eval`'s own code, which runs once.
pub(super) fn runs_once(code: &Code) -> bool {
    use crate::bytecode::CodeFlags as F;
    code.flags
        .intersects(F::SCRIPT.union(F::MODULE).union(F::EVAL))
}

fn shape_with(code: &Code, root: Option<Pc>, handlers: bool) -> Result<Shape, Refusal> {
    let once = runs_once(code);
    let count = code.instrs.len();
    let mut depth: Vec<Option<u32>> = vec![None; count];
    let mut starts = vec![false; count + 1];
    let mut headers = vec![false; count];
    let entry = code.entry as usize;
    if entry >= count {
        refuse!("a body with no instructions");
    }
    depth[entry] = Some(0);
    starts[entry] = true;
    // How many scopes the body has opened at each instruction, which a resume's entry rebuilds.
    let mut scopes: Vec<u32> = vec![0; count];
    let mut resumes: Vec<(Pc, u32, u32)> = Vec::new();
    let mut pending = vec![entry];
    // The handlers' entries, walked once everything else is, what is reached only then is reached
    // only by a throw.
    let mut thrown: Vec<(usize, u32, u32)> = Vec::new();
    let mut plain: Option<Vec<bool>> = None;
    loop {
        if pending.is_empty() && plain.is_none() {
            plain = Some(depth.iter().map(Option::is_some).collect());
            for (next, carried, opened) in std::mem::take(&mut thrown) {
                match depth[next] {
                    Some(before) if before != carried => {
                        refuse!("two ways into {next} with different stacks")
                    }
                    Some(_) => {}
                    None => {
                        depth[next] = Some(carried);
                        scopes[next] = opened;
                        pending.push(next);
                    }
                }
            }
        }
        let Some(at) = pending.pop() else { break };
        {
            let mut held = i64::from(depth[at].expect("only reached with a depth"));
            let mut open = i64::from(scopes[at]);
            let micros = decode(code.instrs[at]);
            let mut jump: Option<(Pc, i64)> = None;
            let mut falls = true;
            let mut stops: Option<u8> = None;
            let mut switches = false;
            for (n, &micro) in micros.iter().enumerate() {
                // A script built from a loop header needs only stack effects of what only its entry
                // runs.
                if let Micro::Generic { instr, pops, .. } = micro
                    && (!once || pops == u8::MAX)
                {
                    refuse!("an instruction this compiler does not take yet: {instr:?}");
                }
                let (pops, pushes) = micro.effect();
                if held < i64::from(pops) {
                    refuse!("the stack goes below the floor at {at}");
                }
                if let Some(target) = micro.target() {
                    if n + 1 != micros.len() {
                        refuse!("a jump in the middle of an instruction at {at}");
                    }
                    jump = Some((target, held + i64::from(micro.taken_delta())));
                }
                match micro {
                    Micro::PushScope { .. } => open += 1,
                    Micro::PopScope => open -= 1,
                    Micro::Suspend { kind } => stops = Some(kind),
                    Micro::Switch { .. } | Micro::IteratorSkip => switches = true,
                    _ => {}
                }
                held = held - i64::from(pops) + i64::from(pushes);
                if micro.ends() {
                    falls = false;
                }
            }
            let mut successors: Vec<(usize, i64)> = Vec::with_capacity(2);
            if let Some((target, carried)) = jump {
                successors.push((target as usize, carried));
                starts[target as usize] = true;
                if target as usize <= at {
                    headers[target as usize] = true;
                }
            }
            if falls {
                successors.push((at + 1, held));
            }
            // A stop is left, and the instruction after it entered by a resume, with what the
            // resume sends on top of the stack the stop left.
            if let Some(kind) = stops {
                let carried = held + i64::from(super::decode::Suspend::sends(kind));
                let resumed = u32::try_from(carried)
                    .map_err(|error| format!("a negative stack ({error})"))?;
                let opened = u32::try_from(open)
                    .map_err(|error| format!("a scope closed that was not open ({error})"))?;
                resumes.push((at as Pc + 1, resumed, opened));
                successors.push((at + 1, carried));
            }
            // A switch and a skipped step end their block, and what follows starts a block of its
            // own.
            if jump.is_some() || !falls || switches {
                starts[at + 1] = true;
            }
            let open = u32::try_from(open)
                .map_err(|error| format!("a scope closed that was not open at {at} ({error})"))?;
            if handlers && let Some(handler) = caught_at(code, at as Pc) {
                let (next, carried) = (handler.catch as usize, handler.stack_depth + 1);
                starts[next] = true;
                if plain.is_none() {
                    thrown.push((next, carried, handler.scope_depth));
                } else {
                    match depth[next] {
                        Some(before) if before != carried => {
                            refuse!("two ways into {next} with different stacks")
                        }
                        Some(_) => {}
                        None => {
                            depth[next] = Some(carried);
                            scopes[next] = handler.scope_depth;
                            pending.push(next);
                        }
                    }
                }
            }
            for (next, carried) in successors {
                if next >= count {
                    refuse!("control leaves the body at {at}");
                }
                let carried = u32::try_from(carried)
                    .map_err(|error| format!("a negative stack at {next} ({error})"))?;
                match depth[next] {
                    Some(before) if before != carried => {
                        refuse!("two ways into {next} with different stacks")
                    }
                    Some(_) => {}
                    None => {
                        depth[next] = Some(carried);
                        scopes[next] = open;
                        pending.push(next);
                    }
                }
            }
        }
    }
    let plain = plain.unwrap_or_else(|| depth.iter().map(Option::is_some).collect());
    let thrown_only: Vec<bool> = depth
        .iter()
        .zip(&plain)
        .map(|(reached, &plain)| reached.is_some() && !plain)
        .collect();
    // The blocks, and where each goes.
    let mut blocks: Vec<(usize, usize)> = Vec::new();
    let mut index_of = vec![usize::MAX; count + 1];
    let mut at = entry;
    while at < count {
        if depth[at].is_none() {
            at += 1;
            continue;
        }
        let start = at;
        at += 1;
        while at < count && !starts[at] && depth[at].is_some() {
            at += 1;
        }
        index_of[start] = blocks.len();
        blocks.push((start, at));
    }
    if blocks.len() > MAX_BLOCKS {
        refuse!(
            "a body of {} blocks, past the {MAX_BLOCKS} this compiler takes",
            blocks.len()
        );
    }
    // Where a throw from each block lands, worked out once, the walk below asks a block's ways on
    // at every step it takes from it.
    let thrown_to: Vec<smallvec::SmallVec<[usize; 1]>> = blocks
        .iter()
        .map(|&(start, end)| {
            if !handlers {
                return smallvec::SmallVec::new();
            }
            let mut to: smallvec::SmallVec<[usize; 1]> = (start..end)
                .filter_map(|at| caught_at(code, at as Pc))
                .map(|handler| handler.catch as usize)
                .collect();
            to.dedup();
            to
        })
        .collect();
    let successors = |&(start, end): &(usize, usize)| -> Vec<usize> {
        let micros = decode(code.instrs[end - 1]);
        let mut held = Vec::with_capacity(2);
        if handlers
            && let Some(&block) = index_of.get(start)
            && block != usize::MAX
        {
            held.extend_from_slice(&thrown_to[block]);
        }
        if let Some(target) = micros.last().and_then(|micro| micro.target()) {
            held.push(target as usize);
        }
        if !micros.last().is_some_and(|micro| micro.ends()) && end < count {
            held.push(end);
        }
        held
    };
    // Reverse postorder from the entry, and from every resume, which nothing else reaches, by an
    // explicit stack.
    let mut post: Vec<usize> = Vec::with_capacity(blocks.len());
    let mut seen = vec![false; blocks.len()];
    let first = root.map_or(0, |at| index_of[at as usize]);
    let roots =
        std::iter::once(first).chain(resumes.iter().map(|&(at, _, _)| index_of[at as usize]));
    for root in roots {
        if root == usize::MAX || seen[root] {
            continue;
        }
        let mut stack: Vec<(usize, usize)> = vec![(root, 0)];
        seen[root] = true;
        while let Some(&mut (block, ref mut next)) = stack.last_mut() {
            let targets = successors(&blocks[block]);
            if let Some(&target) = targets.get(*next) {
                *next += 1;
                let target = index_of[target];
                if target != usize::MAX && !seen[target] {
                    seen[target] = true;
                    stack.push((target, 0));
                }
            } else {
                post.push(block);
                stack.pop();
            }
        }
    }
    post.reverse();
    let mut rank = vec![usize::MAX; blocks.len()];
    for (at, &block) in post.iter().enumerate() {
        rank[block] = at;
    }
    let mut headers = vec![false; count + 1];
    let mut turns = false;
    for &block in &post {
        for target in successors(&blocks[block]) {
            let target_block = index_of[target];
            if target_block != usize::MAX && rank[target_block] <= rank[block] {
                headers[target] = true;
                turns = true;
            }
        }
    }
    let order = post
        .iter()
        .map(|&block| (blocks[block].0 as Pc, blocks[block].1 as Pc))
        .collect();
    let mut entered = vec![false; blocks.len()];
    for root in
        std::iter::once(first).chain(resumes.iter().map(|&(at, _, _)| index_of[at as usize]))
    {
        if let Some(entered) = entered.get_mut(root) {
            *entered = true;
        }
    }
    // Most bodies have no loop, and nothing to work out.
    let loops = if turns {
        closed_loops(code, &blocks, &post, &rank, &entered, |block| {
            successors(&blocks[block])
                .into_iter()
                .map(|target| index_of[target])
                .filter(|&target| target != usize::MAX)
                .collect()
        })
    } else {
        BTreeMap::new()
    };
    Ok(Shape {
        order,
        headers,
        depth,
        resumes,
        thrown_only,
        loops,
    })
}

struct Builder<'a> {
    engine: super::view::View<'a>,
    id: CodeId,
    /// The body this one is built into, itself where it is no callee written out in another.
    root: CodeId,
    code: &'a Code,
    /// What the body has seen ([`View::feedback`]).
    ///
    /// [`View::feedback`]: super::view::View::feedback
    fb: &'a dyn crate::bytecode::Feedback,
    shape: &'a Shape,
    /// The body's validity byte, taken the first time it holds a slot as a constant.
    validity: Option<u32>,
    /// The byte its request was given, to take ([`Builder::validity_byte`]).
    offered: Option<u32>,
    /// A body that has not settled after `jit::GENERIC_AFTER` compiles stops betting on layouts.
    ///
    /// Every named access goes through the shared table, and callees written in do the same.
    generic: bool,
    /// The validity checks laid down, kept if the body holds anything and removed if not.
    checks: Vec<(BlockId, NodeId)>,
    /// Blocks a call ended the block before, their first instruction checks.
    check_blocks: BTreeSet<BlockId>,
    /// Whether this instruction may have run a program, the only way a validity byte changes.
    ran: bool,
    liveness: &'a Liveness,
    graph: Graph,
    /// The block beginning at each instruction, made the first time an edge reaches it.
    blocks: Vec<Option<BlockId>>,
    /// The frames arriving at a block not yet begun, one per predecessor, in order.
    arriving: BTreeMap<BlockId, Vec<Frame>>,
    /// A loop header's phis and their frame positions, for the back edges to fill.
    header_phis: BTreeMap<BlockId, Vec<(usize, NodeId)>>,
    /// What a branch decided of an object's layouts on each edge ([`Builder::decides`]).
    decided: BTreeMap<(BlockId, BlockId), (Held, Layouts)>,
    /// The loops still to be written out once before themselves, by header.
    peel_loops: BTreeMap<Pc, PeelLoop>,
    /// The one being written out now.
    peeling: Option<Peeling>,
    /// The block the peeled turn's header begins in, for [`Builder::begin`] to take.
    peel_begin: Option<BlockId>,
    /// The headers of peeled loops, with what their first turn did.
    peeled: BTreeMap<BlockId, rockjumper_jit::opt::effects::Effects>,
    /// What each peeled header began knowing, which every way round must keep.
    assumed: Vec<(BlockId, Known)>,
    /// The back edges whose poll waits for the terminator, so two edges share one.
    poll_edges: Vec<(BlockId, BlockId, Frame)>,
    /// A body that runs once, a script's own code, built from its loop entry.
    ///
    /// Its ordinary entry returns `undefined`, and what only that entry reaches is not built.
    once: bool,
    /// The block being filled, or `None` where the walk is in code nothing reaches.
    current: Option<BlockId>,
    frame: Frame,
    /// The frame at the start of the instruction being built, what a deopt resumes with.
    before: Frame,
    /// The instruction being built.
    at: Pc,
    /// Whether the instruction has done something visible, after which it may not deopt.
    effected: bool,
    /// Whether the instruction is a `f.call(t, …)` made the call of `f` it is.
    unwrapped: bool,
    /// The function a rewritten call calls, a bound function's target or what `apply` calls.
    ///
    /// The site's feedback does not name it, so [`Builder::sole_callee`] is told this one.
    rewritten: Option<u32>,
    /// The one function this body is built for, checked at every way in.
    ///
    /// Its closure scope is where variables are read from, which a phi at a loop header would hide.
    closure: Option<crate::heap::object::ObjectId>,
    /// A requested function the body is not built for, since its scopes may leak.
    ///
    /// Only what every function of the body shares is used.
    requested: Option<crate::heap::object::ObjectId>,
    /// The function whose scope every function of the body likely has ([`Builder::bet_scope`]).
    asked: Option<crate::heap::object::ObjectId>,
    /// The closure a callee written out is where the site that wrote it out called no other, by
    /// the node that holds it.
    ///
    /// Only a hint, what its scopes held at the build, which nothing relies on unchecked
    /// ([`Builder::peeked`]). No constant of it is kept, so nothing holds it alive.
    hint: Option<(NodeId, crate::heap::object::ObjectId)>,
    /// The function a read of the hinted closure's scope found, by the read's node.
    ///
    /// Where the node is called, the call is written out as that function's body behind a check of
    /// the body ([`Builder::inline_targets`]).
    peeked: rustc_hash::FxHashMap<NodeId, u32>,
    /// Whether the micro being built is its instruction's last.
    last_micro: bool,
    /// Whether every later micro of the instruction only moves values on the stack.
    only_moves_after: bool,
    /// Whether the instruction, a `GetGlobalPropForCall` whose global getter was written out, is
    /// past that getter, so that a hand-back carries on halfway ([`special::HALFWAY`]).
    halfway: bool,
    /// Which micro of its instruction is being built ([`Builder::answer_dropped`]).
    micro_at: usize,
    /// Building the non-proxy arm of a read site split on proxies ([`Builder::split_proxy_get`]).
    proxy_split: bool,
    /// Whether the read being built is the arm of a getter's split that is no getter's
    /// ([`Builder::getters_among_cases`]), where the lines beside the getters' are its cases.
    getter_split: bool,
    /// Whether the body only reads `arguments`' length and elements ([`arguments_read_only`]).
    ///
    /// The caller's words are then the elements on every path, so nothing makes the object.
    arguments_read_only: bool,
    /// The local a read-only `arguments` is put in, `var a = arguments`.
    arguments_alias: Option<u32>,
    /// The last instruction answered by the one before it and not built.
    answered: Option<Pc>,
    /// The `IteratorStep`s already done by the `IteratorNext` before them.
    stepped: Vec<Pc>,
    /// Where the block being built ends, what an instruction may answer for is in it.
    block_end: Pc,
    /// Whether a bet followed an effect in one instruction, which refuses the body.
    unresumable: Option<String>,
    /// Why the body cannot be built, found where no `Err` can be answered from.
    later: Option<Refusal>,
    uses: Uses,
    /// Where a derived constructor binds a `this` kept in a scope, that scope's place among
    /// [`Frame::pushed`] and its slot, so that what the constructor answers is read from there.
    this_slot: Option<(usize, u32)>,
    /// The loop header an entry from the interpreter lands at.
    osr: Option<Osr>,
    /// What is known here and at the end of every block so far.
    known: Known,
    ends: BTreeMap<BlockId, Known>,
    /// The literal arrays this body makes, which nothing else sees while they are filled.
    literals: BTreeSet<NodeId>,
    /// The reads of a binding that only ever holds one body's closures, with their scopes.
    ///
    /// An inlined call of one checks nothing about its callee, since nothing writes the slot.
    fixed_functions: BTreeMap<NodeId, NodeId>,
    /// What has been appended to each of [`Builder::literals`] while every value is known.
    appended: BTreeMap<NodeId, Vec<NodeId>>,
    /// Where the body's entry would count calls, until a loop entry shows the cost.
    uncounted_entry: Option<(BlockId, Pc, Frame)>,
    /// Whether the entry at a loop cost the body a constant ([`Builder::entry_cost_a_constant`]).
    entry_cost: bool,
    /// A spread list a forwarded rest parameter ends, and where the rest begins.
    forwarded_tail: Option<(NodeId, u32)>,
    /// Whether the next call is the `f.apply(t, arguments)` of an inlined callee.
    ///
    /// Its target is paid from the small budget up to three times the small size.
    forwarding: std::cell::Cell<bool>,
    /// That [`Builder::fits_as`] let such a target in, for [`Builder::inline_into`] to charge.
    forwarded_small: std::cell::Cell<bool>,
    /// Arrays only their destructuring's iterator holds, and their elements.
    private_lists: BTreeMap<NodeId, Vec<NodeId>>,
    /// The constants made in the block being filled, by their bits.
    constants: BTreeMap<u64, NodeId>,
    /// The constant-index bounds checks of the block being filled ([`Builder::strengthen_bounds`]).
    block_bounds: Vec<(NodeId, NodeId, i32, bool)>,
    /// Where the engine's shared table of layout-and-name answers is ([`Op::LoadMegamorphic`]).
    table: u64,
    /// The name each property read read, by the node it answered.
    named: BTreeMap<NodeId, PropertyKey>,
    /// Where this body is a callee written out in place in another's graph, see [`Inline`].
    inline: Option<Inline>,
    /// A callee that could not be built, which the engine leaves a call next time.
    refused_inline: Option<CodeId>,
    /// The element classes a twin about to be inlined is built for.
    twin_to_come: Option<u8>,
    /// The answer of an inlined async callee, for the `await` right after its call.
    awaited_answer: Option<NodeId>,
    /// For a twin's body, the classes its element sites bet on.
    twin_classes: Option<u8>,
    /// How many more instructions this compile may inline, shared by every callee.
    inline_budget: std::rc::Rc<std::cell::Cell<Budget>>,
    /// Which callees the compile inlines, and this body's node in that plan.
    plan: std::rc::Rc<Plan>,
    plan_node: Option<u32>,
}

/// What a call site may be written out in place as.
#[derive(Debug)]
enum Inlining {
    None,
    One(CodeId),
    /// Each body written out behind a callee test, `every` where the site met no other.
    Many {
        targets: Vec<CodeId>,
        every: bool,
    },
    /// The body leaves at a call of a known callee the site has never called.
    Leave,
}

/// What a compile may still inline, the general budget and the small callees' one.
#[derive(Clone, Copy)]
struct Budget {
    general: usize,
    small: usize,
}

/// A callee written out in place.
///
/// A hand-back from inside it resumes two interpreter frames, the caller's and the callee's.
struct Inline {
    /// The words of the frames outside, ending with [`special::INLINED`].
    outer: Vec<(u32, NodeId)>,
    /// The arguments the caller passed.
    args: Vec<NodeId>,
    /// Whether a throw from here lands in a handler of a frame outside.
    catching: bool,
    /// The caller's handler a `throw` of this callee goes to, and the blocks that throw.
    throws_to: Option<crate::bytecode::Handler>,
    throws: Vec<BlockId>,
    /// The block each return goes to, and each return's value and block.
    join: BlockId,
    returns: Vec<(BlockId, NodeId)>,
    /// The bodies the inlining is inside, so a body is not written out inside itself.
    chain: Vec<CodeId>,
    /// The constructor, for a body written out in place of `new`. `None` for a call.
    new_target: Option<NodeId>,
}

/// Each way back from an inlined callee, its block, value and knowledge.
type Returns = Vec<(BlockId, NodeId, Known)>;

/// How many layouts a site that lost a layout bet may still be read for.
///
/// Only a site that keeps losing ([`feedback::given_up`]) uses the table.
const POLYMORPHIC_MOST: usize = 4;

/// Whether every case calls the same inherited getter.
fn shared_getter(cases: &[GetterCase]) -> bool {
    cases
        .iter()
        .all(|case| case.own.is_none() && case.function == cases[0].function)
}

/// One layout a getter site met, and the getter its prototypes answer with.
#[derive(Clone, Copy, Debug)]
struct GetterCase {
    /// The receiver's layout.
    shape: u32,
    /// The getter, a function object's id.
    function: u32,
    /// Its body.
    code: CodeId,
    /// For an own getter, its slot, checked to hold the function the site called.
    own: Option<u32>,
}

impl<'a> Builder<'a> {
    /// Whether every call stays a call ([`Config::inline`] off).
    ///
    /// [`Config::inline`]: crate::host::Config::inline
    fn no_inline(&self) -> bool {
        !self.engine.config.inline
            || (self.graph.tier == rockjumper_jit::CompilationTier::Fast
                && !self.engine.config.fast_inline)
    }

    fn new(
        engine: super::view::View<'a>,
        id: CodeId,
        code: &'a Code,
        shape: &'a Shape,
        liveness: &'a Liveness,
        uses: Uses,
        osr: Option<Osr>,
    ) -> Self {
        let mut graph = Graph {
            body: id.raw(),
            ..Graph::default()
        };
        let read_only = uses
            .arguments
            .and_then(|_| arguments_read_only(engine, code, shape, engine.feedback(id)));
        let entry = graph.block(code.entry);
        graph.parameters = code.param_count;
        graph.locals = code.locals;
        // A base class's constructor is run by `new` alone, and with the object it made for it.
        graph.fresh_receiver = osr.is_none()
            && code.flags.contains(crate::bytecode::CodeFlags::CONSTRUCTOR)
            && !code.flags.contains(crate::bytecode::CodeFlags::DERIVED);
        graph.class_constructor = code.flags.contains(crate::bytecode::CodeFlags::CONSTRUCTOR);
        // Keep the callee in the frame only for a plain sloppy body, the one kind a legacy
        // `f.caller` hands out (`builtins::function::legacy_caller`).
        graph.keep_callee = !code.flags.intersects(
            crate::bytecode::CodeFlags::STRICT
                .union(crate::bytecode::CodeFlags::GENERATOR)
                .union(crate::bytecode::CodeFlags::ASYNC),
        );
        graph.raw_doubles = crate::heap::object::raw_doubles();
        graph.array_layout = engine
            .shapes
            .array_root_of(engine.realm.array_prototype)
            .map(crate::heap::shape::ShapeId::raw);
        graph.plain_array = graph.array_layout.filter(|_| engine.jit.no_elements());
        graph.realm = Some(engine.realm_index);
        let literal = |key: &PropertyKey| match *key {
            PropertyKey::Name(name) => Some(name.raw()),
            _ => None,
        };
        graph.literal_names = match engine.realm.keys.literals.each_ref().map(literal) {
            [Some(undefined), Some(null), Some(yes), Some(no)] => Some([undefined, null, yes, no]),
            _ => None,
        };
        graph.resumed = uses.generator.map(|_| {
            if uses.arguments.is_some() {
                rockjumper_jit::opt::graph::Resumed::WithArguments
            } else {
                rockjumper_jit::opt::graph::Resumed::Bare
            }
        });
        // What a sloppy body's `undefined` receiver becomes, the realm's global `this`, fixed
        // before anything runs.
        let global = engine.realm.global_this.as_handle();
        let strict = code.flags.contains(crate::bytecode::CodeFlags::STRICT);
        let once = runs_once(code);
        let frame = prologue(&mut graph, entry, code, uses, false, strict, global, once);
        // Block 0 is the prologue alone, so a loop that starts the body can come back to its first
        // instruction with phis like any other header.
        let blocks = vec![None; code.instrs.len() + 1];
        Self {
            engine,
            id,
            root: id,
            code,
            fb: engine.feedback(id),
            shape,
            validity: None,
            offered: None,
            generic: false,
            checks: Vec::new(),
            check_blocks: BTreeSet::new(),
            ran: false,
            liveness,
            graph,
            blocks,
            arriving: BTreeMap::new(),
            header_phis: BTreeMap::new(),
            decided: BTreeMap::new(),
            peel_loops: BTreeMap::new(),
            peeling: None,
            peel_begin: None,
            peeled: BTreeMap::new(),
            assumed: Vec::new(),
            poll_edges: Vec::new(),
            once,
            current: Some(entry),
            before: frame.clone(),
            frame,
            at: code.entry,
            effected: false,
            unwrapped: false,
            rewritten: None,
            closure: None,
            requested: None,
            asked: None,
            hint: None,
            peeked: rustc_hash::FxHashMap::default(),
            last_micro: false,
            only_moves_after: false,
            halfway: false,
            micro_at: 0,
            proxy_split: false,
            getter_split: false,
            answered: None,
            stepped: Vec::new(),
            arguments_read_only: read_only.is_some(),
            arguments_alias: read_only.flatten(),
            block_end: 0,
            unresumable: None,
            later: None,
            this_slot: None,
            uses,
            osr,
            known: Known::default(),
            ends: BTreeMap::new(),
            literals: BTreeSet::new(),
            fixed_functions: BTreeMap::new(),
            appended: BTreeMap::new(),
            uncounted_entry: None,
            entry_cost: false,
            forwarded_tail: None,
            forwarding: std::cell::Cell::new(false),
            forwarded_small: std::cell::Cell::new(false),
            private_lists: BTreeMap::new(),
            constants: BTreeMap::new(),
            block_bounds: Vec::new(),
            table: 0,
            named: BTreeMap::new(),
            inline: None,
            refused_inline: None,
            twin_to_come: None,
            awaited_answer: None,
            twin_classes: None,
            inline_budget: std::rc::Rc::new(std::cell::Cell::new(Budget {
                general: inline_budget_limit(),
                small: inline_small_total(),
            })),
            plan: std::rc::Rc::default(),
            plan_node: None,
        }
    }

    fn run(&mut self) -> Result<(), Refusal> {
        // The prologue falls into the first instruction's block.
        let entry = self.code.entry;
        // The function the body is built for, checked on the way in, then it is the callee, and its
        // scope the one the body reads its variables from.
        if let Some(function) = self.closure {
            self.at = entry;
            self.before.clone_from(&self.frame);
            let wanted = self.constant(Value::object(function.raw()).bits());
            self.guarded(
                Op::CheckClosure { call: false },
                vec![self.frame.special[CALLEE], wanted],
                Repr::None,
                Type::Never,
            );
            self.frame.special[CALLEE] = wanted;
            if self.uses.scopes > 0 {
                let scope = self.add(Op::ClosureScope, vec![wanted], Repr::Tagged, Type::Any);
                self.frame.special[self.uses.scopes_at] = scope;
            }
        }
        if self.once {
            let undefined = self.add(
                Op::Constant(UNDEFINED),
                Vec::new(),
                Repr::Tagged,
                Type::Undefined,
            );
            self.end(End::Return(undefined));
        } else {
            let frame = self.frame.clone();
            let first = self.block_at(entry);
            // Invalid code leaves at its first instruction, not in the prologue, except a body
            // making its own generator, whose first instruction is that stop.
            if !makes_its_generator(self.code) {
                self.check_blocks.insert(first);
                self.poll_entry(first, &frame);
                if self.osr.is_some() && !self.entered_at_loop(false) {
                    self.uncounted_entry = self
                        .current
                        .map(|block| (block, self.graph.at(first).at, frame.clone()));
                }
            }
            self.edge(entry, frame);
            self.end(End::Goto(first));
        }
        // An entry from the interpreter at a loop header, a prologue of its own, whose locals are
        // the interpreter frame's, falling into the header as one more way in.
        if let Some(Osr {
            header,
            scopes,
            also,
        }) = self.osr
        {
            // Any block the interpreter's back edge lands on will do, the entry arrives there as
            // one more predecessor met with phis like any join.
            if !self.shape.order.iter().any(|&(start, _)| start == header) {
                refuse!("an entry at {header}, which begins no block");
            }
            let Some(depth) = self.shape.depth_at(header) else {
                refuse!("an entry at {header}, which nothing reaches");
            };
            self.enter_at(header, depth, scopes);
            // The other loop's entry where it is one. Where it is not, the body goes without it.
            if let Some((other, scopes)) = also
                && other != header
                && self.shape.order.iter().any(|&(start, _)| start == other)
                && let Some(depth) = self.shape.depth_at(other)
            {
                self.enter_at(other, depth, scopes);
            }
        }
        // A suspendable body is entered at every resume, each an entry like a loop header's.
        if self.uses.generator.is_some() {
            let start = self
                .code
                .flags
                .contains(crate::bytecode::CodeFlags::ASYNC)
                .then_some((self.code.entry, 0, 0));
            for (at, depth, scopes) in self.shape.resumes.clone().into_iter().chain(start) {
                if Some(at) == self.osr.map(|osr| osr.header) {
                    continue;
                }
                self.enter_at(at, depth, scopes);
            }
        }
        self.walk()?;
        self.count_calls_where_the_entry_cost();
        Ok(())
    }

    /// A way into the body at `at` from an interpreter frame.
    ///
    /// Its locals, `depth` operands and `scopes` come from the frame.
    fn enter_at(&mut self, at: Pc, depth: u32, scopes: u32) {
        let block = self.graph.block(at);
        let global = self.engine.realm.global_this.as_handle();
        let strict = self.code.flags.contains(crate::bytecode::CodeFlags::STRICT);
        self.frame = prologue(
            &mut self.graph,
            block,
            self.code,
            self.uses,
            true,
            strict,
            global,
            self.once,
        );
        // The scopes the body has opened by here, the outermost first as `PushScope` left them.
        if scopes > 0 || (self.once && self.uses.scopes > 0) {
            let innermost = self.graph.add(
                Op::OsrScope,
                Vec::new(),
                Repr::Tagged,
                Type::Any,
                self.code.entry,
            );
            self.graph.at_mut(block).nodes.push(innermost);
            let mut pushed = vec![innermost];
            for _ in 1..scopes {
                let inner = *pushed.last().expect("the innermost is there");
                let parent = self.graph.add(
                    Op::ParentScope,
                    vec![inner],
                    Repr::Tagged,
                    Type::Any,
                    self.code.entry,
                );
                self.graph.at_mut(block).nodes.push(parent);
                pushed.push(parent);
            }
            pushed.reverse();
            // A script closed over nothing, the scope it began in is the parent of the outermost
            // scope it has opened, or the frame's scope itself where it has opened none.
            if self.once && self.uses.scopes > 0 {
                let base = match pushed.first() {
                    Some(&outermost) if scopes > 0 => {
                        let parent = self.graph.add(
                            Op::ParentScope,
                            vec![outermost],
                            Repr::Tagged,
                            Type::Any,
                            self.code.entry,
                        );
                        self.graph.at_mut(block).nodes.push(parent);
                        parent
                    }
                    _ => innermost,
                };
                self.frame.special[self.uses.scopes_at] = base;
            }
            if scopes > 0 {
                self.frame.pushed = pushed;
            }
        }
        // The operands, a `for…of`'s iterator, its `next` and its flag, a resume's sent value, are
        // the frame's too, in the words above its locals.
        let frame = (depth > 0).then(|| {
            let frame = self.graph.add(
                Op::OsrFrame,
                Vec::new(),
                Repr::Address,
                Type::Any,
                self.code.entry,
            );
            self.graph.at_mut(block).nodes.push(frame);
            frame
        });
        for held in 0..depth {
            let slot = self.code.locals + held;
            let operand = self.graph.add(
                Op::FrameLoad { slot },
                frame.into_iter().collect(),
                Repr::Tagged,
                Type::Any,
                self.code.entry,
            );
            self.graph.at_mut(block).nodes.push(operand);
            self.frame.stack.push(operand);
        }
        self.graph.entries.push((0, block));
        self.current = Some(block);
        self.at = at;
        self.before.clone_from(&self.frame);
        // The function the body is built for, checked here as on the ordinary way in.
        if let Some(function) = self.closure {
            let wanted = self.constant(Value::object(function.raw()).bits());
            self.guarded(
                Op::CheckClosure { call: false },
                vec![self.frame.special[CALLEE], wanted],
                Repr::None,
                Type::Never,
            );
            self.frame.special[CALLEE] = wanted;
            self.before.clone_from(&self.frame);
        }
        // Bets on the locals from the frame the entry is compiled for, a loop's.
        if self.osr.is_some_and(|osr| osr.header == at) {
            self.bet_on_entry();
        }
        // The local a read-only `arguments` is in holds the interpreter's object, the body reads
        // the caller's words for it, as on its own way in.
        if let Some(local) = self.arguments_alias {
            self.frame.locals[local as usize] =
                self.constant(rockjumper_jit::layout::ARGUMENTS_UNMADE);
        }
        self.before.clone_from(&self.frame);
        let frame = self.frame.clone();
        let target = self.block_at(at);
        // Compiled resumes and loop entries are counted once their parameters have homes.
        if self.graph.tier == rockjumper_jit::CompilationTier::Fast && self.engine.config.fast_tier
        {
            self.poll_at(at, &frame, false);
        }
        self.valid_check();
        self.edge(at, frame);
        self.end(End::Goto(target));
    }

    /// Every block of the body in shape order, chosen loops peeled first.
    fn walk(&mut self) -> Result<(), Refusal> {
        for &(start, end) in &self.shape.order.clone() {
            // No edge built so far goes there, only the entry `once` leaves out reaches it.
            if self.once && self.blocks[start as usize].is_none() {
                continue;
            }
            // A `catch` nothing here caught in place, and what only it leads to, enters nothing.
            // Nor does what follows a call that never came back, a callee written out that only
            // throws, where nothing else leads.
            if self.blocks[start as usize]
                .is_none_or(|block| self.graph.at(block).predecessors.is_empty())
                && (self.shape.thrown_only[start as usize] || !self.shape.headers[start as usize])
            {
                continue;
            }
            if let Some(peel) = self.peel_loops.remove(&start) {
                self.peel(start, &peel)?;
            }
            self.build_block(start, end)?;
        }
        if let Some(why) = self.later.take() {
            return Err(why);
        }
        if let Some(which) = self.unresumable.take() {
            refuse!("a bet after an effect in one instruction ({which})");
        }
        Ok(())
    }

    /// A loop's first turn written out before it ([`PeelLoop`]).
    ///
    /// The loop proper's header begins knowing what the turn found and nothing could change.
    fn peel(&mut self, header: Pc, peel: &PeelLoop) -> Result<(), Refusal> {
        let Some(real) = self.blocks[header as usize] else {
            return Ok(());
        };
        if self.arriving.get(&real).is_none_or(Vec::is_empty) {
            return Ok(());
        }
        // Every way in so far goes to the turn, and so does an entry from the interpreter.
        let mut copies: BTreeMap<Pc, Option<BlockId>> = BTreeMap::new();
        for &(start, _) in &peel.blocks {
            let Some(original) = self.blocks[start as usize] else {
                copies.insert(start, None);
                continue;
            };
            let copy = self.graph.block(start);
            let ways = std::mem::take(&mut self.graph.at_mut(original).predecessors);
            for &from in &ways {
                let end = self
                    .graph
                    .at(from)
                    .end
                    .retargeted(|to| if to == original { copy } else { to });
                self.graph.at_mut(from).end = end;
            }
            self.graph.at_mut(copy).predecessors = ways;
            if let Some(frames) = self.arriving.remove(&original) {
                self.arriving.insert(copy, frames);
            }
            if self.check_blocks.remove(&original) {
                self.check_blocks.insert(copy);
            }
            copies.insert(start, Some(copy));
        }
        let turn_header = copies
            .remove(&header)
            .flatten()
            .expect("the header has its ways in");
        self.peeling = Some(Peeling {
            blocks: copies,
            effects: rockjumper_jit::opt::effects::Effects::PURE,
        });
        for &(start, end) in &peel.blocks {
            if start == header {
                self.peel_begin = Some(turn_header);
            }
            self.build_block(start, end)?;
        }
        let effects = self
            .peeling
            .take()
            .map_or(rockjumper_jit::opt::effects::Effects::PURE, |peeling| {
                peeling.effects
            });
        self.peeled.insert(real, effects);
        Ok(())
    }

    /// Whether every peeled loop's ways round know what its header assumed.
    ///
    /// A loop that knows less is built again without peeling.
    fn peels_held(&self) -> bool {
        self.assumed.iter().all(|(header, assumed)| {
            self.graph
                .at(*header)
                .predecessors
                .iter()
                .all(|from| self.ends.get(from).is_some_and(|end| assumed.within(end)))
        })
    }

    /// One block of the body, its instructions, and its fall-through into the next block.
    fn build_block(&mut self, start: Pc, end: Pc) -> Result<(), Refusal> {
        {
            self.begin(start);
            if self.current.is_none() {
                refuse!("a block nothing enters ahead of its loop, at {start}");
            }
            // After every call, the body's facts are checked, the instruction after one that called
            // begins with its validity check, whose frame is the one it resumes at.
            let mut called = self
                .current
                .is_some_and(|block| self.check_blocks.contains(&block));
            self.block_end = end;
            for at in start..end {
                if let Some(last) = self.answered
                    && at <= last
                {
                    if at == last {
                        self.answered = None;
                    }
                    continue;
                }
                self.at = at;
                self.before.clone_from(&self.frame);
                self.effected = false;
                self.halfway = false;
                self.unwrapped = false;
                self.rewritten = None;
                self.ran = false;
                // A `for…of` continuation its step already did resumes nowhere, the check after
                // the step's call is the next instruction's.
                let stepped = self.stepped.contains(&at);
                if called && !stepped {
                    self.valid_check();
                }
                let block = self.current;
                let micros = decode(self.code.instrs[at as usize]);
                for (n, &micro) in micros.iter().enumerate() {
                    self.last_micro = n + 1 == micros.len();
                    self.micro_at = n;
                    self.only_moves_after = micros[n + 1..]
                        .iter()
                        .all(|later| matches!(later, Micro::Swap | Micro::Peek(_) | Micro::Pop(_)));
                    self.micro(micro)?;
                    self.graph
                        .tier
                        .check_graph(self.graph.nodes.len(), self.graph.locals)?;
                    if self.current.is_none() {
                        break;
                    }
                }
                called = self.ran || called && stepped;
                if self.current.is_none() {
                    // A call that ended its block, the blocks it goes to check first.
                    if called && let Some(block) = block {
                        let successors = self.graph.at(block).end.successors();
                        self.check_blocks.extend(successors);
                    }
                    break;
                }
            }
            // A block that ends without a jump falls into the one after it.
            if self.current.is_some() {
                if end as usize >= self.code.instrs.len() {
                    refuse!("the body falls off its end");
                }
                // Checked in the block after the call, so the join's compares are decided on each
                // way in.
                if called {
                    self.at = end;
                    self.before.clone_from(&self.frame);
                    self.effected = false;
                    self.valid_check();
                }
                let frame = self.frame.clone();
                let next = self.block_at(end);
                self.edge(end, frame);
                self.end(End::Goto(next));
            }
        }
        Ok(())
    }

    /// The locals a loop entry arrives with, bet on as what they are now.
    ///
    /// An integer local is checked on the way in and carried unboxed, its bet its own
    /// [`Site::local`].
    fn bet_on_entry(&mut self) {
        let Some(entered) = self.engine.entry_locals(self.id) else {
            return;
        };
        for slot in 0..self.frame.locals.len() {
            if !self.liveness.live(self.at, slot) {
                continue;
            }
            let seen = entered.get(slot).copied().unwrap_or(Value::UNDEFINED);
            let local = self.frame.locals[slot];
            let site = Site::local(self.at, slot as u32);
            let lost = |what| feedback::failed(self.engine, self.id, site, what);
            let made = self.graph.nodes.len();
            let bet = if seen.as_int().is_some() && !lost(Failed::INT32) {
                let int = self.to_int32(local);
                self.tag_int32(int)
            } else if seen.is_number() && !lost(Failed::NUMBER) {
                let double = self.to_float64(local);
                self.tag_float64(double)
            } else {
                continue;
            };
            // The checks just made bet for the local, not for the instruction at the header.
            for index in made..self.graph.nodes.len() {
                let node = NodeId(index as u32);
                if self.graph.deopt_frame.contains_key(&node) {
                    self.graph.node_mut(node).bet = (self.id.raw(), site);
                }
            }
            self.frame.locals[slot] = bet;
        }
    }

    /// The block beginning at `at`, made if this is the first edge to it.
    fn block_at(&mut self, at: Pc) -> BlockId {
        // A block of the loop being written out once is the peeled turn's own. Its header, which
        // only a way round goes to from there, is the loop proper's.
        if let Some(peeling) = self.peeling.as_mut()
            && let Some(held) = peeling.blocks.get_mut(&at)
        {
            return *held.get_or_insert_with(|| self.graph.block(at));
        }
        if let Some(block) = self.blocks[at as usize] {
            return block;
        }
        let block = self.graph.block(at);
        self.blocks[at as usize] = Some(block);
        block
    }

    /// An edge from the current block to the block at `target`, carrying `frame`.
    fn edge(&mut self, target: Pc, frame: Frame) {
        let from = self.current.expect("an edge from a block");
        let to = self.block_at(target);
        self.graph.at_mut(to).predecessors.push(from);
        if let Some(phis) = self.header_phis.get(&to).cloned() {
            // A back edge fills the header's phis with this edge's values, and the loop looks at
            // the doorbell on its way round.
            self.poll_edges.push((from, to, frame.clone()));
            for &(position, phi) in &phis {
                let value = frame.position(position);
                self.graph.node_mut(phi).inputs.push(value);
            }
        } else {
            self.arriving.entry(to).or_default().push(frame);
        }
    }

    /// Ends the current block.
    fn end(&mut self, mut end: End) {
        self.strengthen_bounds();
        let from = self.current.expect("a block to end");
        for (source, to, frame) in std::mem::take(&mut self.poll_edges) {
            assert_eq!(source, from, "a back edge ends in its originating block");
            if matches!(end, End::Goto(target) if target == to) {
                self.poll(to, &frame);
                continue;
            }
            // A poll's frame is the one arriving at the header. On a conditional edge it must not
            // run when the other arm returns or enters another loop.
            let edge = self.graph.block(self.graph.at(to).at);
            self.graph.at_mut(edge).predecessors.push(from);
            self.graph.at_mut(edge).end = End::Goto(to);
            self.current = Some(edge);
            self.poll(to, &frame);
            self.current = Some(from);
            self.ends.insert(edge, self.known.clone());
            let predecessor = self
                .graph
                .at(to)
                .predecessors
                .iter()
                .position(|&held| held == from)
                .expect("the edge's predecessor");
            self.graph.at_mut(to).predecessors[predecessor] = edge;
            match &mut end {
                End::Branch {
                    then_to, else_to, ..
                } => {
                    if *then_to == to {
                        *then_to = edge;
                    } else {
                        assert_eq!(*else_to, to, "a poll belongs to a successor");
                        *else_to = edge;
                    }
                }
                End::Switch { cases, default, .. } => {
                    if let Some(target) = cases.iter_mut().find(|target| **target == to) {
                        *target = edge;
                    } else {
                        assert_eq!(*default, to, "a poll belongs to a successor");
                        *default = edge;
                    }
                }
                _ => unreachable!("a conditional back edge has a branch or switch"),
            }
        }
        // A way into a loop carries its frame ([`Op::Checkpoint`]) for a check on the way in.
        if let End::Goto(to) = end
            && let header = self.graph.at(to).at
            && self.blocks.get(header as usize) == Some(&Some(to))
            && self.shape.headers[header as usize]
            && !self.header_phis.contains_key(&to)
            && let Some(frame) = self
                .arriving
                .get(&to)
                .and_then(|frames| frames.last())
                .cloned()
        {
            let depth = (!frame.pushed.is_empty()).then(|| {
                self.add(
                    Op::Int32Constant(frame.pushed.len() as i32),
                    Vec::new(),
                    Repr::Int32,
                    Type::Int32,
                )
            });
            let words = self.frame_words_at(&frame, header, depth);
            let checkpoint =
                self.graph
                    .add(Op::Checkpoint, Vec::new(), Repr::None, Type::Never, header);
            let block = self.current.expect("a block to end");
            self.graph.at_mut(block).nodes.push(checkpoint);
            self.graph.deopt_frame.insert(checkpoint, words);
        }
        let block = self.current.take().expect("a block to end");
        self.graph.at_mut(block).end = end;
        self.ends.insert(block, std::mem::take(&mut self.known));
        self.constants.clear();
    }

    /// Begins the block at `at`, meeting the frames arriving there.
    fn begin(&mut self, at: Pc) {
        // A peeled turn's header is a block like any other, nothing comes round to it.
        let peeled_turn = self.peel_begin.take();
        let block = peeled_turn.unwrap_or_else(|| self.block_at(at));
        let arriving = self.arriving.remove(&block).unwrap_or_default();
        if arriving.is_empty() {
            // Reached only by a back edge, or not at all, nothing to begin from.
            self.current = None;
            return;
        }
        let depth = arriving[0].stack.len();
        let special = arriving[0].special.len();
        let pushed = arriving[0].pushed.len();
        if arriving.iter().any(|frame| frame.pushed.len() != pushed) {
            self.later
                .get_or_insert_with(|| format!("ways into {at} with different scopes opened"));
            self.current = None;
            return;
        }
        let width = arriving[0].locals.len() + special + pushed + depth;
        let header = self.shape.headers[at as usize] && peeled_turn.is_none();
        let carried = if header {
            self.peeled.get(&block).copied()
        } else {
            None
        };
        // A local the loop never writes is the value it came in with ([`Loop`]), no phi, so that
        // what is known of it before the loop is known in it.
        let closed = if header {
            self.closed_loop(at, carried.is_some())
        } else {
            None
        };
        let locals = arriving[0].locals.len();
        // The frame's own values too, but not `arguments`, which a lost read bet makes in the loop.
        let own = |held: &Loop, at: usize| {
            if Some(at) == self.uses.this {
                !held.binds_this
            } else {
                Some(at) != self.uses.arguments
            }
        };
        let unwritten = |position: usize| {
            closed.is_some_and(|held| {
                if position < locals {
                    !held.writes(position)
                } else {
                    position < locals + special && own(held, position - locals)
                }
            })
        };
        let mut values: Vec<NodeId> = Vec::with_capacity(width);
        let mut phis: Vec<(usize, NodeId)> = Vec::new();
        let mut dead: Option<NodeId> = None;
        for position in 0..width {
            // A local nothing reads again before writing it is carried as nothing in particular.
            if position < locals && !self.liveness.live(at, position) {
                let undefined = *dead.get_or_insert_with(|| {
                    let node = self.graph.add(
                        Op::Constant(UNDEFINED),
                        Vec::new(),
                        Repr::Tagged,
                        Type::Undefined,
                        at,
                    );
                    self.graph.at_mut(block).nodes.push(node);
                    node
                });
                values.push(undefined);
                continue;
            }
            let of = |frame: &Frame| frame.position(position);
            let first = of(&arriving[0]);
            let agree = arriving.iter().all(|frame| of(frame) == first);
            if agree && (!header || unwritten(position)) {
                values.push(first);
                continue;
            }
            let inputs: Vec<NodeId> = arriving.iter().map(of).collect();
            // What every way in agrees a value is, it still is. A loop header knows nothing yet.
            let ty = if header {
                Type::Any
            } else {
                inputs
                    .iter()
                    .map(|&input| self.graph.node(input).ty)
                    .fold(Type::Never, Type::meet)
            };
            let phi = self.graph.add(Op::Phi, inputs, Repr::Tagged, ty, at);
            self.graph.at_mut(block).phis.push(phi);
            self.graph.carried.insert(phi, position as u32);
            phis.push((position, phi));
            values.push(phi);
        }
        if header {
            self.header_phis.insert(block, std::mem::take(&mut phis));
        }
        // A block knows what every way in knew. A loop header knows only what no turn can undo
        // ([`Known::lasting`]).
        let predecessors = &self.graph.at(block).predecessors;
        let lasting =
            closed.is_some() && carried.is_none() && !rockjumper_jit::opt::skips("lasting");
        let mut ends = predecessors.iter().map(|from| self.ends.get(from));
        let mut met = if lasting {
            match ends.next().flatten() {
                Some(first) => ends
                    .try_fold(first.lasting(), |known, end| {
                        end.map(|end| known.meet(&end.lasting()))
                    })
                    .unwrap_or_default(),
                None => Known::default(),
            }
        } else if header && carried.is_none() {
            Known::default()
        } else {
            match ends.next().flatten() {
                Some(first) => ends
                    .try_fold(first.clone(), |known, end| end.map(|end| known.meet(end)))
                    .unwrap_or_default(),
                None => Known::default(),
            }
        };
        // What the one way in decided of itself ([`Builder::decided`]), the layouts of the object
        // its branch tested. A block with other ways in knows only what all of them know.
        if !header
            && let [from] = predecessors[..]
            && let Some((key, layouts)) = self.decided.get(&(from, block))
            && !met.shapes.contains_key(key)
        {
            met.objects.insert(*key);
            met.one_of(*key, layouts.clone());
        }
        self.known = match carried {
            // What the peeled turn knew at every way round, less what its effects can change.
            Some(effects) => {
                let assumed = met
                    .carried_over(&effects)
                    .named_by(values.iter().map(|&value| self.held(value)), |node| {
                        self.held(node)
                    });
                self.assumed.push((block, assumed.clone()));
                assumed
            }
            None => met,
        };
        self.known_through_phis(block, &phis);
        self.constants.clear();
        self.frame = Frame {
            locals: values[..locals].to_vec(),
            special: values[locals..locals + special].to_vec(),
            pushed: values[locals + special..locals + special + pushed].to_vec(),
            stack: values[locals + special + pushed..].to_vec(),
        };
        self.current = Some(block);
    }

    /// What a condition says of an object's layouts on each way.
    ///
    /// Only for a test in the branch's own block with nothing after it that calls or reshapes.
    /// Off with `ROCKJUMPER_JIT_PASSES_OFF=edges`.
    fn decides(&self, condition: NodeId) -> [Option<(Held, Layouts)>; 2] {
        let node = self.graph.node(condition);
        let decided = match node.op {
            Op::BoolNot => {
                let [holds, fails] = self.decides(node.inputs[0]);
                return [fails, holds];
            }
            Op::InstanceIs { known } => {
                let cases = self.graph.instance_cases[usize::from(known) - 1];
                let yes: Layouts = (0..4)
                    .filter(|&at| cases.answers >> at & 1 != 0 && cases.layouts[at] != u32::MAX)
                    .map(|at| cases.layouts[at])
                    .collect();
                // A primitive that is an instance has no layout to know.
                (!yes.is_empty() && !yes.contains(&rockjumper_jit::opt::graph::INSTANCE_PRIMITIVE))
                    .then(|| (self.held(node.inputs[0]), yes))
            }
            _ => None,
        };
        // Most conditions decide nothing, and nothing is looked for.
        let Some(decided) = decided.filter(|_| !rockjumper_jit::opt::skips("edges")) else {
            return [None, None];
        };
        let block = self.current.map(|block| &self.graph.at(block).nodes);
        let since = block.and_then(|nodes| {
            nodes
                .iter()
                .rposition(|&held| held == condition)
                .map(|at| &nodes[at + 1..])
        });
        let unchanged = since.is_some_and(|after| {
            after.iter().all(|&held| {
                let effects = rockjumper_jit::opt::effects::Effects::of(&self.graph.node(held).op);
                !effects.calls && !effects.reshapes
            })
        });
        [unchanged.then_some(decided), None]
    }

    /// The loop at `header` where the header is its only way in, or peeled.
    ///
    /// Off with `ROCKJUMPER_JIT_PASSES_OFF=written`.
    fn closed_loop(&self, header: Pc, peeled: bool) -> Option<&'a Loop> {
        let held = self.shape.loops.get(&header)?;
        if peeled {
            return Some(held);
        }
        let mut entries = self
            .osr
            .iter()
            .flat_map(|osr| std::iter::once(osr.header).chain(osr.also.map(|(other, _)| other)));
        let entered_inside = entries.any(|entry| entry != header && held.holds(entry));
        (!entered_inside && !rockjumper_jit::opt::skips("written")).then_some(held)
    }

    /// What every way into a join knew of a phi's inputs holds of the phi.
    fn known_through_phis(&mut self, block: BlockId, phis: &[(usize, NodeId)]) {
        let predecessors = self.graph.at(block).predecessors.clone();
        for &(_, phi) in phis {
            let inputs = self.graph.node(phi).inputs.clone();
            let ends: Option<Vec<&Known>> = predecessors
                .iter()
                .map(|from| self.ends.get(from))
                .collect();
            let Some(ends) = ends.filter(|ends| ends.len() == inputs.len() && !ends.is_empty())
            else {
                continue;
            };
            let keys: Vec<Held> = inputs.iter().map(|&input| self.held(input)).collect();
            let key = Held::Node(phi);
            if ends
                .iter()
                .zip(&keys)
                .all(|(known, held)| known.objects.contains(held))
            {
                self.known.objects.insert(key);
            }
            let shape = ends[0].shapes.get(&keys[0]).copied();
            if let Some(shape) = shape
                && ends
                    .iter()
                    .zip(&keys)
                    .all(|(known, held)| known.shapes.get(held) == Some(&shape))
            {
                self.known.shapes.insert(key, shape);
            }
            let facts: Option<Vec<&FieldFact>> = ends
                .iter()
                .zip(&keys)
                .map(|(known, held)| known.fields_of_objects.get(held))
                .collect();
            if let Some(facts) = facts {
                let layout = facts[0].layout;
                let mut owners: smallvec::SmallVec<[u32; 2]> = smallvec::SmallVec::new();
                for &owner in facts.iter().flat_map(|fact| fact.owners.iter()) {
                    if !owners.contains(&owner) {
                        owners.push(owner);
                    }
                }
                let fact = FieldFact {
                    layout: if facts.iter().all(|fact| fact.layout == layout) {
                        layout
                    } else {
                        rockjumper_jit::layout::NONE_ID
                    },
                    owners,
                    nullable: facts.iter().any(|fact| fact.nullable),
                    array: facts.iter().all(|fact| fact.array),
                };
                self.known.fields_of_objects.insert(key, fact);
            }
        }
    }

    /// A node in the current block.
    fn add(&mut self, op: Op, inputs: Vec<NodeId>, repr: Repr, ty: Type) -> NodeId {
        let effects = rockjumper_jit::opt::effects::Effects::of(&op);
        if let Some(peeling) = self.peeling.as_mut() {
            peeling.effects = peeling.effects.joined(effects);
        }
        if effects.writes_scope {
            self.known.vars.clear();
        }
        // A call may delete, or change a prototype, which rebuilds a layout off its base's line.
        if effects.calls || effects.reshapes {
            self.known.bases.clear();
        }
        // A runtime call takes what fits its argument registers, the lowering refuses more, so such
        // a call is split here.
        debug_assert!(
            !matches!(op, Op::Runtime(call) if inputs.len() > call.most_inputs()),
            "{op:?} built with {} inputs",
            inputs.len()
        );
        let node = self.graph.add(op, inputs, repr, ty, self.at);
        let block = self.current.expect("a node in a block");
        self.graph.at_mut(block).nodes.push(node);
        node
    }

    /// A node that can deopt, carrying the frame from before the instruction.
    ///
    /// Only before anything in the instruction the program could see, since a deopt runs the whole
    /// instruction again. [`Builder::run`] refuses the body where one would follow.
    fn guarded(&mut self, op: Op, inputs: Vec<NodeId>, repr: Repr, ty: Type) -> NodeId {
        if self.effected && self.unresumable.is_none() {
            self.unresumable = Some(format!("{:?}, {op:?}", self.code.instrs[self.at as usize]));
        }
        self.framed(op, inputs, repr, ty)
    }

    /// A node naming the frame before its instruction, for what it writes, never an exit.
    fn framed(&mut self, op: Op, inputs: Vec<NodeId>, repr: Repr, ty: Type) -> NodeId {
        // Made before the node whose frame names it, so that it is there on the way to its exit.
        let depth = (!self.before.pushed.is_empty()).then(|| {
            self.add(
                Op::Int32Constant(self.before.pushed.len() as i32),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
            )
        });
        // Halfway through its instruction, said before the node as the depth is.
        let halfway = self.halfway.then(|| {
            self.add(
                Op::Int32Constant(self.at as i32),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
            )
        });
        let node = self.add(op, inputs, repr, ty);
        let mut words = self.frame_words(&self.before, depth);
        if let Some(halfway) = halfway {
            words.push((special::HALFWAY, halfway));
        }
        self.graph.deopt_frame.insert(node, words);
        // A check lifted from here once failed where its loop ran no turn, which the body it was
        // built into remembers by the instruction, a callee's by the callee's too.
        let site = if self.id == self.root {
            Site::instruction(self.at)
        } else {
            Site::written_out(self.id.raw(), self.at)
        };
        if feedback::failed(self.engine, self.root, site, Failed::HOISTED) {
            self.graph.stays.insert(node);
        }
        node
    }

    /// The words a hand-back publishes of `frame`, its live locals, operands and scopes.
    fn frame_words(&self, frame: &Frame, depth: Option<NodeId>) -> Vec<(u32, NodeId)> {
        self.frame_words_at(frame, self.at, depth)
    }

    /// The same for a frame that resumes at `at` rather than at this instruction.
    fn frame_words_at(&self, frame: &Frame, at: Pc, depth: Option<NodeId>) -> Vec<(u32, NodeId)> {
        // Room for the callers' words too, which an inlined callee's check copies first.
        let outer = self.inline.as_ref().map_or(0, |inline| inline.outer.len());
        let mut words: Vec<(u32, NodeId)> =
            Vec::with_capacity(outer + frame.locals.len() + frame.stack.len() + 8);
        if let Some(inline) = &self.inline {
            words.extend(inline.outer.iter().copied());
        }
        for (slot, &value) in frame.locals.iter().enumerate() {
            if self.liveness.live(at, slot) {
                words.push((slot as u32, value));
            }
        }
        let base = frame.locals.len() as u32;
        for (at, &value) in frame.stack.iter().enumerate() {
            words.push((base + at as u32, value));
        }
        words.push((special::CALLEE, frame.special[CALLEE]));
        words.push((special::NEW_TARGET, frame.special[NEW_TARGET]));
        words.push((special::ARGC, frame.special[ARGC]));
        // A derived constructor's `this` is not its receiver, it is empty until `super()`, then
        // what the parent made.
        if self
            .code
            .flags
            .contains(crate::bytecode::CodeFlags::DERIVED)
            && let Some(at) = self.uses.this
        {
            words.push((special::THIS, frame.special[at]));
        }
        if let Some(at) = self.uses.generator {
            words.push((special::GENERATOR, frame.special[at]));
        }
        // Not a read-only body's inlined `arguments`, which is its arguments' array.
        if let Some(at) = self.uses.arguments
            && !(self.arguments_read_only && self.inline.is_some())
        {
            words.push((special::ARGUMENTS, frame.special[at]));
        }
        if let (Some(&innermost), Some(depth)) = (frame.pushed.last(), depth) {
            words.push((special::SCOPE, innermost));
            words.push((special::SCOPE_DEPTH, depth));
        }
        words
    }

    /// A doorbell look on a back edge (`Op::Poll`), where a loop can be stopped.
    ///
    /// Its frame is the one arriving at the header, so a leave carries on there.
    fn poll(&mut self, to: BlockId, frame: &Frame) {
        self.poll_at(self.graph.at(to).at, frame, true);
    }

    /// A doorbell look on the way into a `catch`, at the `catch` with `frame`.
    ///
    /// The plain look and never the tiering one, as a catch is no loop the tiers count.
    fn poll_catch(&mut self, catch: Pc, frame: &Frame) {
        let depth = (!frame.pushed.is_empty()).then(|| {
            self.add(
                Op::Int32Constant(frame.pushed.len() as i32),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
            )
        });
        let node = self
            .graph
            .add(Op::Poll, Vec::new(), Repr::None, Type::Never, catch);
        let block = self.current.expect("a landing is a block");
        self.graph.at_mut(block).nodes.push(node);
        let words = self.frame_words_at(frame, catch, depth);
        self.graph.deopt_frame.insert(node, words);
        if catches(self.code, catch).is_some()
            || self.inline.as_ref().is_some_and(|inline| inline.catching)
        {
            self.graph.catching.insert(node, ());
        }
    }

    fn poll_at(&mut self, header: Pc, frame: &Frame, back_edge: bool) {
        let catching = catches(self.code, header).is_some()
            || self.inline.as_ref().is_some_and(|inline| inline.catching);
        let depth = (!frame.pushed.is_empty()).then(|| {
            self.add(
                Op::Int32Constant(frame.pushed.len() as i32),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
            )
        });
        let op = if self.graph.tier == rockjumper_jit::CompilationTier::Fast
            && self.engine.config.fast_tier
            && self.inline.is_none()
        {
            let osr = (back_edge && self.engine.config.fast_loop_handover)
                .then_some((header, frame.pushed.len() as u32));
            Op::TierPoll {
                code: self.graph.body,
                osr,
                turn: back_edge,
            }
        } else if self.entered_at_loop(back_edge) {
            Op::TierPoll {
                code: self.graph.body,
                osr: Some((CALLED, 0)),
                turn: false,
            }
        } else {
            Op::Poll
        };
        let node = self
            .graph
            .add(op, Vec::new(), Repr::None, Type::Never, header);
        let block = self.current.expect("a back edge leaves a block");
        self.graph.at_mut(block).nodes.push(node);
        let words = self.frame_words_at(frame, header, depth);
        self.graph.deopt_frame.insert(node, words);
        if catching {
            self.graph.catching.insert(node, ());
        }
    }

    /// The literal array a value is, made by this body.
    fn literal_root(&self, value: NodeId) -> Option<NodeId> {
        let mut at = value;
        loop {
            if self.literals.contains(&at) {
                return Some(at);
            }
            let node = self.graph.node(at);
            if !matches!(node.op, Op::Phi) {
                return None;
            }
            let mut others = node.inputs.iter().copied().filter(|&input| input != at);
            let first = others.next()?;
            if others.any(|input| input != first) {
                return None;
            }
            at = first;
        }
    }

    /// An object made from the allocation window, which throws on a full heap.
    ///
    /// Not an effect, since nothing holds the object yet.
    fn new_object(&mut self, shape: u32) -> NodeId {
        let capacity = self.capacity(shape);
        self.from_window(
            Op::NewObject {
                shape,
                capacity,
                uninitialized: false,
                data: 0,
            },
            Vec::new(),
        )
    }

    /// An object literal's object, every field named and none written yet.
    fn new_literal(&mut self, shape: u32) -> NodeId {
        let capacity = self.capacity(shape);
        self.from_window(
            Op::NewObject {
                shape,
                capacity,
                uninitialized: true,
                data: 0,
            },
            Vec::new(),
        )
    }

    /// A closure of `body` compiled code can make itself ([`Op::NewClosure`]).
    ///
    /// Such closures escape the engine's count, so the body is noted as having many.
    fn closure_in_place(&self, body: CodeId) -> Option<Op> {
        let code = self.engine.codes.try_get(body)?;
        let shape = self.engine.realm.closure_shapes[ClosureLayout::of(code.flags) as usize];
        let state = self.engine.shared_state_of(body);
        if shape.is_none()
            || state.is_none()
            || self.engine.functions.get(state).realm != self.engine.realm_index
        {
            return None;
        }
        // Every slot of the closure layout in the record, where the code writes `length` and
        // `name`.
        let layout = self.engine.shapes.get(shape);
        if layout.slot_count > u32::from(layout.capacity.slots()) {
            return None;
        }
        Some(Op::NewClosure {
            shape: shape.raw(),
            capacity: layout.capacity.slots(),
            code: body.raw(),
            state: state.raw(),
            arity: code.arity,
            name: code.name.raw(),
        })
    }

    /// An allocation from the window ([`Builder::new_object`]'s), of whatever the op makes.
    #[expect(
        clippy::wrong_self_convention,
        reason = "builds a node from the window. The builder is not what is converted"
    )]
    fn from_window(&mut self, op: Op, inputs: Vec<NodeId>) -> NodeId {
        self.made(op, inputs, Type::Object)
    }

    /// A cell made from a cage's hole, whose refill may throw.
    fn made(&mut self, op: Op, inputs: Vec<NodeId>, ty: Type) -> NodeId {
        let catching = catches(self.code, self.at).is_some()
            || self.inline.as_ref().is_some_and(|inline| inline.catching);
        let depth = (catching && !self.frame.pushed.is_empty()).then(|| {
            self.add(
                Op::Int32Constant(self.frame.pushed.len() as i32),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
            )
        });
        let node = self.add(op, inputs, Repr::Tagged, ty);
        if catching {
            let words = self.frame_words(&self.frame, depth);
            self.graph.deopt_frame.insert(node, words);
            self.graph.catching.insert(node, ());
        }
        node
    }

    /// A node that calls, writes or allocates, after which this instruction may not deopt.
    ///
    /// Inside a `try` it carries the frame as it stands, for a throw to hand to the interpreter.
    fn effect(&mut self, op: Op, inputs: Vec<NodeId>, repr: Repr, ty: Type) -> NodeId {
        let catching = catches(self.code, self.at).is_some()
            || self.inline.as_ref().is_some_and(|inline| inline.catching);
        let depth = (catching && !self.frame.pushed.is_empty()).then(|| {
            self.add(
                Op::Int32Constant(self.frame.pushed.len() as i32),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
            )
        });
        let effects = rockjumper_jit::opt::effects::Effects::of(&op);
        let runs = effects.calls;
        let node = self.add(op, inputs, repr, ty);
        if catching {
            let words = self.frame_words(&self.frame, depth);
            self.graph.deopt_frame.insert(node, words);
            self.graph.catching.insert(node, ());
        }
        self.effected = true;
        self.ran |= runs;
        // A call no run has made yet stands in a block the allocator need not keep registers for.
        if self.graph.tier == rockjumper_jit::CompilationTier::Peak
            && matches!(
                self.graph.node(node).op,
                Op::Invoke { .. } | Op::CallJs { .. }
            )
            && self.code.call_count(self.at) == Some(0)
            && let Some(block) = self.current
        {
            self.graph.cold.insert(block);
        }
        // Nothing a call does changes what a value is, a string stays one, an object one, a number
        // the one it was checked to be.
        let strings = std::mem::take(&mut self.known.strings);
        let objects = std::mem::take(&mut self.known.objects);
        let identities = std::mem::take(&mut self.known.identities);
        let (ints, floats) = (
            std::mem::take(&mut self.known.ints),
            std::mem::take(&mut self.known.floats),
        );
        let walks = std::mem::take(&mut self.known.walks);
        // An object's layout is kept across an effect that moves no object out of it.
        let (mut shapes, mut layouts) = (
            std::mem::take(&mut self.known.shapes),
            std::mem::take(&mut self.known.layouts),
        );
        if effects.calls || effects.reshapes {
            shapes.retain(|_, shape| self.relies_on_stable(*shape));
            layouts.retain(|_, held| held.iter().all(|&shape| self.relies_on_stable(shape)));
        }
        self.known = Known {
            shapes,
            strings,
            objects,
            identities,
            layouts,
            ints,
            floats,
            walks,
            ..Known::default()
        };
        // Only where a `catch` of the body has caught before, a handler built for every `try` would
        // be code compiled for nothing.
        if catching
            && self
                .inline
                .as_ref()
                .is_some_and(|inline| inline.throws_to.is_some())
            && catches(self.code, self.at).is_none()
            && matches!(
                self.graph.node(node).op,
                Op::Invoke { .. } | Op::CallJs { .. }
            )
        {
            self.throw_to_caller(node);
        } else if catching
            && self.inline.is_none()
            && self.plan.caught
            && matches!(
                self.graph.node(node).op,
                Op::Invoke { .. } | Op::CallJs { .. }
            )
            && let Some(handler) = caught_at(self.code, self.at).copied()
            && self.shape.depth_at(handler.catch) == Some(handler.stack_depth + 1)
            && self.frame.pushed.len() as u32 == handler.scope_depth
            && self.frame.stack.len() >= handler.stack_depth as usize
        {
            self.catch_in_place(node, &handler);
        }
        node
    }

    /// The handler of this body a `throw` here lands in, where its `catch` is built in place.
    fn throws_in_place(&self) -> Option<crate::bytecode::Handler> {
        let handler = caught_at(self.code, self.at).copied()?;
        (self.inline.is_none()
            && self.plan.caught
            && self.shape.depth_at(handler.catch) == Some(handler.stack_depth + 1)
            && self.frame.pushed.len() as u32 == handler.scope_depth
            && self.frame.stack.len() > handler.stack_depth as usize)
            .then_some(handler)
    }

    /// A throw from `call` in an inlined callee, caught by the caller's handler.
    fn throw_to_caller(&mut self, call: NodeId) {
        self.graph.caught.insert(call);
        self.graph.catching.remove(&call);
        self.graph.deopt_frame.remove(&call);
        let threw_bits = self.constant(rockjumper_jit::abi::THREW);
        let threw = self.add(Op::SameBits, vec![call, threw_bits], Repr::Bool, Type::Bool);
        let from = self.current.expect("a call in a block");
        let (landing, onward) = (self.graph.block(self.at), self.graph.block(self.at));
        self.graph.at_mut(landing).predecessors.push(from);
        self.graph.at_mut(onward).predecessors.push(from);
        let known = self.known.clone();
        self.end(End::Branch {
            condition: threw,
            then_to: landing,
            else_to: onward,
        });
        self.inline
            .as_mut()
            .expect("a callee written out")
            .throws
            .push(landing);
        self.current = Some(onward);
        self.known = known;
    }

    /// A throw from `call` caught by this body's own handler.
    ///
    /// The call answers `THREW` to a branch that takes the error to the `catch`.
    fn catch_in_place(&mut self, call: NodeId, handler: &crate::bytecode::Handler) {
        self.graph.caught.insert(call);
        // No hand-back of its own, the frame it carried for one held every value the `try` had.
        self.graph.catching.remove(&call);
        self.graph.deopt_frame.remove(&call);
        let threw_bits = self.constant(rockjumper_jit::abi::THREW);
        let threw = self.add(Op::SameBits, vec![call, threw_bits], Repr::Bool, Type::Bool);
        let from = self.current.expect("a call in a block");
        let (landing, onward) = (self.graph.block(self.at), self.graph.block(self.at));
        self.graph.at_mut(landing).predecessors.push(from);
        self.graph.at_mut(onward).predecessors.push(from);
        let known = self.known.clone();
        self.end(End::Branch {
            condition: threw,
            then_to: landing,
            else_to: onward,
        });
        self.current = Some(landing);
        self.known = Known::default();
        let error = self.add(
            Op::Runtime(RuntimeCall::TakeError),
            Vec::new(),
            Repr::Tagged,
            Type::Any,
        );
        let mut frame = self.frame.clone();
        frame.stack.truncate(handler.stack_depth as usize);
        frame.stack.push(error);
        // A catch turns the body round as a loop does. A call caught and made again goes on
        // without a loop, and the doorbell and a step budget are heard on the way in.
        self.poll_catch(handler.catch, &frame);
        self.edge(handler.catch, frame);
        let target = self.block_at(handler.catch);
        // The call that threw may have changed what the body was built on, a buffer resized or a
        // field's type, so the `catch` begins with the check every instruction after a call has.
        self.check_blocks.insert(target);
        self.end(End::Goto(target));
        self.current = Some(onward);
        self.known = known;
    }

    /// Whether closing the iterator does nothing.
    ///
    /// True for one run to its end, or of a known layout with no `return` on its chain.
    fn closes_nothing(&mut self, iterator: NodeId, finished: NodeId) -> bool {
        if self.always_true(finished) {
            return true;
        }
        let layout = self.known.shapes.get(&self.held(iterator)).copied();
        if !self.effected
            && let Some(layout) = layout
            && self.absent_everywhere(layout, self.engine.realm.keys.return_key)
        {
            self.guard_chains(&[layout]);
            return true;
        }
        false
    }

    /// Whether `node` is the constant `TRUE`, or a join every way into which holds it.
    ///
    /// A loop's way out by its step and the one by its finished flag each leave a constant of their
    /// own.
    fn always_true(&self, node: NodeId) -> bool {
        let held = self.graph.node(node);
        match held.op {
            Op::Constant(bits) => bits == TRUE,
            Op::Phi => held.inputs.iter().all(
                |&input| matches!(self.graph.node(input).op, Op::Constant(bits) if bits == TRUE),
            ),
            _ => false,
        }
    }

    /// A validity check laid down where the frame is `before`.
    fn valid_check(&mut self) {
        let Some(block) = self.current else { return };
        let node = self.guarded(
            Op::CheckValid { body: u32::MAX },
            Vec::new(),
            Repr::None,
            Type::Never,
        );
        self.checks.push((block, node));
    }

    /// A slot held as a constant, while its object stays watched and the slot unwritten.
    ///
    /// Only an object watched before any code learned it, the global object or a prototype.
    #[track_caller]
    fn constant_slot(&mut self, object: crate::heap::object::ObjectId, slot: u32) -> Option<Value> {
        if !self.engine.objects.try_get(object)?.watched() {
            return None;
        }
        if self.validity_byte().is_none() || !self.engine.watches.constant(object.raw(), slot) {
            return None;
        }
        let value = self.engine.slot(self.engine.objects.get(object), slot);
        self.depend(Dependency::Slot {
            object: object.raw(),
            slot,
            value: value.bits(),
        });
        Some(value)
    }

    /// The body's validity byte, taken when something is first assumed, `None` where none is left.
    fn validity_byte(&mut self) -> Option<u32> {
        if self.validity.is_none() {
            self.validity = self.offered;
        }
        self.validity
    }

    /// Something the body's code assumes ([`Dependency`]), held against its validity byte.
    fn depend(&mut self, dependency: Dependency) -> bool {
        if self.validity_byte().is_none() {
            return false;
        }
        if !self.graph.dependencies.contains(&dependency) {
            self.graph.dependencies.push(dependency);
        }
        true
    }

    /// The body's array operations stop asking whether a prototype has an element.
    ///
    /// Held against the validity byte.
    fn assume_no_elements(&mut self) {
        if !self.graph.no_elements
            && self.engine.jit.no_elements()
            && self.depend(Dependency::NoElements)
        {
            self.graph.no_elements = true;
        }
    }

    /// A field owner's fit, as it is now, not widening.
    fn depend_field(&mut self, owner: u32) {
        let fit = self
            .engine
            .shapes
            .get(crate::heap::shape::ShapeId::from_raw(owner))
            .fit();
        self.depend(Dependency::Field {
            owner,
            rep: fit.rep as u8,
            field_type: fit.field_type.raw(),
        });
    }

    /// A prototype's layout, as it is now, not changing.
    fn depend_layout(&mut self, prototype: u32) {
        let changes = self.engine.watches.layouts_changed();
        self.depend(Dependency::Layout {
            object: prototype,
            changes,
        });
    }

    /// The prototype chains of these layouts, held while the body is installed.
    ///
    /// Each prototype becomes a dependency, set by a change to its layout (`Engine::note_reshape`).
    fn guard_chains(&mut self, layouts: &[u32]) {
        let prototypes: Vec<crate::heap::object::ObjectId> = layouts
            .iter()
            .filter_map(|&layout| {
                self.engine
                    .shapes
                    .try_get(crate::heap::shape::ShapeId::from_raw(layout))
                    .map(|held| held.proto)
            })
            .collect();
        for prototype in prototypes {
            self.guard_prototypes(prototype);
        }
    }

    /// Whether an `exec` or `test` receiver is a regular expression nothing has touched.
    ///
    /// Holds `RegExp.prototype` as the realm made it.
    fn regexp_untouched(&mut self, receiver: NodeId) -> bool {
        let shape = self.engine.realm.regexp_instance_shape;
        if shape.is_none() || self.known.shapes.get(&self.held(receiver)) != Some(&shape.raw()) {
            return false;
        }
        self.regexp_prototype_untouched()
    }

    /// `Array.prototype.constructor` and `Array[Symbol.species]` held as the realm made them.
    fn array_species_untouched(&mut self) -> bool {
        self.protected_untouched(&[
            crate::realm::Protected::ArrayConstructor,
            crate::realm::Protected::ArraySpecies,
        ])
    }

    /// The plain array layout a spread copies in place, zero where iteration is replaced.
    fn spread_shape(&mut self) -> u32 {
        let shape = self.engine.realm.array_shape;
        if shape.is_none()
            || !self.protected_untouched(&[
                crate::realm::Protected::ArrayIterator,
                crate::realm::Protected::ArrayIteratorNext,
            ])
        {
            return 0;
        }
        shape.raw()
    }

    /// How much more room than its constants a spread's list is made with.
    const SPREAD_ROOM: u32 = 8;

    /// The least room a literal pushed to is made with.
    const PUSH_ROOM: u32 = 4;

    /// Each protected property held as `Engine::untouched` last found it.
    fn protected_untouched(&mut self, protected: &[crate::realm::Protected]) -> bool {
        for &which in protected {
            let found = self.engine.realm.protected[which as usize].get();
            if found.shape.is_none()
                || self
                    .engine
                    .objects
                    .try_get(found.holder)
                    .is_none_or(|held| held.shape != found.shape)
            {
                return false;
            }
            if self.constant_slot(found.holder, found.slot) != Some(found.expected) {
                return false;
            }
        }
        true
    }

    /// `RegExp.prototype` held as the realm made it, without asking of a receiver.
    fn regexp_prototype_untouched(&mut self) -> bool {
        let realm = &self.engine.realm;
        let prototype = realm.regexp_prototype;
        let (slots, functions) = (
            realm.regexp_prototype_slots,
            realm.regexp_prototype_functions,
        );
        if realm.regexp_instance_shape.is_none() {
            return false;
        }
        let Some(held) = self.engine.objects.try_get(prototype) else {
            return false;
        };
        if held.shape != realm.regexp_prototype_shape
            || !held.watched()
            || !slots.iter().zip(functions).all(|(&slot, function)| {
                self.engine.slot(held, slot) == Value::object(function.raw())
            })
            || !self.engine.watches.all_constant(prototype.raw(), &slots)
        {
            return false;
        }
        for (slot, function) in slots.into_iter().zip(functions) {
            if self.constant_slot(prototype, slot) != Some(Value::object(function.raw())) {
                return false;
            }
        }
        self.guard_prototypes(prototype);
        true
    }

    /// The pattern of the regular expression literal `node` makes, where it is one.
    fn literal_pattern(&self, node: NodeId) -> Option<u32> {
        match self.graph.node(node).op {
            Op::NewObject { data, .. }
                if data as u32 == crate::heap::object::ObjectData::REGEXP_TAG =>
            {
                Some((data >> 32) as u32)
            }
            Op::Runtime(RuntimeCall::MakeRegExp { pattern }) => Some(pattern),
            _ => None,
        }
    }

    /// `RegExp.prototype[which]` held as the realm made it, a write to it leaving the body.
    fn regexp_symbol_untouched(&mut self, which: crate::realm::WellKnown) -> bool {
        let Some(at) = crate::builtins::symbol_method_at(which) else {
            return false;
        };
        let realm = &self.engine.realm;
        let (prototype, slot, function) = (
            realm.regexp_prototype,
            realm.regexp_symbol_slots[at],
            realm.regexp_symbol_functions[at],
        );
        self.constant_slot(prototype, slot) == Some(Value::object(function.raw()))
    }

    /// Where a regular expression keeps `lastIndex` in its record, zero where it is not there.
    fn regexp_last_index(&self) -> u32 {
        let shape = self.engine.realm.regexp_instance_shape.raw();
        match rockjumper_jit::layout::slot_place(
            self.engine.realm.regexp_last_index_slot,
            self.capacity(shape),
        ) {
            rockjumper_jit::layout::SlotPlace::Record(offset) => offset as u32,
            rockjumper_jit::layout::SlotPlace::Spilled { .. } => 0,
        }
    }

    /// The layout and room the code makes a match result under, once the engine has.
    ///
    /// A field only ever widens, so that holds for good.
    fn regexp_result(&self) -> Option<(u32, rockjumper_jit::layout::Capacity)> {
        let realm = &self.engine.realm;
        let shape = realm.regexp_result_shape;
        (shape.is_some() && realm.regexp_result_fits == shape)
            .then(|| (shape.raw(), self.capacity(shape.raw())))
    }

    /// Whether `key` is on nothing an object of `layout` reads it from.
    fn absent_everywhere(&self, layout: u32, key: PropertyKey) -> bool {
        let shapes = &self.engine.shapes;
        let layout = crate::heap::shape::ShapeId::from_raw(layout);
        let Some(held) = shapes.try_get(layout) else {
            return false;
        };
        if shapes.lookup(layout, key).is_some() {
            return false;
        }
        let mut prototype = held.proto;
        for _ in 0..=crate::runtime::PROTOTYPE_WALK {
            if prototype.is_none() {
                return true;
            }
            let Some(object) = self.engine.objects.try_get(prototype) else {
                return false;
            };
            if !object.data().names_in_layout() || shapes.lookup(object.shape, key).is_some() {
                return false;
            }
            prototype = shapes.get(object.shape).proto;
        }
        false
    }

    /// The chain from `prototype` up, held as it is now, see [`Builder::guard_chains`].
    fn guard_prototypes(&mut self, mut prototype: crate::heap::object::ObjectId) {
        if self.validity_byte().is_none() {
            self.guard_generation();
            return;
        }
        let mut walked = 0;
        while prototype.is_some() {
            let Some(held) = self.engine.objects.try_get(prototype) else {
                self.guard_generation();
                return;
            };
            let next = self.engine.shapes.get(held.shape).proto;
            self.depend_layout(prototype.raw());
            prototype = next;
            walked += 1;
            if walked > crate::runtime::PROTOTYPE_WALK {
                self.guard_generation();
                return;
            }
        }
    }

    /// A property of a constant object, as a constant too, its slot held.
    ///
    /// One neither writable nor configurable is folded without a watch.
    fn fold_own(&mut self, object: NodeId, key: PropertyKey) -> Option<NodeId> {
        let Op::Constant(bits) = self.graph.node(object).op else {
            return None;
        };
        let value = Value::from_bits(bits);
        if !value.is_object() {
            return None;
        }
        let id = crate::heap::object::ObjectId::from_raw(value.as_handle());
        let held = self.engine.objects.try_get(id)?;
        // An ordinary object's properties, and a function's, are its slots, no exotic one computes
        // a property that shadows them.
        if !matches!(
            *held.data(),
            crate::heap::object::ObjectData::Ordinary { .. }
                | crate::heap::object::ObjectData::Function { .. }
        ) {
            return None;
        }
        // A dictionary's table changes in place, a map has nothing to fold.
        if self.engine.shapes.get(held.shape).dictionary() {
            return None;
        }
        let location = self.engine.shapes.lookup(held.shape, key)?;
        if !location.attributes.is_direct_data() {
            return None;
        }
        if !location.attributes.is_writable() && !location.attributes.is_configurable() {
            let fixed = self.engine.slot(held, location.slot);
            return Some(self.constant(fixed.bits()));
        }
        let folded = self.constant_slot(id, location.slot)?;
        Some(self.constant(folded.bits()))
    }

    /// Where `super.x` looks above a constant home object, its prototype held.
    ///
    /// Only a home some object inherits from, whose layout changes are said.
    fn super_base_constant(&mut self, home: NodeId) -> Option<NodeId> {
        let Op::Constant(bits) = self.graph.node(home).op else {
            return None;
        };
        let value = Value::from_bits(bits);
        if !value.is_object() {
            return None;
        }
        let id = crate::heap::object::ObjectId::from_raw(value.as_handle());
        let held = self.engine.objects.try_get(id)?;
        if !held.prototype() || !held.data().names_in_layout() {
            return None;
        }
        let parent = self.engine.shapes.get(held.shape).proto;
        if parent.is_none() {
            return None;
        }
        self.guard_prototypes(id);
        Some(self.constant(Value::object(parent.raw()).bits()))
    }

    /// `super.name` read as a constant where the base holds it in a constant slot.
    fn super_constant(&mut self, base: NodeId, index: u32) -> Option<NodeId> {
        let Op::Constant(bits) = self.graph.node(base).op else {
            return None;
        };
        let value = Value::from_bits(bits);
        if !value.is_object() {
            return None;
        }
        let line = self.fb.line(index as usize)?;
        if !line.has_key() {
            return None;
        }
        let start = crate::heap::object::ObjectId::from_raw(value.as_handle());
        let mut holder = start;
        let mut found = None;
        for _ in 0..=crate::runtime::PROTOTYPE_WALK {
            let held = self.engine.objects.try_get(holder)?;
            if !held.prototype() || !held.data().names_in_layout() {
                return None;
            }
            if let Some(location) = self.engine.shapes.lookup(held.shape, line.key) {
                found = Some((holder, location));
                break;
            }
            holder = self.engine.shapes.get(held.shape).proto;
            if holder.is_none() {
                return None;
            }
        }
        let (holder, location) = found?;
        if !location.attributes.is_direct_data() || !self.engine.objects.get(holder).watched() {
            return None;
        }
        self.guard_prototypes(start);
        let method = self.constant_slot(holder, location.slot)?;
        Some(self.constant(method.bits()))
    }

    /// A store of the value a constant slot holds already.
    fn holds_already(&mut self, object: NodeId, key: PropertyKey, value: NodeId) -> bool {
        let (&Op::Constant(target), &Op::Constant(stored)) =
            (&self.graph.node(object).op, &self.graph.node(value).op)
        else {
            return false;
        };
        let target = Value::from_bits(target);
        if !target.is_object() || !matches!(key, PropertyKey::Name(_) | PropertyKey::Symbol(_)) {
            return false;
        }
        let id = crate::heap::object::ObjectId::from_raw(target.as_handle());
        let Some(held) = self.engine.objects.try_get(id) else {
            return false;
        };
        // An ordinary object's properties, and a function's, are its slots, no exotic one computes
        // a property that shadows them.
        if !held.watched()
            || !matches!(
                *held.data(),
                crate::heap::object::ObjectData::Ordinary { .. }
                    | crate::heap::object::ObjectData::Function { .. }
            )
        {
            return false;
        }
        let Some(location) = self.engine.shapes.lookup(held.shape, key) else {
            return false;
        };
        if !location.attributes.is_direct_data() || !location.attributes.is_writable() {
            return false;
        }
        // Asked last, a slot the answer holds is a dependency of the body's.
        if self.engine.slot(held, location.slot).bits() != stored {
            return false;
        }
        self.constant_slot(id, location.slot)
            .is_some_and(|current| current.bits() == stored)
    }

    /// What a fact about this node is keyed by, see [`Held`].
    fn held(&self, node: NodeId) -> Held {
        match self.graph.node(node).op {
            Op::Constant(bits) => Held::Constant(bits),
            _ => Held::Node(node),
        }
    }

    /// `o.x = v` adding slot `slot`, the object leaving in layout `to` ([`Op::AddField`]).
    fn add_field(
        &mut self,
        slot: u32,
        to: u32,
        capacity: rockjumper_jit::layout::Capacity,
        inputs: Vec<NodeId>,
    ) -> NodeId {
        /// The longest first run the lowering fills in line, a store an instruction.
        const SPILL_IN_LINE: u32 = 16;
        let room = if slot < u32::from(capacity.slots()) {
            None
        } else {
            self.engine
                .shapes
                .room_after(crate::heap::shape::ShapeId::from_raw(to), slot as usize + 1)
        };
        let room = room.map_or(0, |wanted| {
            (wanted as u32 - u32::from(capacity.slots())).max(4)
        });
        let room = if room <= SPILL_IN_LINE { room } else { 0 };
        self.add(
            Op::AddField {
                slot,
                to,
                capacity,
                room,
            },
            inputs,
            Repr::None,
            Type::Never,
        )
    }

    fn capacity(&self, shape: u32) -> rockjumper_jit::layout::Capacity {
        self.engine
            .shapes
            .get(crate::heap::shape::ShapeId::from_raw(shape))
            .capacity
    }

    /// A capacity that places slot `slot` of `object` where its record has it.
    fn capacity_for(&self, object: NodeId, slot: u32) -> Option<rockjumper_jit::layout::Capacity> {
        use rockjumper_jit::layout::slot_place;
        if let Some(capacity) = self.capacity_of(object) {
            return Some(capacity);
        }
        let layouts = self.known.possible(self.held(object))?;
        let first = self.capacity(layouts[0]);
        let place = slot_place(slot, first);
        layouts
            .iter()
            .all(|&shape| slot_place(slot, self.capacity(shape)) == place)
            .then_some(first)
    }

    /// What a field at `slot` holds, as a type and maybe a stable layout.
    fn field_holds(&mut self, object: NodeId, slot: u32) -> (Type, Option<FieldFact>) {
        let Some(layouts) = self.known.possible(self.held(object)) else {
            return (Type::Any, None);
        };
        self.field_holds_under(&layouts, slot)
    }

    /// [`Builder::field_holds`] for an object of one of `layouts` with one owner.
    fn field_holds_under(&mut self, layouts: &[u32], slot: u32) -> (Type, Option<FieldFact>) {
        self.field_holds_at(layouts.iter().map(|&layout| (layout, slot)))
    }

    /// What the fields of an object of one of several layouts hold together, each a layout and
    /// the slot it keeps the field in.
    fn field_holds_at(
        &mut self,
        places: impl IntoIterator<Item = (u32, u32)>,
    ) -> (Type, Option<FieldFact>) {
        use crate::heap::shape::Rep;
        let mut owners = Vec::new();
        let mut fit: Option<crate::heap::shape::Fit> = None;
        for (layout, slot) in places {
            let Some(owner) = self.slot_owner(layout, slot) else {
                return (Type::Any, None);
            };
            let held = self.engine.shapes.get(owner).fit();
            if held.rep == Rep::None {
                return (Type::Any, None);
            }
            fit = Some(fit.map_or(held, |fit| fit.join(held)));
            if !owners.contains(&owner) {
                owners.push(owner);
            }
        }
        let Some(fit) = fit else {
            return (Type::Any, None);
        };
        let (ty, layout): (Type, Option<FieldFact>) = match fit.rep {
            Rep::Smi => (Type::Int32, None),
            Rep::Number => (Type::Number, None),
            // An object, `null` or `undefined` keeps its type, and the layout is known where an
            // object.
            Rep::Object | Rep::ObjectOrNullish => {
                let typed = fit
                    .field_type
                    .is_some()
                    .then(|| self.engine.shapes.try_get(fit.field_type))
                    .flatten();
                let stable = typed.is_some_and(super::super::heap::shape::Shape::stable);
                let fact = FieldFact {
                    layout: if stable {
                        fit.field_type.raw()
                    } else {
                        rockjumper_jit::layout::NONE_ID
                    },
                    owners: owners.iter().map(|owner| owner.raw()).collect(),
                    nullable: fit.rep == Rep::ObjectOrNullish,
                    array: typed.is_some_and(super::super::heap::shape::Shape::array),
                };
                return (Type::Any, Some(fact));
            }
            Rep::Tagged | Rep::None | Rep::Nullish => return (Type::Any, None),
        };
        if self.validity_byte().is_none() {
            return (Type::Any, None);
        }
        for owner in owners {
            self.depend_field(owner.raw());
        }
        (ty, layout)
    }

    /// A value made to fit the field it is stored into ([`Op::FitField`]).
    ///
    /// The field widens out of line, and the body leaves only where that took a fact from it.
    fn fitted(&mut self, owner: Option<crate::heap::shape::ShapeId>, value: NodeId) -> NodeId {
        self.fitted_on(owner, value, None)
    }

    /// [`Builder::fitted`] for an object of layout `when` only.
    fn fitted_on(
        &mut self,
        owner: Option<crate::heap::shape::ShapeId>,
        value: NodeId,
        when: Option<(NodeId, u32)>,
    ) -> NodeId {
        use crate::heap::shape::Rep;
        // A value checked to be an integer is stored as one, tagged again from the integer, so the
        // store's barrier knows it is no reference.
        let value = match self.known.ints.get(&self.held(value)) {
            Some(&int)
                if self.graph.node(value).repr == Repr::Tagged
                    && !matches!(self.graph.node(value).op, Op::Constant(_)) =>
            {
                self.tag_int32(int)
            }
            _ => value,
        };
        let Some(owner) = owner else { return value };
        let fit = self.engine.shapes.get(owner).fit();
        if fit.rep == Rep::Tagged {
            return value;
        }
        if let Op::Constant(bits) = self.graph.node(value).op
            && self.engine.fits(fit, Value::from_bits(bits))
        {
            return value;
        }
        let (repr, ty) = (self.graph.node(value).repr, self.graph.node(value).ty);
        let key = self.held(value);
        let nullish = matches!(ty, Type::Null | Type::Undefined);
        let layout = fit.field_type.is_some().then(|| fit.field_type.raw());
        let checked_int = self.known.ints.contains_key(&key);
        let checked_number = checked_int || self.known.floats.contains_key(&key);
        let proven = match fit.rep {
            Rep::Smi => {
                repr == Repr::Int32 || repr == Repr::Tagged && ty == Type::Int32 || checked_int
            }
            Rep::Number => {
                matches!(repr, Repr::Int32 | Repr::Float64)
                    || repr == Repr::Tagged && ty.is_number()
                    || checked_number
            }
            Rep::Nullish => nullish,
            Rep::Object if fit.field_type.is_none() => {
                self.is_object(value) || self.fits_as_read(key, None, false)
            }
            Rep::Object => {
                self.known.shapes.get(&key) == Some(&fit.field_type.raw())
                    || self.fits_as_read(key, layout, false)
            }
            Rep::ObjectOrNullish if fit.field_type.is_none() => {
                nullish || self.is_object(value) || self.fits_as_read(key, None, true)
            }
            Rep::ObjectOrNullish => {
                nullish
                    || self.known.shapes.get(&key) == Some(&fit.field_type.raw())
                    || self.fits_as_read(key, layout, true)
            }
            Rep::None | Rep::Tagged => false,
        };
        if proven {
            // A field that has held a double takes a double as it is, as its readers take either
            // form.
            if fit.rep == Rep::Number {
                if repr == Repr::Float64 {
                    return self.tag_float64_bits(value);
                }
                if self.graph.node(value).op == Op::TagFloat64 {
                    let double = self.graph.node(value).inputs[0];
                    return self.tag_float64_bits(double);
                }
            }
            return value;
        }
        // The value as the engine holds it, the field's question is one of its tag.
        let boxed = match repr {
            Repr::Int32 => self.tag_int32(value),
            Repr::Float64 => self.tag_float64(value),
            Repr::Bool => self.tag_bool(value),
            _ => value,
        };
        match self.validity_byte() {
            Some(body) => {
                let (inputs, when) = match when {
                    Some((object, layout)) => (vec![boxed, object], layout),
                    None => (vec![boxed], rockjumper_jit::layout::NONE_ID),
                };
                let op = Op::FitField {
                    owner: owner.raw(),
                    rep: fit.rep as u8,
                    layout: fit.field_type.raw(),
                    body,
                    when,
                };
                self.guarded(op, inputs, Repr::None, Type::Never);
            }
            // No byte to leave by where a widening takes a fact, the interpreter stores this one.
            None => {
                self.guarded(Op::SoftDeopt, Vec::new(), Repr::None, Type::Never);
            }
        }
        boxed
    }

    /// Whether a value read from a field holds what this one does ([`FieldFact`]).
    fn fits_as_read(&mut self, key: Held, layout: Option<u32>, nullish: bool) -> bool {
        let Some(fact) = self.known.fields_of_objects.get(&key).cloned() else {
            return false;
        };
        (nullish || !fact.nullable)
            && layout.is_none_or(|layout| fact.layout == layout)
            && self.rely_on_field(&fact, layout.is_some())
    }

    /// The layout whose transition added the field at `slot`, which keeps what it holds.
    fn slot_owner(&self, shape: u32, slot: u32) -> Option<crate::heap::shape::ShapeId> {
        self.engine
            .shapes
            .slot_owner(crate::heap::shape::ShapeId::from_raw(shape), slot)
    }

    /// The owner of the field a store case writes.
    fn case_owner(&self, case: StoreCase) -> Option<crate::heap::shape::ShapeId> {
        if case.adds() {
            Some(crate::heap::shape::ShapeId::from_raw(case.to))
        } else {
            self.slot_owner(case.shape, case.slot)
        }
    }

    /// A value checked to fit the field a store under several layouts writes.
    ///
    /// Each case is asked only of an object of its layout ([`Op::FitField`]'s `when`).
    fn fitted_all(
        &mut self,
        object: NodeId,
        cases: impl IntoIterator<Item = (u32, Option<crate::heap::shape::ShapeId>)>,
        mut value: NodeId,
    ) -> NodeId {
        let mut owners: Vec<(crate::heap::shape::ShapeId, Vec<u32>)> = Vec::new();
        for (layout, owner) in cases {
            let Some(owner) = owner else { continue };
            match owners.iter_mut().find(|(held, _)| *held == owner) {
                Some((_, layouts)) => layouts.push(layout),
                None => owners.push((owner, vec![layout])),
            }
        }
        let several = owners.len() > 1;
        for (owner, layouts) in owners {
            let when = (several && layouts.len() == 1).then(|| (object, layouts[0]));
            value = self.fitted_on(Some(owner), value, when);
        }
        value
    }

    /// Whether every case puts its slot in the same place.
    fn one_place<'c>(
        cases: impl IntoIterator<Item = (u32, rockjumper_jit::layout::Capacity)> + 'c,
    ) -> bool {
        let mut places = cases
            .into_iter()
            .map(|(slot, capacity)| rockjumper_jit::layout::slot_place(slot, capacity));
        let Some(first) = places.next() else {
            return true;
        };
        places.all(|place| place == first)
    }

    /// How many slots `object`'s record holds, where the code knows it whatever its layout.
    fn capacity_of(&self, object: NodeId) -> Option<rockjumper_jit::layout::Capacity> {
        match &self.graph.node(object).op {
            Op::NewObject { capacity, .. } => return Some(*capacity),
            Op::NewClosure {
                capacity: slots, ..
            }
            | Op::NewArray { slots, .. }
            | Op::NewArrayOfLength { slots, .. } => {
                return Some(rockjumper_jit::layout::Capacity::full(*slots));
            }
            // The literal's own body's, which is not this one's where it was written out in place.
            &Op::Runtime(RuntimeCall::NewObjectConst { code, index }) => {
                let code = self.engine.codes.get(CodeId::from_raw(code));
                let count = match code.constants.get(index as usize) {
                    Some(Constant::Object { keys }) => keys.len(),
                    _ => return None,
                };
                return Some(crate::heap::object::capacity::literal(count));
            }
            &Op::Constant(bits) if Value::from_bits(bits).is_object() => {
                let id =
                    crate::heap::object::ObjectId::from_raw(Value::from_bits(bits).as_handle());
                if let Some(held) = self.engine.objects.try_get(id) {
                    return Some(held.capacity());
                }
            }
            _ => {}
        }
        let layouts = self.known.possible(self.held(object))?;
        let first = self.capacity(layouts[0]);
        layouts
            .iter()
            .all(|&shape| self.capacity(shape) == first)
            .then_some(first)
    }

    fn constant(&mut self, bits: u64) -> NodeId {
        let ty = match bits {
            UNDEFINED => Type::Undefined,
            NULL => Type::Null,
            TRUE | FALSE => Type::Bool,
            _ => {
                let value = Value::from_bits(bits);
                if value.as_int().is_some() {
                    Type::Int32
                } else if value.is_number() {
                    Type::Number
                } else if value.is_string() {
                    Type::String
                } else if value.is_object() {
                    Type::Object
                } else {
                    Type::Any
                }
            }
        };
        if let Some(&made) = self.constants.get(&bits) {
            return made;
        }
        let made = self.add(Op::Constant(bits), Vec::new(), Repr::Tagged, ty);
        self.constants.insert(bits, made);
        made
    }

    fn push(&mut self, node: NodeId) {
        self.frame.stack.push(node);
    }

    fn pop(&mut self) -> NodeId {
        self.frame
            .stack
            .pop()
            .expect("the shape proved the stack deep enough")
    }

    /// The key a constant canonical string names, unless it is an array index.
    fn constant_name(&self, value: NodeId) -> Option<PropertyKey> {
        let Op::Constant(bits) = self.graph.node(value).op else {
            return None;
        };
        let held = Value::from_bits(bits);
        if !held.is_string() {
            return None;
        }
        let id = crate::heap::string::StringId::from_raw(held.as_handle());
        let text = self.engine.strings.canonical_text(id)?;
        // An index names an element, which the table does not hold.
        if !text.is_empty() && (u16::from(b'0')..=u16::from(b'9')).contains(&text.unit_at(0)) {
            return None;
        }
        Some(PropertyKey::Name(id))
    }

    fn canonical(&self, value: NodeId) -> bool {
        match self.graph.node(value).op {
            // `typeof`'s answer, and a one-unit string from the table of them (`Strings::singles`),
            // so a tokenizer's `c == ' '` is a compare of two words.
            Op::TypeOfTag { .. } | Op::UnitString => true,
            Op::Constant(bits) => {
                let held = Value::from_bits(bits);
                held.is_string()
                    && self
                        .engine
                        .strings
                        .is_canonical(crate::heap::string::StringId::from_raw(held.as_handle()))
            }
            _ => false,
        }
    }

    /// The length of a canonical string constant, `None` for a `typeof` answer.
    fn canonical_length(&self, value: NodeId) -> Option<u32> {
        let Op::Constant(bits) = self.graph.node(value).op else {
            return None;
        };
        let held = Value::from_bits(bits);
        held.is_string().then(|| {
            self.engine
                .strings
                .len_of(crate::heap::string::StringId::from_raw(held.as_handle()))
        })
    }

    /// A canonical string constant's bytes, where it has one to sixteen single-byte units.
    fn canonical_units(&self, value: NodeId) -> Option<[u8; 16]> {
        let Op::Constant(bits) = self.graph.node(value).op else {
            return None;
        };
        let held = Value::from_bits(bits);
        if !held.is_string() {
            return None;
        }
        match self
            .engine
            .strings
            .canonical_text(crate::heap::string::StringId::from_raw(held.as_handle()))?
        {
            rockjumper_syntax::TextRef::Latin1(units) if (1..=16).contains(&units.len()) => {
                let mut held = [0; 16];
                held[..units.len()].copy_from_slice(units);
                Some(held)
            }
            _ => None,
        }
    }

    fn site(&self) -> rockjumper_jit::opt::graph::OperatorSite {
        rockjumper_jit::opt::graph::OperatorSite {
            code: self.id.raw(),
            at: self.at,
        }
    }

    fn failed(&self, what: Failed) -> bool {
        feedback::failed(self.engine, self.id, Site::instruction(self.at), what)
    }

    /// Whether a site's layouts are an open set, instances that each grow their own fields.
    ///
    /// Such a site uses the shared table from its first compile.
    fn open_layouts(&self, layouts: impl Iterator<Item = u32>) -> bool {
        use crate::heap::shape::ShapeId;
        let layouts: smallvec::SmallVec<[ShapeId; Code::SEEN + 1]> =
            layouts.map(ShapeId::from_raw).collect();
        if layouts.len() <= POLYMORPHIC_MOST {
            return false;
        }
        let mut grown_from: smallvec::SmallVec<[ShapeId; Code::SEEN + 1]> =
            smallvec::SmallVec::new();
        for &layout in &layouts {
            let mut at = layout;
            while let Some(held) = self.engine.shapes.try_get(at)
                && held.parent.is_some()
            {
                at = held.parent;
                if layouts.contains(&at) && !grown_from.contains(&at) {
                    grown_from.push(at);
                }
            }
        }
        let mut leaves = 0;
        let mut prototypes: smallvec::SmallVec<[crate::heap::object::ObjectId; Code::SEEN + 1]> =
            smallvec::SmallVec::new();
        for held in layouts
            .iter()
            .filter(|layout| !grown_from.contains(layout))
            .filter_map(|&layout| self.engine.shapes.try_get(layout))
        {
            leaves += 1;
            if !prototypes.contains(&held.proto) {
                prototypes.push(held.proto);
            }
        }
        leaves > POLYMORPHIC_MOST
            && prototypes.len() * 2 <= leaves
            && !prototypes.contains(&self.engine.realm.object_prototype)
    }

    /// An integer form of a tagged value, guarded where it is not one.
    #[expect(
        clippy::wrong_self_convention,
        reason = "converts a node of the graph, not the builder, and adds nodes to do it"
    )]
    fn to_int32(&mut self, value: NodeId) -> NodeId {
        if let Op::Constant(bits) = self.graph.node(value).op
            && let Some(int) = Value::from_bits(bits).as_int()
        {
            return self.add(Op::Int32Constant(int), Vec::new(), Repr::Int32, Type::Int32);
        }
        let node = self.graph.node(value);
        if node.repr == Repr::Int32 {
            return value;
        }
        // The integer this node boxed, taken as it is, so `(a + b) | 0` stays one integer chain the
        // wrap pass can see.
        if node.op == Op::TagInt32 {
            return node.inputs[0];
        }
        // A double, the integer it is exactly, or the body leaves, rather than boxing it only to
        // ask the box whether it holds one.
        let double = if matches!(node.op, Op::TagFloat64 | Op::TagFloat64Bits) {
            Some(node.inputs[0])
        } else {
            (node.repr == Repr::Float64).then_some(value)
        };
        if let Some(double) = double {
            return self.guarded(
                Op::CheckedFloat64ToInt32,
                vec![double],
                Repr::Int32,
                Type::Int32,
            );
        }
        let key = self.held(value);
        if let Some(&int) = self.known.ints.get(&key) {
            return int;
        }
        if node.ty != Type::Int32 {
            self.guarded(Op::CheckInt32, vec![value], Repr::None, Type::Never);
        }
        let int = self.add(Op::UntagToInt32, vec![value], Repr::Int32, Type::Int32);
        self.known.ints.insert(key, int);
        int
    }

    /// A double form of a tagged value, guarded where it is not a number.
    #[expect(
        clippy::wrong_self_convention,
        reason = "converts a node of the graph, not the builder, and adds nodes to do it"
    )]
    fn to_float64(&mut self, value: NodeId) -> NodeId {
        if let Op::Constant(bits) = self.graph.node(value).op
            && Value::from_bits(bits).is_number()
        {
            let number = Value::from_bits(bits).as_number();
            return self.add(
                Op::Float64Constant(number),
                Vec::new(),
                Repr::Float64,
                Type::Number,
            );
        }
        let node = self.graph.node(value);
        if matches!(node.op, Op::TagFloat64 | Op::TagFloat64Bits) {
            return node.inputs[0];
        }
        if node.op == Op::TagInt32 {
            let int = node.inputs[0];
            return self.add(Op::Int32ToFloat64, vec![int], Repr::Float64, Type::Number);
        }
        match node.repr {
            Repr::Float64 => value,
            Repr::Int32 => self.add(Op::Int32ToFloat64, vec![value], Repr::Float64, Type::Number),
            _ => {
                let key = self.held(value);
                if let Some(&double) = self.known.floats.get(&key) {
                    return double;
                }
                // Checked to be an integer already, its double is exact, and nothing is asked.
                if let Some(&int) = self.known.ints.get(&key) {
                    return self.add(Op::Int32ToFloat64, vec![int], Repr::Float64, Type::Number);
                }
                if !self.graph.node(value).ty.is_number() {
                    self.guarded(Op::CheckNumber, vec![value], Repr::None, Type::Never);
                }
                let double = self.add(Op::UntagToFloat64, vec![value], Repr::Float64, Type::Number);
                self.known.floats.insert(key, double);
                double
            }
        }
    }

    /// A side of a sum of doubles, as a double, checked to be a number.
    ///
    /// The truncation turns the check into an integer's below 2^52.
    fn summand(&mut self, value: NodeId) -> NodeId {
        let node = self.graph.node(value);
        if node.repr == Repr::Tagged
            && node.ty == Type::Number
            && !matches!(
                node.op,
                Op::TagFloat64 | Op::TagFloat64Bits | Op::Constant(_)
            )
        {
            self.guarded(Op::CheckNumber, vec![value], Repr::None, Type::Never);
        }
        self.to_float64(value)
    }

    fn tag_int32(&mut self, value: NodeId) -> NodeId {
        self.add(Op::TagInt32, vec![value], Repr::Tagged, Type::Int32)
    }

    fn tag_float64(&mut self, value: NodeId) -> NodeId {
        self.add(Op::TagFloat64, vec![value], Repr::Tagged, Type::Number)
    }

    /// A double for a field of numbers, as its bits, an integral one not made an integer.
    fn tag_float64_bits(&mut self, value: NodeId) -> NodeId {
        self.add(Op::TagFloat64Bits, vec![value], Repr::Tagged, Type::Number)
    }

    fn tag_bool(&mut self, value: NodeId) -> NodeId {
        self.add(Op::TagBool, vec![value], Repr::Tagged, Type::Bool)
    }

    /// The word a value read as unsigned is, `x >>> 0` boxed.
    fn unsigned_word(&self, value: NodeId) -> Option<NodeId> {
        let node = self.graph.node(value);
        let number = self.graph.node(*node.inputs.first()?);
        (node.op == Op::TagFloat64 && number.op == Op::Uint32ToFloat64).then(|| number.inputs[0])
    }

    /// A constant divisor an unsigned word may be divided by, a whole number in `1..2^32`.
    fn word_divisor(&self, value: NodeId) -> Option<u32> {
        let whole = |held: f64| {
            (held.fract() == 0.0 && (1.0..=4_294_967_295.0).contains(&held)).then_some(held as u32)
        };
        match self.graph.node(value).op {
            Op::Constant(bits) => {
                let held = Value::from_bits(bits);
                held.is_number().then(|| whole(held.as_number())).flatten()
            }
            Op::Int32Constant(held) => whole(f64::from(held)),
            Op::Float64Constant(held) => whole(held),
            _ => None,
        }
    }

    /// Whether both operands may be bet on as integers here.
    fn int_bet(&self, left: NodeId, right: NodeId) -> bool {
        let numeric = |ty: Type| matches!(ty, Type::Int32 | Type::Any | Type::Number);
        !self.effected
            && !self.failed(Failed::INT32)
            && !self.failed(Failed::NUMBER)
            && !self.fb.saw(self.at, Code::SAW_DOUBLE | Code::SAW_OTHER)
            && numeric(self.graph.node(left).ty)
            && numeric(self.graph.node(right).ty)
            && self.graph.node(left).ty != Type::Number
            && self.graph.node(right).ty != Type::Number
    }

    /// An operand of a number bet, oddballs and digit strings converted in place where met.
    fn number_at_site(&mut self, value: NodeId, text: bool) -> NodeId {
        if let Some(number) = self.oddball_number(value) {
            return self.add(
                Op::Float64Constant(number),
                Vec::new(),
                Repr::Float64,
                Type::Number,
            );
        }
        let node = self.graph.node(value);
        let known = node.ty.is_number()
            || node.repr != Repr::Tagged
            || matches!(
                node.op,
                Op::TagFloat64 | Op::TagFloat64Bits | Op::TagInt32 | Op::Constant(_)
            );
        if known
            || !(text || self.fb.saw(self.at, Code::SAW_ODDBALL) || self.failed(Failed::NUMBER))
        {
            return self.to_float64(value);
        }
        self.guarded(
            Op::NumberOrOddballToFloat64 { strings: text },
            vec![value],
            Repr::Float64,
            Type::Number,
        )
    }

    /// The number a constant `undefined`, `null` or boolean is, `None` for any other value.
    fn oddball_number(&self, value: NodeId) -> Option<f64> {
        match self.graph.node(value).op {
            Op::Constant(UNDEFINED) => Some(f64::NAN),
            Op::Constant(NULL | FALSE) => Some(0.0),
            Op::Constant(TRUE) => Some(1.0),
            _ => None,
        }
    }

    /// Which sides of a number bet may be strings.
    ///
    /// `None` where no number bet stands.
    fn number_bet_texts(
        &self,
        left: NodeId,
        right: NodeId,
        ordering: bool,
    ) -> Option<(bool, bool)> {
        if self.number_bet(left, right) {
            return Some((false, false));
        }
        // A lost ordering bet over numbers and oddballs is made again with the oddballs converted.
        let lost = self.failed(Failed::NUMBER)
            && (!ordering
                || self.fb.saw(self.at, Code::SAW_OTHER)
                || feedback::given_up(self.engine, self.id, Site::instruction(self.at)));
        // A side known to be `undefined`, `null` or a boolean is its number as it stands.
        let operand = |value: NodeId| {
            matches!(
                self.graph.node(value).ty,
                Type::Int32 | Type::Any | Type::Number
            ) || (ordering && self.oddball_number(value).is_some())
        };
        if self.effected
            || lost
            || self.fb.saw(self.at, Code::SAW_NON_STRING)
            || !operand(left)
            || !operand(right)
        {
            return None;
        }
        let texts = (
            self.fb.saw(self.at, Code::SAW_TEXT_LEFT),
            self.fb.saw(self.at, Code::SAW_TEXT_RIGHT),
        );
        (!(ordering && texts.0 && texts.1)).then_some(texts)
    }

    /// Whether both operands may be taken to `ToInt32` here.
    fn bits_bet(&self, left: NodeId, right: NodeId) -> bool {
        // `undefined` and `null` are known to `ToInt32` too, zero, as the missing arguments of an
        // inlined call are.
        let known = |ty: Type| {
            matches!(
                ty,
                Type::Int32 | Type::Number | Type::Bool | Type::Undefined | Type::Null
            )
        };
        if known(self.graph.node(left).ty) && known(self.graph.node(right).ty) {
            return true;
        }
        let operand = |ty: Type| known(ty) || ty == Type::Any;
        // Only what is neither a number nor an oddball is the engine's.
        !self.effected
            && !self.fb.saw(self.at, Code::SAW_OTHER)
            && operand(self.graph.node(left).ty)
            && operand(self.graph.node(right).ty)
    }

    /// Which sides of a bitwise operator are strings to read as their numbers.
    ///
    /// Where the site met strings beside numbers and nothing whose conversion runs a program, and
    /// the other side is known to be a number or an oddball.
    fn text_bits(&self, left: NodeId, right: NodeId) -> Option<(bool, bool)> {
        let texts = (
            self.fb.saw(self.at, Code::SAW_TEXT_LEFT),
            self.fb.saw(self.at, Code::SAW_TEXT_RIGHT),
        );
        let side = |value: NodeId, text: bool| {
            let ty = self.graph.node(value).ty;
            if text {
                matches!(ty, Type::String | Type::Any)
            } else {
                matches!(
                    ty,
                    Type::Int32 | Type::Number | Type::Bool | Type::Undefined | Type::Null
                )
            }
        };
        (!self.effected
            && (texts.0 || texts.1)
            && !self.fb.saw(self.at, Code::SAW_NON_STRING)
            && !self.failed(Failed::STRING)
            && side(left, texts.0)
            && side(right, texts.1))
        .then_some(texts)
    }

    /// A side met as a string, checked and read as its number, else the side as it is.
    fn text_number(&mut self, value: NodeId, text: bool) -> NodeId {
        if !text {
            return value;
        }
        self.guard_string(value);
        self.add(
            Op::Runtime(RuntimeCall::StringToNumber),
            vec![value],
            Repr::Tagged,
            Type::Number,
        )
    }

    /// A side known to be a number beside one known to be a string, as the two.
    ///
    /// Or beside one of any kind where the loose equality met pairs it converts, checked to be a
    /// string here.
    fn number_beside_text(&mut self, left: NodeId, right: NodeId) -> Option<(NodeId, NodeId)> {
        let number = |builder: &Self, value: NodeId| builder.graph.node(value).ty.is_number();
        let text = |builder: &Self, value: NodeId| {
            builder.graph.node(value).ty == Type::String
                || builder.known.strings.contains(&builder.held(value))
        };
        let (number, text) = if number(self, left) && text(self, right) {
            return Some((left, right));
        } else if number(self, right) && text(self, left) {
            return Some((right, left));
        } else if number(self, left) {
            (left, right)
        } else if number(self, right) {
            (right, left)
        } else {
            return None;
        };
        let met = self.fb.saw(self.at, Code::SAW_COERCED)
            && !self.failed(Failed::STRING)
            && !self.effected
            && self.graph.node(text).ty == Type::Any;
        if !met {
            return None;
        }
        self.guard_string(text);
        Some((number, text))
    }

    /// Whether `left + right` may be taken to join two strings.
    fn join_bet(&self, left: NodeId, right: NodeId) -> bool {
        let stringy = |ty: Type| matches!(ty, Type::String | Type::Any);
        let (left, right) = (self.graph.node(left).ty, self.graph.node(right).ty);
        if self.effected {
            return false;
        }
        (left == Type::String && right == Type::String)
            || (self.fb.saw(self.at, Code::SAW_JOIN)
                && !self.fb.saw(self.at, Code::SAW_MIXED)
                && !self.fb.saw(self.at, Code::SAW_STRING_LEFT)
                && !self.fb.saw(self.at, Code::SAW_STRING_RIGHT)
                && !self.failed(Failed::STRING)
                && stringy(left)
                && stringy(right))
    }

    /// Whether `left + right` may join a string with a number, and which side is the string.
    fn number_join(&self, left: NodeId, right: NodeId) -> Option<bool> {
        if self.effected {
            return None;
        }
        let (left, right) = (self.graph.node(left).ty, self.graph.node(right).ty);
        let numeric = |ty: Type| matches!(ty, Type::Int32 | Type::Number);
        if left == Type::String && numeric(right) {
            return Some(true);
        }
        if numeric(left) && right == Type::String {
            return Some(false);
        }
        if self.failed(Failed::STRING)
            || self.failed(Failed::NUMBER)
            || self.fb.saw(self.at, Code::SAW_MIXED)
            || self.fb.saw(self.at, Code::SAW_JOIN)
        {
            return None;
        }
        let stringy = |ty: Type| matches!(ty, Type::String | Type::Any);
        let numberish = |ty: Type| matches!(ty, Type::Int32 | Type::Number | Type::Any);
        match (
            self.fb.saw(self.at, Code::SAW_STRING_LEFT),
            self.fb.saw(self.at, Code::SAW_STRING_RIGHT),
        ) {
            (true, false) if stringy(left) && numberish(right) => Some(true),
            (false, true) if numberish(left) && stringy(right) => Some(false),
            _ => None,
        }
    }

    /// Whether `left + right` has joined a string with strings and with numbers both, and which
    /// side is always the string.
    ///
    /// `key + ': ' + value` of a header whose value is a string here and a count there. A side
    /// known to be a string needs no bet, so such a site may have met anything else too.
    fn text_or_number_join(&self, left: NodeId, right: NodeId) -> Option<bool> {
        let joined = Code::SAW_JOIN | Code::SAW_STRING_LEFT | Code::SAW_STRING_RIGHT;
        if self.effected || !self.fb.saw(self.at, joined) {
            return None;
        }
        let (left, right) = (self.graph.node(left).ty, self.graph.node(right).ty);
        match (left, right) {
            (Type::String, Type::Any) => return Some(true),
            (Type::Any, Type::String) => return Some(false),
            (Type::Any, Type::Any) => {}
            _ => return None,
        }
        // Neither side known, the one the site always found a string is bet to be one.
        if self.failed(Failed::STRING)
            || !self.fb.saw(self.at, Code::SAW_JOIN)
            || self.fb.saw(self.at, Code::SAW_MIXED)
        {
            return None;
        }
        match (
            self.fb.saw(self.at, Code::SAW_STRING_LEFT),
            self.fb.saw(self.at, Code::SAW_STRING_RIGHT),
        ) {
            (true, false) => Some(true),
            (false, true) => Some(false),
            _ => None,
        }
    }

    /// A string joined with what is a string at one time and a number at another, told apart as
    /// the join runs.
    ///
    /// The engine's `+` for anything else. Nothing is bet once a join may have run, so the one
    /// check, of the string side, comes first.
    fn join_text_or_number(&mut self, left: NodeId, right: NodeId, string_left: bool) -> NodeId {
        let (string, value) = if string_left {
            (left, right)
        } else {
            (right, left)
        };
        self.guard_string(string);
        let generic = Op::Runtime(RuntimeCall::Binary {
            op: Binary::Add as u8,
            site: self.site(),
        });
        let join = || Op::Runtime(RuntimeCall::JoinStrings { in_place: false });
        let frame = self.frame.clone();
        let is_string = self.add(Op::TypeOfIs(4), vec![value], Repr::Bool, Type::Bool);
        self.either(
            is_string,
            Type::String,
            |builder| builder.effect(join(), vec![left, right], Repr::Tagged, Type::String),
            |builder| {
                builder.frame.clone_from(&frame);
                let is_number = builder.add(Op::TypeOfIs(3), vec![value], Repr::Bool, Type::Bool);
                let inner = builder.frame.clone();
                builder.either(
                    is_number,
                    Type::String,
                    |builder| {
                        let text = builder.add(
                            Op::Runtime(RuntimeCall::NumberToString),
                            vec![value],
                            Repr::Tagged,
                            Type::String,
                        );
                        let (first, second) = if string_left {
                            (string, text)
                        } else {
                            (text, string)
                        };
                        builder.effect(join(), vec![first, second], Repr::Tagged, Type::String)
                    },
                    |builder| {
                        builder.frame.clone_from(&inner);
                        // A string on one side makes the answer one, whatever the other is.
                        builder.effect(generic, vec![left, right], Repr::Tagged, Type::String)
                    },
                )
            },
        )
    }

    /// A number boxed as the engine takes one, checked where not known.
    fn boxed_number(&mut self, value: NodeId) -> NodeId {
        let node = self.graph.node(value);
        match node.repr {
            Repr::Int32 => self.tag_int32(value),
            Repr::Float64 => self.tag_float64(value),
            _ => {
                if !matches!(node.ty, Type::Int32 | Type::Number) {
                    self.guarded(Op::CheckNumber, vec![value], Repr::None, Type::Never);
                }
                value
            }
        }
    }

    /// Whether a strict equality has compared only numbers.
    fn saw_numbers(&self) -> bool {
        self.fb.saw(self.at, Code::SAW_LEFT_VALUE)
            && self.fb.saw(self.at, Code::SAW_RIGHT_VALUE)
            && !self.fb.saw(self.at, Code::SAW_OTHER)
    }

    /// Whether a loose equality has compared only two strings at this site.
    fn texts_only(&self, left: NodeId, right: NodeId) -> bool {
        let elsewhere = |value: NodeId| {
            matches!(
                self.graph.node(value).ty,
                Type::Int32
                    | Type::Number
                    | Type::Bool
                    | Type::Undefined
                    | Type::Null
                    | Type::Object
            )
        };
        !self.effected
            && !self.failed(Failed::STRING)
            && self.fb.saw(self.at, Code::SAW_OTHER)
            && !self.fb.saw(
                self.at,
                Code::SAW_NOT_TEXT | Code::SAW_DOUBLE | Code::SAW_REFERENCE,
            )
            && !elsewhere(left)
            && !elsewhere(right)
    }

    /// Whether an ordering has met only strings on both sides.
    fn ordered_texts(&self, left: NodeId, right: NodeId) -> bool {
        let text = |value: NodeId| matches!(self.graph.node(value).ty, Type::String | Type::Any);
        !self.effected
            && !self.failed(Failed::STRING)
            && self.fb.saw(self.at, Code::SAW_TEXT_LEFT)
            && self.fb.saw(self.at, Code::SAW_TEXT_RIGHT)
            && !self.fb.saw(
                self.at,
                Code::SAW_DOUBLE | Code::SAW_ODDBALL | Code::SAW_NON_STRING,
            )
            && text(left)
            && text(right)
    }

    /// Whether an arithmetic operator's operands may be bet to be bigints.
    fn bigint_bet(&self, op: Binary, left: NodeId, right: NodeId) -> bool {
        let unknown = |value: NodeId| self.graph.node(value).ty == Type::Any;
        let (bigint, other) = if op == Binary::Add {
            (
                Code::SAW_MIXED,
                Code::SAW_DOUBLE
                    | Code::SAW_JOIN
                    | Code::SAW_STRING_LEFT
                    | Code::SAW_STRING_RIGHT
                    | Code::SAW_NOT_BIGINT,
            )
        } else {
            (
                Code::SAW_NON_STRING,
                Code::SAW_DOUBLE
                    | Code::SAW_ODDBALL
                    | Code::SAW_TEXT_LEFT
                    | Code::SAW_TEXT_RIGHT
                    | Code::SAW_NOT_BIGINT,
            )
        };
        !self.effected
            && !self.failed(Failed::SHAPE)
            && self.fb.saw(self.at, bigint)
            && !self.fb.saw(self.at, other)
            && unknown(left)
            && unknown(right)
    }

    /// Which side of an ordering is zero, where the other may be bet a bigint.
    fn bigint_against_zero(&self, left: NodeId, right: NodeId) -> Option<bool> {
        let zero = |value: NodeId| match self.graph.node(value).op {
            Op::Int32Constant(0) => true,
            Op::Constant(bits) => Value::from_bits(bits).as_int() == Some(0),
            _ => false,
        };
        let unknown = |value: NodeId| self.graph.node(value).ty == Type::Any;
        let other = Code::SAW_DOUBLE
            | Code::SAW_ODDBALL
            | Code::SAW_TEXT_LEFT
            | Code::SAW_TEXT_RIGHT
            | Code::SAW_NOT_BIGINT;
        if self.effected
            || self.failed(Failed::SHAPE)
            || !self.fb.saw(self.at, Code::SAW_NON_STRING)
            || self.fb.saw(self.at, other)
        {
            return None;
        }
        if zero(left) && unknown(right) {
            Some(true)
        } else if zero(right) && unknown(left) {
            Some(false)
        } else {
            None
        }
    }

    /// Whether an ordering's operands may be bet to be bigints ([`Op::BigIntLessThan`]).
    fn ordered_bigints(&self, left: NodeId, right: NodeId) -> bool {
        let unknown = |value: NodeId| self.graph.node(value).ty == Type::Any;
        let other = Code::SAW_DOUBLE
            | Code::SAW_ODDBALL
            | Code::SAW_TEXT_LEFT
            | Code::SAW_TEXT_RIGHT
            | Code::SAW_NOT_BIGINT;
        !self.effected
            && !self.failed(Failed::SHAPE)
            && self.fb.saw(self.at, Code::SAW_NON_STRING)
            && !self.fb.saw(self.at, other)
            && unknown(left)
            && unknown(right)
    }

    /// Whether `left + right` may be bet to add numbers, `undefined`, `null` and booleans.
    fn oddball_sum(&self, left: NodeId, right: NodeId) -> bool {
        let operand = |ty: Type| {
            matches!(
                ty,
                Type::Int32 | Type::Number | Type::Bool | Type::Undefined | Type::Null | Type::Any
            )
        };
        !self.effected
            && !self.failed(Failed::NUMBER)
            && self.fb.saw(self.at, Code::SAW_MIXED)
            && self.fb.saw(self.at, Code::SAW_NOT_BIGINT)
            && !self.fb.saw(
                self.at,
                Code::SAW_MIXED_VALUE
                    | Code::SAW_JOIN
                    | Code::SAW_STRING_LEFT
                    | Code::SAW_STRING_RIGHT,
            )
            && operand(self.graph.node(left).ty)
            && operand(self.graph.node(right).ty)
    }

    /// An operand of [`Builder::oddball_sum`], as a double.
    fn number_or_oddball(&mut self, value: NodeId) -> NodeId {
        let node = self.graph.node(value);
        if node.ty.is_number()
            || node.repr != Repr::Tagged
            || matches!(node.op, Op::TagFloat64 | Op::TagFloat64Bits | Op::TagInt32)
        {
            return self.to_float64(value);
        }
        self.guarded(
            Op::NumberOrOddballToFloat64 { strings: false },
            vec![value],
            Repr::Float64,
            Type::Number,
        )
    }

    fn number_bet(&self, left: NodeId, right: NodeId) -> bool {
        let numeric = |ty: Type| matches!(ty, Type::Int32 | Type::Any | Type::Number);
        !self.effected
            && !self.failed(Failed::NUMBER)
            && !self.fb.saw(self.at, Code::SAW_OTHER)
            && numeric(self.graph.node(left).ty)
            && numeric(self.graph.node(right).ty)
    }

    fn micro(&mut self, micro: Micro) -> Result<(), Refusal> {
        use Micro as M;
        match micro {
            M::Undefined => {
                let node = self.constant(UNDEFINED);
                self.push(node);
            }
            M::Null => {
                let node = self.constant(NULL);
                self.push(node);
            }
            M::Bool(held) => {
                let node = self.constant(if held { TRUE } else { FALSE });
                self.push(node);
            }
            M::Empty => {
                let node = self.constant(EMPTY_BITS);
                self.push(node);
            }
            M::Int(value) => {
                let node = self.constant(Value::int(value).bits());
                self.push(node);
            }
            // The realm's own native, which no program can reach and so none can change, a
            // constant.
            M::Intrinsic(id) => {
                let Some(&native) = self.engine.realm.privileged_natives.get(id as usize) else {
                    refuse!("an engine operation this realm does not have");
                };
                let node = self.constant(Value::object(native.raw()).bits());
                self.push(node);
            }
            M::Constant(index) => {
                let bits = match self.code.constants.get(index as usize) {
                    Some(Constant::Number(number)) => Value::number(*number).bits(),
                    Some(Constant::String(string)) => Value::string(string.raw()).bits(),
                    // A literal's bigint, made once and shared by every run of the code, kept by
                    // the body's roots as any constant it names.
                    Some(Constant::BigInt(id)) => Value::bigint(id.raw()).bits(),
                    other => refuse!("a constant this compiler does not take: {other:?}"),
                };
                let node = self.constant(bits);
                self.push(node);
            }
            // The local a read-only `arguments` is in, read after it was set, standing for the
            // object, not the phi a loop's header made of it ([`arguments_read_only`]).
            M::Local { slot, .. }
                if self.arguments_alias == Some(slot) && self.arguments_stay_unmade() =>
            {
                let unmade = self.constant(rockjumper_jit::layout::ARGUMENTS_UNMADE);
                self.push(unmade);
            }
            M::Local { slot, checked } => {
                let value = self.frame.locals[slot as usize];
                if checked && self.graph.node(value).op == Op::Constant(EMPTY_BITS) {
                    refuse!("a read of a binding in its dead zone");
                }
                let value = if checked && !matches!(self.graph.node(value).op, Op::Constant(_)) {
                    self.initialized(value)
                } else {
                    value
                };
                self.push(value);
            }
            // A `let` written in its dead zone throws in the interpreter, after the check hands the
            // body back. An assignment to a `const` is an instruction of its own.
            M::SetLocal {
                slot,
                binding,
                keep,
            } => {
                if binding == Binding::Checked {
                    let held = self.frame.locals[slot as usize];
                    if !matches!(self.graph.node(held).op, Op::Constant(bits) if bits != EMPTY_BITS)
                    {
                        self.initialized(held);
                    }
                }
                let value = if keep {
                    *self.frame.stack.last().expect("a value to store")
                } else {
                    self.pop()
                };
                self.frame.locals[slot as usize] = value;
            }
            M::ClearLocals { from, count } => {
                let hole = self.constant(EMPTY_BITS);
                for slot in from..from + count {
                    self.frame.locals[slot as usize] = hole;
                }
            }
            M::Pop(n) => {
                for _ in 0..n {
                    self.pop();
                }
            }
            M::Peek(back) => {
                let value = self.frame.stack[self.frame.stack.len() - 1 - back as usize];
                self.push(value);
            }
            M::Swap => {
                let len = self.frame.stack.len();
                self.frame.stack.swap(len - 1, len - 2);
            }
            M::Rot3Down => {
                let len = self.frame.stack.len();
                self.frame.stack[len - 3..].rotate_left(1);
            }
            M::This => {
                let this = self.this()?;
                let this = if self
                    .code
                    .flags
                    .contains(crate::bytecode::CodeFlags::DERIVED)
                {
                    self.bound_this(this)?
                } else {
                    this
                };
                self.push(this);
            }
            M::SuperConstructor => self.super_constructor(),
            M::SuperCall { argc } => self.super_call(argc)?,
            M::SuperCallSpread => self.super_call_spread()?,
            M::BindThis => self.bind_this()?,
            M::InitializeInstance => {
                let instance = self.pop();
                let function = self.pop();
                if !self.inline_initializer(function, instance)?
                    && !self.private_methods_in_place(function, instance)
                {
                    self.field_initializers(function, instance);
                    self.push(instance);
                }
            }
            // A rest parameter, the caller's arguments from `from` on, the argument nodes a callee
            // written out in place was handed, or the words the caller left.
            M::RestArgs { from } => {
                // Handed on whole, no array, only what a hand-back makes one of.
                if self.uses.rest.is_some() {
                    let marker =
                        self.constant(rockjumper_jit::layout::REST_FORWARDED | u64::from(from));
                    self.push(marker);
                    return Ok(());
                }
                let array = self.rest_array(from);
                self.push(array);
            }
            M::GetArguments => {
                if let Some(length) = self.arguments_length() {
                    self.push(length);
                    return Ok(());
                }
                if let Some(element) = self.arguments_element() {
                    self.push(element);
                    return Ok(());
                }
                // Read-only, unmapped and in a body that never stops, the hole stands for the
                // object. A mapped one's elements are the parameters as they are now.
                let suspends =
                    crate::bytecode::CodeFlags::GENERATOR.union(crate::bytecode::CodeFlags::ASYNC);
                if self.arguments_read_only
                    && self.code.mapped_params.is_empty()
                    && !self.code.flags.intersects(suspends)
                {
                    // Written out in place of a call with many arguments, the object is their
                    // nodes' array, made once a call ([`Builder::make_arguments`]).
                    let unmade = if self.arguments_stay_unmade() {
                        self.constant(rockjumper_jit::layout::ARGUMENTS_UNMADE)
                    } else {
                        self.arguments()
                    };
                    self.push(unmade);
                    return Ok(());
                }
                // A mapped one handed to `slice` from past its parameters, whose elements there are
                // the caller's words alone.
                if self.arguments_read_only
                    && !self.code.flags.intersects(suspends)
                    && self.arguments_stay_unmade()
                    && self.sliced_past_parameters()
                {
                    let unmade = self.constant(rockjumper_jit::layout::ARGUMENTS_UNMADE);
                    self.push(unmade);
                    return Ok(());
                }
                let arguments = self.arguments();
                self.push(arguments);
            }
            // What the name means from here on. Never the hole, which would mean "not made yet".
            M::SetArguments => {
                let value = self.pop();
                let value = if self.graph.node(value).op == Op::Constant(EMPTY_BITS) {
                    self.constant(UNDEFINED)
                } else {
                    value
                };
                let at = self
                    .uses
                    .arguments
                    .ok_or("`arguments` set in a body that never mentions it")?;
                self.frame.special[at] = value;
            }
            // `f.apply(t, arguments)` and `Reflect.apply(f, t, arguments)` forward the caller's
            // words where the site calls the realm's own, and otherwise make the object and leave
            // the call to the interpreter.
            M::CallArguments | M::ReflectArguments => {
                let reflect = matches!(micro, M::ReflectArguments);
                if let Some(argc) = self.apply_in_place(reflect) {
                    let called = self.call(argc);
                    self.forwarding.set(false);
                    self.forwarded_small.set(false);
                    return called;
                }
                if let Some(answer) = self.forward_apply(reflect) {
                    self.push(answer);
                    return Ok(());
                }
                let arguments = self.arguments();
                // The callee and its receiver, and one operand more for `Reflect.apply`.
                let operands = if reflect { 4 } else { 3 };
                let at = self.frame.stack.len() - operands;
                let mut inputs: Vec<NodeId> = self.frame.stack.drain(at..).collect();
                inputs.push(arguments);
                let argc = operands as u32 - 1;
                let answer = self.effect(Op::Invoke { argc }, inputs, Repr::Tagged, Type::Any);
                self.push(answer);
            }
            M::CallSpread => {
                if self.forwarded(
                    *self
                        .frame
                        .stack
                        .last()
                        .ok_or("a spread call with no list")?,
                ) {
                    return self.call_forwarded();
                }
                if let Some((list, from)) = self.forwarded_tail.take() {
                    debug_assert_eq!(
                        self.frame.stack.last(),
                        Some(&list),
                        "the list the rest ended"
                    );
                    let argc = self
                        .spread_in_place()
                        .ok_or("a forwarded tail's list of known elements")?;
                    let at = self.frame.stack.len() - argc as usize;
                    let leading: Vec<NodeId> = self.frame.stack.drain(at..).collect();
                    self.call_words(from, leading);
                    return Ok(());
                }
                if let Some(argc) = self.spread_in_place() {
                    return self.call(argc);
                }
                let array = self.pop();
                let this = self.pop();
                let callee = self.pop();
                // Spread in place where the list is the one this call gathered.
                let call = match self
                    .engine
                    .shapes
                    .array_root_of(self.engine.realm.array_prototype)
                {
                    Some(shape) => RuntimeCall::CallSpreadArray { shape: shape.raw() },
                    None => RuntimeCall::CallSpread,
                };
                let answer = self.effect(
                    Op::Runtime(call),
                    vec![callee, this, array],
                    Repr::Tagged,
                    Type::Any,
                );
                self.push(answer);
            }
            // The argument the caller passed, `undefined` where it passed none, read where the
            // caller left it rather than from the parameter's binding.
            M::Argument(index) => {
                // An argument's place is a word offset from the frame, which past this many words
                // no instruction holds.
                if index > ARGUMENT_MOST {
                    refuse!("an argument past every frame offset");
                }
                let argument = if let Some(inline) = &self.inline {
                    match inline.args.get(index as usize).copied() {
                        Some(argument) => argument,
                        None => self.constant(UNDEFINED),
                    }
                } else {
                    let argc = self.frame.special[ARGC];
                    self.add(Op::Parameter(index), vec![argc], Repr::Tagged, Type::Any)
                };
                self.push(argument);
            }
            M::GetProp { site } => self.get_prop(site)?,
            M::GetPrivate { site } => self.get_private(site),
            M::SetPrivate { site } => self.set_private(site),
            M::DefinePrivate { site } => self.define_private(site),
            // A class is made and filled in the engine's way, as the interpreter does, each step a
            // call. What stays of the class being made, the class and its prototype, stays pushed.
            M::MakeClassPair => {
                let constructor = self.pop();
                let heritage = self.pop();
                let scope = self.scope_at(0);
                let call = RuntimeCall::MakeClass {
                    code: self.id.raw(),
                    at: self.at,
                };
                let inputs = vec![heritage, constructor, scope];
                let class = self.effect(Op::Runtime(call), inputs, Repr::Tagged, Type::Object);
                let prototype = self.effect(
                    Op::Runtime(RuntimeCall::ClassPrototype),
                    vec![class],
                    Repr::Tagged,
                    Type::Object,
                );
                self.push(class);
                self.push(prototype);
            }
            M::DefineMethod { kind } => {
                let function = self.pop();
                let key = self.pop();
                let target = self.pop();
                self.effect(
                    Op::Runtime(RuntimeCall::DefineMethod { kind }),
                    vec![target, key, function],
                    Repr::None,
                    Type::Never,
                );
                self.push(target);
            }
            M::DefineField { kind } => {
                let value = self.pop();
                let key = self.pop();
                let prototype = self.pop();
                let constructor = self.pop();
                self.effect(
                    Op::Runtime(RuntimeCall::DefineField { kind }),
                    vec![constructor, prototype, key, value],
                    Repr::None,
                    Type::Never,
                );
                self.push(constructor);
                self.push(prototype);
            }
            M::SetInitializer => {
                let initializer = self.pop();
                let prototype = self.pop();
                let constructor = self.pop();
                self.effect(
                    Op::Runtime(RuntimeCall::SetInitializer),
                    vec![constructor, prototype, initializer],
                    Repr::None,
                    Type::Never,
                );
                self.push(constructor);
                self.push(prototype);
            }
            M::DeferStatic { slot } => {
                let held = self.pop();
                let key = self.pop();
                let prototype = self.pop();
                let constructor = self.pop();
                let list = self.frame.locals[slot as usize];
                self.effect(
                    Op::Runtime(RuntimeCall::DeferStatic),
                    vec![constructor, list, key, held],
                    Repr::None,
                    Type::Never,
                );
                self.push(constructor);
                self.push(prototype);
            }
            M::RunStatics { slot } => {
                let prototype = self.pop();
                let constructor = self.pop();
                let list = self.frame.locals[slot as usize];
                self.effect(
                    Op::Runtime(RuntimeCall::RunStatics),
                    vec![constructor, list],
                    Repr::None,
                    Type::Never,
                );
                self.push(constructor);
                self.push(prototype);
            }
            M::NewPrivateName { index } => {
                let call = RuntimeCall::NewPrivateName {
                    code: self.id.raw(),
                    index,
                };
                let name = self.effect(Op::Runtime(call), Vec::new(), Repr::Tagged, Type::Any);
                self.push(name);
            }
            M::FieldKey { n } => {
                let callee = self.frame.special[CALLEE];
                let key = self.effect(
                    Op::Runtime(RuntimeCall::FieldKey { n }),
                    vec![callee],
                    Repr::Tagged,
                    Type::Any,
                );
                self.push(key);
            }
            M::Initializer => {
                let callee = self.frame.special[CALLEE];
                // A class held as a constant has its initializer for good, made with the class
                // before anything could construct one.
                let initializer = match self.constant_initializer(callee) {
                    Some(bits) => self.constant(bits),
                    None => self.add(Op::Initializer, vec![callee], Repr::Tagged, Type::Any),
                };
                self.push(initializer);
            }
            M::GetElem => self.get_elem()?,
            M::SetElem { keep } => {
                let value = self.pop();
                let key = self.pop();
                let object = self.pop();
                self.set_elem(object, key, value);
                if keep {
                    self.push(value);
                }
            }
            M::New { argc } => self.new_call(argc)?,
            // `new f(...xs)`, of the list's elements where they are known, the engine's construct
            // otherwise.
            M::NewSpread => {
                if let Some(argc) = self.spread_in_place() {
                    return self.new_call(argc);
                }
                let array = self.pop();
                let callee = self.pop();
                let made = self.effect(
                    Op::Runtime(RuntimeCall::NewSpread),
                    vec![callee, array],
                    Repr::Tagged,
                    Type::Object,
                );
                self.push(made);
            }
            M::SetProp { site, keep } => self.set_prop(site, keep),
            M::Var {
                depth,
                index,
                checked,
            } => {
                let value = self.var(depth, index, checked);
                self.push(value);
            }
            // An imported binding is read from the owner's slot, a constant where it is a `const`.
            M::Import { depth, index } => {
                let (scope, index) = match self.module_scope_now() {
                    Some(module) => {
                        let (owner, slot) = self.engine.follow_link(module, index);
                        (
                            self.constant(
                                rockjumper_jit::layout::TAG_SCOPE | u64::from(owner.raw()),
                            ),
                            slot,
                        )
                    }
                    None => (self.scope_at(depth), index),
                };
                if let Some(value) = self.fixed_var(scope, index) {
                    let value = self.constant(value.bits());
                    self.push(value);
                    return Ok(());
                }
                let values = self.scope_values(scope);
                let value = self.add(
                    Op::ScopeVar { index },
                    vec![values],
                    Repr::Tagged,
                    Type::Any,
                );
                let value = self.initialized(value);
                self.push(value);
            }
            M::SetVar {
                depth,
                index,
                binding,
                keep,
            } => {
                let value = if keep {
                    *self.frame.stack.last().expect("a value to store")
                } else {
                    self.pop()
                };
                let scope = self.scope_at(depth);
                let values = self.scope_values(scope);
                if binding == Binding::Checked {
                    let held = self.add(
                        Op::ScopeVar { index },
                        vec![values],
                        Repr::Tagged,
                        Type::Any,
                    );
                    self.initialized(held);
                }
                // A second `super()` throws in the interpreter, after the check that the binding
                // is still the hole hands the body back.
                if binding == Binding::Unbound {
                    let held = self.add(
                        Op::ScopeVar { index },
                        vec![values],
                        Repr::Tagged,
                        Type::Any,
                    );
                    let hole = self.constant(EMPTY_BITS);
                    let unbound = self.add(Op::SameBits, vec![held, hole], Repr::Bool, Type::Bool);
                    self.guarded(Op::CheckTrue, vec![unbound], Repr::None, Type::Never);
                    let pushed = self.frame.pushed.len();
                    if (depth as usize) < pushed {
                        self.this_slot = Some((pushed - 1 - depth as usize, index));
                    }
                }
                self.add(
                    Op::StoreScopeVar { index },
                    vec![scope, values, value],
                    Repr::None,
                    Type::Never,
                );
                self.effected = true;
            }
            M::Callee => {
                let callee = self.frame.special[CALLEE];
                self.push(callee);
            }
            M::NewTarget => {
                let new_target = self.frame.special[NEW_TARGET];
                self.push(new_target);
            }
            M::Home => {
                let home = self.home();
                self.push(home);
            }
            M::GlobalThis => {
                let global = self.constant(self.engine.realm.global_this.bits());
                self.push(global);
            }
            M::Global { site, or_undefined } => {
                // A getter of the global object is written out as a property site's is.
                if let Some(cases) = self.global_getters(site) {
                    let global = self.engine.realm.global;
                    let object = self.constant(Value::object(global.raw()).bits());
                    self.getters(object, &cases, special::INLINED)?;
                } else if let Some(cases) = self.fused_global_getters(site) {
                    // So is one whose answer has its method read in the same instruction. The
                    // read starts the instruction anew, a hand-back from it carrying on halfway
                    // with the getter's answer, which the getter is not called again for.
                    let global = self.engine.realm.global;
                    let object = self.constant(Value::object(global.raw()).bits());
                    self.getters(object, &cases, special::FUSED)?;
                    self.before.clone_from(&self.frame);
                    self.effected = false;
                    self.halfway = true;
                } else {
                    let node = self.global(site, or_undefined);
                    self.push(node);
                }
            }
            M::SetGlobal { site } => self.set_global(site),
            M::Binary(op) => self.binary(op),
            M::Compare(op) => {
                let right = self.pop();
                let left = self.pop();
                let condition = self.compare(op, left, right);
                let boxed = self.tag_bool(condition);
                self.push(boxed);
            }
            M::Unary(op) => self.unary(op)?,
            M::Jump(target) => {
                let frame = self.frame.clone();
                let block = self.block_at(target);
                self.edge(target, frame);
                self.end(End::Goto(block));
            }
            M::Switch { table } => self.switch(table),
            M::Branch { test, target } => self.branch(test, target)?,
            M::GetIterator { line } => {
                let iterable = self.pop();
                if let Some(opened) = self
                    .array_open(iterable)
                    .or_else(|| self.open_by_lines(iterable, line))
                    .or_else(|| self.open_own(iterable, line))
                {
                    let (iterator, next) = opened;
                    let finished = self.constant(FALSE);
                    self.push(iterator);
                    self.push(next);
                    self.push(finished);
                    return Ok(());
                }
                let iterator = self.effect(
                    Op::Runtime(RuntimeCall::OpenIterator),
                    vec![iterable],
                    Repr::Tagged,
                    Type::Any,
                );
                let next = self.add(Op::NameReceiver, Vec::new(), Repr::Tagged, Type::Any);
                let finished = self.constant(FALSE);
                self.push(iterator);
                self.push(next);
                self.push(finished);
            }
            M::IteratorNext { target } => self.iterator_next(target)?,
            // Done whichever way it ends, a throw too, as the interpreter leaves it.
            M::IteratorRest => {
                let unfinished = self.pop();
                let depth = self.frame.stack.len();
                let (iterator, next) = (self.frame.stack[depth - 2], self.frame.stack[depth - 1]);
                let done = self.constant(TRUE);
                self.push(done);
                let array = self.effect(
                    Op::Runtime(RuntimeCall::IteratorRest),
                    vec![iterator, next, unfinished],
                    Repr::Tagged,
                    Type::Object,
                );
                self.push(array);
            }
            M::DebuggerKeyword => {
                self.guarded(Op::CheckNotDebugging, Vec::new(), Repr::None, Type::Never);
            }
            // A coverage counter incremented in place.
            M::CountBlock(slot) => {
                let Some(address) = crate::host::coverage::counter_address(slot) else {
                    refuse!("a coverage counter no session took");
                };
                let global = self.engine.realm.global_this;
                self.constant(global.bits());
                let base = self.add(
                    Op::AddressConstant {
                        address,
                        owner: global.as_handle(),
                    },
                    Vec::new(),
                    Repr::Address,
                    Type::Any,
                );
                let at = self.add(Op::Int32Constant(0), Vec::new(), Repr::Int32, Type::Int32);
                let count = self.add(
                    Op::LoadRaw {
                        kind: 5,
                        order: rockjumper_jit::opt::graph::ByteOrder::Little,
                    },
                    vec![base, at],
                    Repr::Int32,
                    Type::Int32,
                );
                let one = self.add(Op::Int32Constant(1), Vec::new(), Repr::Int32, Type::Int32);
                let more = self.add(
                    Op::Int32AddWrapped,
                    vec![count, one],
                    Repr::Int32,
                    Type::Int32,
                );
                self.add(
                    Op::StoreRaw {
                        kind: 5,
                        order: rockjumper_jit::opt::graph::ByteOrder::Little,
                    },
                    vec![base, at, more],
                    Repr::None,
                    Type::Never,
                );
                self.effected = true;
            }
            // `for await…of`, the async iterator opened by the engine, its `next` called as a call
            // is, and after the `Await` between them the result looked into.
            M::GetAsyncIterator { line } => {
                let iterable = self.pop();
                // An async generator opened from what the lines learned, as a `for…of` opens a
                // generator, itself, and its `next` a constant.
                if let Some((iterator, next)) = self.open_by_lines(iterable, line) {
                    let finished = self.constant(FALSE);
                    self.push(iterator);
                    self.push(next);
                    self.push(finished);
                    return Ok(());
                }
                let iterator = self.effect(
                    Op::Runtime(RuntimeCall::OpenAsyncIterator),
                    vec![iterable],
                    Repr::Tagged,
                    Type::Any,
                );
                let next = self.add(Op::NameReceiver, Vec::new(), Repr::Tagged, Type::Any);
                let finished = self.constant(FALSE);
                self.push(iterator);
                self.push(next);
                self.push(finished);
            }
            M::IteratorSkip => self.iterator_skip(),
            // The step itself, one of the realm's async generators asked directly, its answer
            // coming to this body, or `next` called as it is (`RuntimeCall::NextForAwait`).
            M::IteratorNextRaw => {
                let Some(at) = self.uses.generator else {
                    refuse!("a `for await` step in a body that does not suspend");
                };
                let depth = self.frame.stack.len();
                let (iterator, next) = (self.frame.stack[depth - 3], self.frame.stack[depth - 2]);
                let body = self.frame.special[at];
                // The realm's own `next` asked in the code (`Op::AsyncGeneratorNext`), else the
                // engine's step.
                let own = self.engine.realm.async_generator_next;
                let promise = if own.is_some() {
                    let asked = if self
                        .code
                        .flags
                        .contains(crate::bytecode::CodeFlags::GENERATOR)
                    {
                        4 | 8
                    } else {
                        4
                    };
                    let next_bits = Value::object(own.raw()).bits();
                    self.effect(
                        Op::AsyncGeneratorNext {
                            realm: self.engine.realm_index,
                            next: next_bits,
                            asked,
                        },
                        vec![next, iterator, body],
                        Repr::Tagged,
                        Type::Any,
                    )
                } else {
                    self.effect(
                        Op::Runtime(RuntimeCall::NextForAwait),
                        vec![next, iterator, body],
                        Repr::Tagged,
                        Type::Any,
                    )
                };
                self.push(promise);
            }
            M::IteratorStep { target } => self.iterator_step(target),
            M::AsyncClose { target, quiet } => {
                let finished = self.pop();
                self.pop();
                let iterator = self.pop();
                // A loop that ran to its end has nothing to close, the flag being the constant the
                // step's way out left, where no other way reaches this close.
                let closed = if self.always_true(finished) {
                    self.constant(rockjumper_jit::abi::DONE)
                } else {
                    self.effect(
                        Op::Runtime(RuntimeCall::AsyncClose { quiet }),
                        vec![iterator, finished],
                        Repr::Tagged,
                        Type::Any,
                    )
                };
                let done_bits = self.constant(rockjumper_jit::abi::DONE);
                let nothing = self.add(
                    Op::StrictEqual { content: false },
                    vec![closed, done_bits],
                    Repr::Bool,
                    Type::Bool,
                );
                let skipped = self.frame.clone();
                self.push(closed);
                let waiting = self.frame.clone();
                let then_to = self.block_at(target);
                let else_to = self.block_at(self.at + 1);
                self.edge(target, skipped);
                self.edge(self.at + 1, waiting);
                self.end(End::Branch {
                    condition: nothing,
                    then_to,
                    else_to,
                });
            }
            M::AsyncCloseCheck => {
                let result = self.pop();
                self.effect(
                    Op::Runtime(RuntimeCall::AsyncCloseCheck),
                    vec![result],
                    Repr::None,
                    Type::Never,
                );
            }
            // A stop, the body leaves with the frame as it stood, and the interpreter suspends it.
            M::Suspend { kind } => {
                // The stop before the body, made here where the body makes its own generator. An
                // async `await` queues its own resume where it can.
                use crate::bytecode::CodeFlags;
                let Some(at) = self.uses.generator else {
                    refuse!("a stop in a body that does not suspend");
                };
                let flags = self.code.flags;
                let awaits = kind == super::decode::Suspend::AWAIT
                    && flags.contains(CodeFlags::ASYNC)
                    && !flags.intersects(CodeFlags::MODULE.union(CodeFlags::SCRIPT));
                let generator = (awaits && flags.contains(CodeFlags::GENERATOR)).then(|| {
                    matches!(
                        self.code.instrs.get(self.at as usize + 1),
                        Some(Instr::ResumeCheck(Pc::MAX))
                    ) && matches!(
                        self.code.instrs.get(self.at as usize + 2),
                        Some(Instr::Yield)
                    )
                });
                let queues = awaits;
                let settled = queues
                    && self
                        .awaited_answer
                        .take()
                        .is_some_and(|answer| self.frame.stack.last() == Some(&answer));
                if kind == super::decode::Suspend::START && makes_its_generator(self.code) {
                    let made = self.new_generator();
                    self.framed(
                        Op::Suspend {
                            kind,
                            queues,
                            generator,
                            settled,
                        },
                        vec![made],
                        Repr::None,
                        Type::Never,
                    );
                } else {
                    let held = self.frame.special[at];
                    let stop = self.guarded(
                        Op::Suspend {
                            kind,
                            queues,
                            generator,
                            settled,
                        },
                        vec![held],
                        Repr::None,
                        Type::Never,
                    );
                    // A local unchanged since the last resume is left out of the stop's writes.
                    let locals = self.code.locals;
                    let nodes = &self.graph.nodes;
                    if let Some(words) = self.graph.deopt_frame.get_mut(&stop) {
                        words.retain(|&(slot, value)| !(slot < locals && matches!(nodes[value.0 as usize].op, Op::FrameLoad { slot: read } if read == slot)));
                    }
                }
                let undefined = self.constant(UNDEFINED);
                self.end(End::Return(undefined));
            }
            M::ResumeCheck { on_return } => self.resume_check(on_return),
            // `yield*`'s step, the method the resume asked for, called on the inner iterator.
            M::DelegateCall { base } => {
                let (mode, sent) = (
                    self.frame.locals[base as usize],
                    self.frame.locals[base as usize + 1],
                );
                // Under the top, `GetIterator`'s flag, are `next` and the iterator.
                let depth = self.frame.stack.len();
                let (iterator, next) = (self.frame.stack[depth - 3], self.frame.stack[depth - 2]);
                if let Some(result) = self.delegate_next(mode, sent, next, iterator) {
                    let tag = self.constant(Value::int(crate::bytecode::DELEGATE_STEP).bits());
                    self.push(result);
                    self.push(tag);
                    return Ok(());
                }
                let result = self.effect(
                    Op::Runtime(RuntimeCall::DelegateCall),
                    vec![mode, sent, next, iterator],
                    Repr::Tagged,
                    Type::Any,
                );
                let tag = self.add(Op::NameReceiver, Vec::new(), Repr::Tagged, Type::Int32);
                self.push(result);
                self.push(tag);
            }
            // A result this body's own `yield*` step made, read as the slots it was made with.
            M::DelegateResult { target }
                if let Some(shape) = self.delegate_shape()
                    && self.frame.stack.last().is_some_and(|&top| {
                        matches!(self.graph.node(top).op, Op::GeneratorNext { .. })
                    }) =>
            {
                self.delegate_result(target, shape);
            }
            M::DelegateResult { target } => {
                let result = self.pop();
                let asynchronous = self.code.flags.contains(crate::bytecode::CodeFlags::ASYNC);
                let value = self.effect(
                    Op::Runtime(RuntimeCall::DelegateResult { asynchronous }),
                    vec![result],
                    Repr::Tagged,
                    Type::Any,
                );
                let finished = self.add(Op::NameReceiver, Vec::new(), Repr::Tagged, Type::Bool);
                let yes = self.constant(TRUE);
                let taken = self.add(
                    Op::StrictEqual { content: false },
                    vec![finished, yes],
                    Repr::Bool,
                    Type::Bool,
                );
                self.push(value);
                let frame = self.frame.clone();
                let then_to = self.block_at(target);
                let else_to = self.block_at(self.at + 1);
                self.edge(target, frame.clone());
                self.edge(self.at + 1, frame);
                self.end(End::Branch {
                    condition: taken,
                    then_to,
                    else_to,
                });
            }
            M::DelegateResume { base } => {
                let sent = self.pop();
                let mode = self.effect(
                    Op::Runtime(RuntimeCall::DelegateResume),
                    Vec::new(),
                    Repr::Tagged,
                    Type::Int32,
                );
                self.frame.locals[base as usize] = mode;
                self.frame.locals[base as usize + 1] = sent;
            }
            M::ThrowType { index } => {
                let call = RuntimeCall::ThrowType {
                    code: self.id.raw(),
                    index,
                };
                self.effect(Op::Runtime(call), Vec::new(), Repr::None, Type::Never);
                let undefined = self.constant(UNDEFINED);
                self.end(End::Return(undefined));
            }
            // Parts that are all strings, joined in place. Two or three are joined as `a + b`, more
            // are measured once and written into one cell.
            M::Concat { count }
                if (2..=3).contains(&count)
                    && (self.frame.stack.len() - count as usize..self.frame.stack.len())
                        .all(|at| self.is_string(self.frame.stack[at])) =>
            {
                let at = self.frame.stack.len() - count as usize;
                let parts: Vec<NodeId> = self.frame.stack.drain(at..).collect();
                let joined = parts[1..].iter().fold(parts[0], |joined, &part| {
                    self.effect(
                        Op::Runtime(RuntimeCall::JoinStrings { in_place: false }),
                        vec![joined, part],
                        Repr::Tagged,
                        Type::String,
                    )
                });
                self.push(joined);
            }
            // As many at a time as one call joins, a string made a string again is itself.
            M::Concat { count } => {
                let at = self.frame.stack.len() - count as usize;
                let parts: Vec<NodeId> = self.frame.stack.drain(at..).collect();
                let mut joined: Option<NodeId> = None;
                let mut rest = parts.as_slice();
                let most = rockjumper_jit::opt::graph::CONCAT_MOST as usize;
                while !rest.is_empty() {
                    let room = if joined.is_some() { most - 1 } else { most };
                    let (these, after) = rest.split_at(rest.len().min(room));
                    let inputs: Vec<NodeId> =
                        joined.into_iter().chain(these.iter().copied()).collect();
                    let strings = inputs.iter().all(|&part| self.is_string(part));
                    let call = RuntimeCall::Concat {
                        count: inputs.len() as u32,
                        strings,
                    };
                    joined =
                        Some(self.effect(Op::Runtime(call), inputs, Repr::Tagged, Type::String));
                    rest = after;
                }
                let joined = if let Some(joined) = joined {
                    joined
                } else {
                    let call = RuntimeCall::Concat {
                        count: 0,
                        strings: false,
                    };
                    self.effect(Op::Runtime(call), Vec::new(), Repr::Tagged, Type::String)
                };
                self.push(joined);
            }
            // A pattern this literal compiled before is baked in.
            M::NewRegExp { index } => {
                let known = match self.code.constants.get(index as usize) {
                    Some(&Constant::RegExp { pattern, flags, .. }) => {
                        self.engine.regexp_literals.get(&(pattern, flags)).copied()
                    }
                    _ => None,
                };
                let shape = self.engine.realm.regexp_instance_shape;
                let slot = self.engine.realm.regexp_last_index_slot;
                let made = match known {
                    Some(pattern)
                        if shape.is_some()
                            && slot < u32::from(self.capacity(shape.raw()).slots())
                            && self.engine.shapes.get(shape).slot_count
                                <= u32::from(self.capacity(shape.raw()).slots()) =>
                    {
                        let capacity = self.capacity(shape.raw());
                        let data = u64::from(crate::heap::object::ObjectData::REGEXP_TAG)
                            | u64::from(pattern) << 32;
                        let made = self.from_window(
                            Op::NewObject {
                                shape: shape.raw(),
                                capacity,
                                uninitialized: false,
                                data,
                            },
                            Vec::new(),
                        );
                        let zero = self.constant(Value::int(0).bits());
                        self.add(
                            Op::StoreField { slot, capacity },
                            vec![made, zero],
                            Repr::None,
                            Type::Never,
                        );
                        made
                    }
                    Some(pattern) => self.effect(
                        Op::Runtime(RuntimeCall::MakeRegExp { pattern }),
                        Vec::new(),
                        Repr::Tagged,
                        Type::Object,
                    ),
                    None => self.effect(
                        Op::Runtime(RuntimeCall::NewRegExp {
                            code: self.id.raw(),
                            index,
                        }),
                        Vec::new(),
                        Repr::Tagged,
                        Type::Object,
                    ),
                };
                self.push(made);
            }
            M::ForInStart => {
                let subject = self.pop();
                let names = self.effect(
                    Op::Runtime(RuntimeCall::ForInStart),
                    vec![subject],
                    Repr::Tagged,
                    Type::Object,
                );
                let start = self.constant(Value::int(0).bits());
                self.push(subject);
                self.push(names);
                self.push(start);
            }
            M::ForInNext { target } => self.for_in_next(target),
            M::DeleteProp { index } => {
                let object = self.pop();
                let call = RuntimeCall::DeleteProp {
                    code: self.id.raw(),
                    index,
                };
                let went = self.effect(Op::Runtime(call), vec![object], Repr::Tagged, Type::Bool);
                self.push(went);
            }
            M::DeleteElem => {
                let key = self.pop();
                let object = self.pop();
                let call = RuntimeCall::DeleteElem {
                    code: self.id.raw(),
                };
                let went = self.effect(
                    Op::Runtime(call),
                    vec![object, key],
                    Repr::Tagged,
                    Type::Bool,
                );
                self.push(went);
            }
            M::SuperBase => {
                let home = self.pop();
                let base = match self.super_base_constant(home) {
                    Some(base) => base,
                    None => self.effect(
                        Op::Runtime(RuntimeCall::SuperBase),
                        vec![home],
                        Repr::Tagged,
                        Type::Any,
                    ),
                };
                self.push(base);
            }
            M::GetSuper { index } => {
                let this = self.pop();
                let base = self.pop();
                let value = if let Some(value) = self.super_constant(base, index) {
                    value
                } else {
                    let call = RuntimeCall::GetSuper {
                        code: self.id.raw(),
                        index,
                    };
                    self.effect(Op::Runtime(call), vec![base, this], Repr::Tagged, Type::Any)
                };
                self.push(value);
            }
            M::TemplateObject { index } => {
                let call = RuntimeCall::TemplateObject {
                    code: self.id.raw(),
                    index,
                };
                let made = self.effect(Op::Runtime(call), Vec::new(), Repr::Tagged, Type::Object);
                self.push(made);
            }
            M::SetHome { depth } => {
                let len = self.frame.stack.len();
                let (function, home) = (
                    self.frame.stack[len - 1],
                    self.frame.stack[len - 1 - depth as usize],
                );
                self.effect(
                    Op::Runtime(RuntimeCall::SetHome),
                    vec![function, home],
                    Repr::None,
                    Type::Never,
                );
            }
            M::AppendSpread => {
                let iterable = self.pop();
                let array = *self
                    .frame
                    .stack
                    .last()
                    .ok_or("a spread with no array under it")?;
                // The rest spread into the list that stands for it, nothing to append.
                if self.forwarded(array) {
                    return Ok(());
                }
                if let Op::Constant(bits) = self.graph.node(iterable).op
                    && let Some(from) = rockjumper_jit::layout::rest_forwarded(bits)
                {
                    self.spread_forwarded(array, from);
                    return Ok(());
                }
                if self.spread_constant(array, iterable) || self.spread_call(array, iterable) {
                    return Ok(());
                }
                if let Some(root) = self.literal_root(array) {
                    self.appended.remove(&root);
                    // Room in the list for a short spread, which the copy in place needs.
                    if let Op::NewArray {
                        capacity, values, ..
                    } = &mut self.graph.node_mut(root).op
                    {
                        *capacity = (*capacity).max(values.len() as u32 + Self::SPREAD_ROOM);
                    }
                }
                let shape = self.spread_shape();
                self.effect(
                    Op::Runtime(RuntimeCall::AppendSpread { shape }),
                    vec![array, iterable],
                    Repr::None,
                    Type::Never,
                );
            }
            // `{...source}`, the engine's copy of the source's own enumerable properties.
            M::ObjectSpread => {
                let source = self.pop();
                let object = *self
                    .frame
                    .stack
                    .last()
                    .ok_or("a spread with no object under it")?;
                self.effect(
                    Op::Runtime(RuntimeCall::ObjectSpread),
                    vec![object, source],
                    Repr::None,
                    Type::Never,
                );
            }
            // `{a, ...rest}`, a fresh object of what the source has past the keys taken, made as the
            // interpreter makes it, getters and proxy traps run.
            M::ObjectRest => {
                let taken = self.pop();
                let source = self.pop();
                let rest = self.effect(
                    Op::Runtime(RuntimeCall::ObjectRest),
                    vec![source, taken],
                    Repr::Tagged,
                    Type::Object,
                );
                self.push(rest);
            }
            // `{__proto__: value}`, the engine's change of the literal's prototype, which moves it
            // off the layout the body knew it by.
            M::SetProto => {
                let proto = self.pop();
                let object = *self
                    .frame
                    .stack
                    .last()
                    .ok_or("a prototype with no object under it")?;
                self.effect(
                    Op::Runtime(RuntimeCall::SetProto),
                    vec![object, proto],
                    Repr::None,
                    Type::Never,
                );
                let held = self.held(object);
                self.known.shapes.remove(&held);
                self.known.layouts.remove(&held);
            }
            M::HasPrivate { site } => self.has_private(site),
            M::IteratorClose => {
                let finished = self.pop();
                self.pop();
                let iterator = self.pop();
                if !self.closes_nothing(iterator, finished) {
                    self.effect(
                        Op::Runtime(RuntimeCall::IteratorClose { quiet: false }),
                        vec![iterator, finished],
                        Repr::None,
                        Type::Never,
                    );
                }
            }
            // A throw out of a `for…of`, in the handler the loop has, the iterator closed quietly
            // as an abandoned one is, and the error thrown on by the `Throw` after it.
            M::IteratorCloseQuiet => {
                let error = self.pop();
                let finished = self.pop();
                self.pop();
                let iterator = self.pop();
                if !self.closes_nothing(iterator, finished) {
                    self.effect(
                        Op::Runtime(RuntimeCall::IteratorClose { quiet: true }),
                        vec![iterator, finished],
                        Repr::None,
                        Type::Never,
                    );
                }
                self.push(error);
            }
            M::Return => {
                // While a profile is taken, a sample names the safepoint it next reaches.
                if self.engine.jit.profiling() {
                    let frame = self.frame.clone();
                    self.poll_at(self.at, &frame, false);
                }
                let value = self.pop();
                let derived = self
                    .code
                    .flags
                    .contains(crate::bytecode::CodeFlags::DERIVED);
                let value = if derived {
                    self.derived_answer(value)?
                } else {
                    value
                };
                // A callee written out in place goes back to its caller's block.
                if let Some(join) = self.inline.as_ref().map(|inline| inline.join) {
                    let from = self.current.expect("a return from a block");
                    self.graph.at_mut(join).predecessors.push(from);
                    self.inline
                        .as_mut()
                        .expect("just looked")
                        .returns
                        .push((from, value));
                    self.end(End::Goto(join));
                    return Ok(());
                }
                let value = if derived {
                    value
                } else {
                    self.construct_answer(value)
                };
                self.end(End::Return(value));
            }
            M::Throw
                if self
                    .inline
                    .as_ref()
                    .is_some_and(|inline| inline.throws_to.is_some())
                    && catches(self.code, self.at).is_none() =>
            {
                // Into the caller's own handler, the engine's throw, which tells a debugger and
                // holds the error, answers `THREW` to a block the caller sends to its `catch`.
                let value = self.pop();
                let call = RuntimeCall::Throw {
                    code: self.id.raw(),
                    at: self.at,
                };
                let thrown = self.add(Op::Runtime(call), vec![value], Repr::None, Type::Any);
                self.graph.caught.insert(thrown);
                self.effected = true;
                let from = self.current.expect("a throw in a block");
                let landing = self.graph.block(self.at);
                self.graph.at_mut(landing).predecessors.push(from);
                self.end(End::Goto(landing));
                self.inline
                    .as_mut()
                    .expect("a callee written out")
                    .throws
                    .push(landing);
            }
            M::Throw if self.throws_in_place().is_some() => {
                // Into the body's own `catch`, the value taken there as it was thrown. A throw handed
                // to the interpreter resumes the frame under this one, which a recursion through
                // its `catch` pays for in machine stack at every level.
                let handler = self.throws_in_place().expect("just asked");
                let value = self.pop();
                let mut frame = self.frame.clone();
                frame.stack.truncate(handler.stack_depth as usize);
                frame.stack.push(value);
                self.edge(handler.catch, frame);
                let target = self.block_at(handler.catch);
                self.end(End::Goto(target));
            }
            M::Throw => {
                // The call answers `THREW` and the body leaves by its throw. The return after it
                // never runs.
                let value = self.pop();
                let call = RuntimeCall::Throw {
                    code: self.id.raw(),
                    at: self.at,
                };
                self.effect(Op::Runtime(call), vec![value], Repr::None, Type::Never);
                self.end(End::Return(value));
            }
            // A scope opened inside the innermost, made in place where it is small, and by the
            // engine where it is not.
            M::PushScope { index } => {
                let parent = self.scope_at(0);
                let shape = &self.code.scope_names[index as usize];
                let count = shape.info.names.len() as u32;
                let scope = if count <= rockjumper_jit::layout::SCOPE_INLINE_LIMIT {
                    let op = Op::NewScope {
                        count,
                        variable_environment: shape.variable_environment,
                        info: std::rc::Rc::as_ptr(&shape.info) as u64,
                        registered: std::ptr::from_ref(&shape.info.registered) as u64,
                        code: self.id.raw(),
                        index,
                    };
                    self.made(op, vec![parent], Type::Any)
                } else {
                    let call = RuntimeCall::PushScope {
                        code: self.id.raw(),
                        index,
                    };
                    self.effect(Op::Runtime(call), vec![parent], Repr::Tagged, Type::Any)
                };
                self.frame.pushed.push(scope);
            }
            M::PopScope => {
                if self.frame.pushed.pop().is_none() {
                    refuse!("a scope closed that the body did not open");
                }
            }
            M::CopyScope => {
                let Some(&innermost) = self.frame.pushed.last() else {
                    refuse!("a scope copied that the body did not open");
                };
                let copy = self.effect(
                    Op::Runtime(RuntimeCall::CopyScope),
                    vec![innermost],
                    Repr::Tagged,
                    Type::Any,
                );
                *self.frame.pushed.last_mut().expect("just looked") = copy;
            }
            // A function closing over the innermost scope, and, for an arrow, over this
            // activation's `this`, `new.target` and function, which only compiled code knows.
            M::Closure { index } => {
                let Some(Constant::Function(body)) = self.code.constants.get(index as usize) else {
                    refuse!("a closure of a constant that is no function");
                };
                let scope = self.scope_at(0);
                // Made in place where the closure's layout and shared state already exist in this
                // realm, made by the interpreter with the first closure.
                if let Some(op) = self.closure_in_place(*body) {
                    let closes = if self
                        .engine
                        .codes
                        .get(*body)
                        .flags
                        .contains(crate::bytecode::CodeFlags::INDEPENDENT_SCOPE)
                    {
                        self.constant(rockjumper_jit::layout::TAG_SCOPE | u64::from(u32::MAX))
                    } else {
                        scope
                    };
                    let function = self.from_window(op, vec![closes]);
                    self.push(function);
                    return Ok(());
                }
                let call = RuntimeCall::Closure {
                    code: self.id.raw(),
                    index,
                };
                let function =
                    self.effect(Op::Runtime(call), vec![scope], Repr::Tagged, Type::Object);
                self.push(function);
            }
            M::SetFunctionName { index } => {
                let function = *self
                    .frame
                    .stack
                    .last()
                    .ok_or("`SetFunctionName` with nothing to name")?;
                // A closure made in place is named where it is made, `NewClosure` writes its `name`
                // slot anyway, so `const f = (x) => …` needs no call to write it again.
                if let Some(Constant::String(name)) = self.code.constants.get(index as usize)
                    && let Op::NewClosure { name: named, .. } =
                        &mut self.graph.node_mut(function).op
                {
                    *named = name.raw();
                    return Ok(());
                }
                let call = RuntimeCall::SetFunctionName {
                    code: self.id.raw(),
                    index,
                };
                self.effect(Op::Runtime(call), vec![function], Repr::None, Type::Never);
            }
            M::NewObject => {
                let plain = crate::heap::object::capacity::plain(
                    crate::heap::object::capacity::ORDINARY.slots(),
                );
                let Some(shape) = self
                    .engine
                    .shapes
                    .root_of(self.engine.realm.object_prototype, plain)
                else {
                    refuse!("`{{}}` before any object has had `Object.prototype`");
                };
                let object = self.new_object(shape.raw());
                self.known.exact(Held::Node(object), shape.raw());
                self.push(object);
            }
            M::NewObjectConst { index } => {
                let object = self.object_literal(index);
                self.push(object);
            }
            // A slot of the object the literal just made, nothing to check, where it is one of the
            // record's own.
            M::InitProp { slot } => {
                let value = self.pop();
                let object = *self.frame.stack.last().ok_or("`InitProp` with no object")?;
                // The layout the literal was made with names every field, whatever a call among its
                // values has made the body forget since. Where neither it nor the record's size is
                // known, the engine writes the field.
                let known = match self.graph.node(object).op {
                    Op::NewObject { shape, .. } => Some(vec![shape]),
                    _ => self
                        .known
                        .possible(self.held(object))
                        .map(|layouts| layouts.to_vec()),
                };
                let (Some(capacity), Some(layouts)) = (self.capacity_for(object, slot), known)
                else {
                    self.effect(
                        Op::Runtime(RuntimeCall::InitProp { slot }),
                        vec![object, value],
                        Repr::None,
                        Type::Never,
                    );
                    return Ok(());
                };
                let owners: Vec<_> = layouts
                    .iter()
                    .map(|&shape| (shape, self.slot_owner(shape, slot)))
                    .collect();
                let value = self.fitted_all(object, owners, value);
                if matches!(
                    rockjumper_jit::layout::slot_place(slot, capacity),
                    rockjumper_jit::layout::SlotPlace::Record(_)
                ) {
                    self.add(
                        Op::StoreField { slot, capacity },
                        vec![object, value],
                        Repr::None,
                        Type::Never,
                    );
                } else {
                    self.guarded(
                        Op::StoreField { slot, capacity },
                        vec![object, value],
                        Repr::None,
                        Type::Never,
                    );
                }
                self.effected = true;
                let key = self.held(object);
                self.known.fields.retain(|&(_, held), _| held != slot);
                self.known.fields.insert((key, slot), value);
            }
            // An array literal's array, made in place where its run comes from the runs' hole.
            M::NewArray { capacity } => {
                // The argument list of a spread call handing a rest parameter on, the rest itself.
                let at = |pc: u32| self.code.instrs.get(pc as usize).copied();
                if let Some(rest) = self.uses.rest
                    && at(self.at + 1) == Some(Instr::GetLocal(rest.local))
                    && at(self.at + 3) == Some(Instr::CallSpread)
                    && self.array_iteration_untouched().is_some()
                {
                    let marker = self
                        .constant(rockjumper_jit::layout::REST_FORWARDED | u64::from(rest.from));
                    self.push(marker);
                    return Ok(());
                }
                // With the room the site's arrays came to need, as the interpreter makes them.
                let capacity = capacity.max(self.fb.room_at(self.at) as u32);
                let array = match self
                    .engine
                    .shapes
                    .array_root_of(self.engine.realm.array_prototype)
                {
                    Some(shape) if capacity <= LITERAL_ROOM => {
                        let slots = self.capacity(shape.raw()).slots();
                        // A double run where the literal's arrays all became double runs, as the
                        // interpreter makes them (`Engine::new_literal_at_site`).
                        let classes = self.fb.dense_kind_at(self.at);
                        let made_doubles = self.graph.raw_doubles
                            && classes & kind::DOUBLE_CLASS != 0
                            && classes & kind::VALUE_CLASS == 0;
                        let kind = if made_doubles {
                            kind::PACKED_DOUBLE
                        } else {
                            kind::PACKED_SMI
                        };
                        let made = self.from_window(
                            Op::NewArray {
                                shape: shape.raw(),
                                capacity,
                                slots,
                                kind,
                                values: Box::default(),
                            },
                            Vec::new(),
                        );
                        self.known.exact(Held::Node(made), shape.raw());
                        made
                    }
                    _ => self.effect(
                        Op::Runtime(RuntimeCall::MakeArray { capacity }),
                        Vec::new(),
                        Repr::Tagged,
                        Type::Object,
                    ),
                };
                self.literals.insert(array);
                self.appended.insert(array, Vec::new());
                self.push(array);
            }
            // A literal with leading constants, made from a boilerplate.
            M::NewArrayConst { index } => {
                let code = self.code;
                let Some(Constant::Array(array)) = code.constants.get(index as usize) else {
                    refuse!("`NewArrayConst` names no array's constants");
                };
                let literal = &**array;
                let crate::bytecode::ArrayConstant {
                    values,
                    capacity,
                    shared,
                    ..
                } = literal;
                let array = match self
                    .engine
                    .shapes
                    .array_root_of(self.engine.realm.array_prototype)
                {
                    // Its arrays sharing one run, as the interpreter makes them, the record alone.
                    Some(shape)
                        if crate::runtime::shares_literal(
                            array,
                            self.code.instrs.get(self.at as usize + 1).copied(),
                        ) =>
                    {
                        let (slots, length) =
                            (self.capacity(shape.raw()).slots(), values.len() as u32);
                        let place = std::ptr::from_ref(shared) as u64;
                        let op = Op::NewSharedArray {
                            shape: shape.raw(),
                            slots,
                            length,
                            place,
                            code: self.id.raw(),
                            index,
                        };
                        let made = self.from_window(op, Vec::new());
                        // Its layout is the plain array's, so stored into a field of arrays it fits
                        // with nothing asked.
                        self.known.exact(Held::Node(made), shape.raw());
                        self.push(made);
                        return Ok(());
                    }
                    Some(shape) if *capacity <= LITERAL_ROOM => {
                        let slots = self.capacity(shape.raw()).slots();
                        let values = values.iter().map(|value| value.bits()).collect();
                        // Of the kind the literal's arrays are made of, a double one where they all
                        // became double runs (`ArrayConstant::made_kind`).
                        let kind = literal.made_kind();
                        let made = self.from_window(
                            Op::NewArray {
                                shape: shape.raw(),
                                capacity: *capacity,
                                slots,
                                kind,
                                values,
                            },
                            Vec::new(),
                        );
                        self.known.exact(Held::Node(made), shape.raw());
                        made
                    }
                    _ => {
                        let call = RuntimeCall::NewArrayConst {
                            code: self.id.raw(),
                            index,
                        };
                        self.effect(Op::Runtime(call), Vec::new(), Repr::Tagged, Type::Object)
                    }
                };
                self.literals.insert(array);
                if matches!(self.graph.node(array).op, Op::NewArray { .. }) {
                    self.appended.insert(array, Vec::new());
                }
                self.push(array);
            }
            // The values onto the array under them, one at a time into the run of a literal this
            // body is making, three at a time through the engine otherwise.
            M::Append { count } => {
                let at = self.frame.stack.len() - count as usize;
                let values: Vec<NodeId> = self.frame.stack.drain(at..).collect();
                let array = *self.frame.stack.last().ok_or("`Append` with no array")?;
                if let Some(root) = self.literal_root(array) {
                    for &value in &values {
                        self.add(
                            Op::AppendLiteral,
                            vec![array, value],
                            Repr::None,
                            Type::Never,
                        );
                        self.runs_moved();
                        self.kinds_widened(Some(value));
                    }
                    if let Some(appended) = self.appended.get_mut(&root) {
                        appended.extend(values);
                    }
                    self.effected = true;
                } else {
                    for chunk in values.chunks(3) {
                        let mut inputs = vec![array];
                        inputs.extend_from_slice(chunk);
                        self.effect(
                            Op::Runtime(RuntimeCall::Append),
                            inputs,
                            Repr::None,
                            Type::Never,
                        );
                    }
                }
            }
            M::DefineProp { index } => {
                let value = self.pop();
                let object = *self
                    .frame
                    .stack
                    .last()
                    .ok_or("`DefineProp` with no object")?;
                self.define_prop(index, object, value);
            }
            M::DefineComputed => {
                let value = self.pop();
                let key = self.pop();
                let object = *self
                    .frame
                    .stack
                    .last()
                    .ok_or("`DefineComputed` with no object")?;
                self.effect(
                    Op::Runtime(RuntimeCall::DefineComputed),
                    vec![object, key, value],
                    Repr::None,
                    Type::Never,
                );
            }
            // A literal's `get` and `set`, the engine's, as the interpreter defines them.
            M::DefineAccessor { index, getter } => {
                let function = self.pop();
                let object = *self
                    .frame
                    .stack
                    .last()
                    .ok_or("an accessor with no object")?;
                let call = RuntimeCall::DefineAccessor {
                    code: self.id.raw(),
                    index,
                    getter,
                };
                self.effect(
                    Op::Runtime(call),
                    vec![object, function],
                    Repr::None,
                    Type::Never,
                );
            }
            // A function under a computed key named from it, `{ [k]: function () {} }`, and a
            // computed getter's `get k`, as the interpreter names them.
            M::NameFromKey { kind } => {
                let depth = self.frame.stack.len();
                if depth < 2 {
                    refuse!("`NameFromKey` with nothing to name");
                }
                let (key, function) = (self.frame.stack[depth - 2], self.frame.stack[depth - 1]);
                self.effect(
                    Op::Runtime(RuntimeCall::NameFromKey { kind }),
                    vec![key, function],
                    Repr::None,
                    Type::Never,
                );
            }
            M::DefineComputedAccessor { getter } => {
                let function = self.pop();
                let key = self.pop();
                let object = *self
                    .frame
                    .stack
                    .last()
                    .ok_or("an accessor with no object")?;
                let call = RuntimeCall::DefineComputedAccessor { getter };
                self.effect(
                    Op::Runtime(call),
                    vec![object, key, function],
                    Repr::None,
                    Type::Never,
                );
            }
            M::Name {
                index,
                call,
                type_of,
            } if !type_of
                && let Some(value) = self.name_slot(index).or_else(|| self.name_global(index)) =>
            {
                self.push(value);
                if call {
                    // A global's function is called with `undefined` for `this`, as `NameReceiver`
                    // answers where no `with` holds the name.
                    let undefined = self.constant(UNDEFINED);
                    self.push(undefined);
                }
            }
            M::Name {
                index,
                call,
                type_of,
            } => {
                let scope = self.scope_at(0);
                let flags = u8::from(call) | (u8::from(type_of) << 1);
                let call_op = Op::Runtime(RuntimeCall::GetName {
                    code: self.id.raw(),
                    cache: index,
                    flags,
                });
                let value = self.effect(call_op, vec![scope], Repr::Tagged, Type::Any);
                self.push(value);
                if call {
                    let receiver = self.add(Op::NameReceiver, Vec::new(), Repr::Tagged, Type::Any);
                    self.push(receiver);
                }
            }
            M::Call { argc: written }
                if self
                    .frame
                    .stack
                    .last()
                    .is_some_and(|&last| self.forwarded(last)) =>
            {
                self.call_handing_rest(written)?;
            }
            M::Call { argc: written } => self.call(written)?,
            other @ M::Generic { .. } => {
                refuse!("an operation this compiler does not take yet: {other:?}")
            }
        }
        Ok(())
    }

    /// A variable `depth` scopes out, a constant where settled, behind the dead-zone check.
    fn var(&mut self, depth: u32, index: u32, checked: bool) -> NodeId {
        let scope = self.scope_at(depth);
        let fixed = self
            .fixed_var(scope, index)
            .or_else(|| self.settled_script_var(scope, index));
        if let Some(value) = fixed
            .or_else(|| self.fixed_function(scope, depth, index))
            .or_else(|| self.settled_parameter(scope, depth, index))
        {
            return self.constant(value.bits());
        }
        let value = if let Some(&value) = self.known.vars.get(&(scope, index)) {
            value
        } else {
            let values = self.scope_values(scope);
            let value = self.add(
                Op::ScopeVar { index },
                vec![values],
                Repr::Tagged,
                Type::Any,
            );
            let value = if checked {
                self.initialized(value)
            } else {
                value
            };
            let value = self.settled_view(scope, index, value).unwrap_or(value);
            self.known.vars.insert((scope, index), value);
            value
        };
        if self.fixed_read(depth, index) {
            self.fixed_functions.insert(value, scope);
        }
        if let Some(function) = self.peek(scope, depth, index) {
            self.peeked.insert(value, function);
        }
        value
    }

    /// The function a settled read of the hinted closure's scope holds now ([`Builder::hint`]).
    fn peek(&self, scope: NodeId, depth: u32, index: u32) -> Option<u32> {
        let depth = u16::try_from(depth).ok()?;
        self.code
            .settled_reads
            .binary_search(&(self.at, depth, index))
            .ok()?;
        let held = self.hinted_scope(scope, 0)?;
        let value = *self.engine.scopes.get(held).values.get(index as usize)?;
        (value.is_object() && self.engine.is_callable(value)).then(|| value.as_handle())
    }

    /// The scope a node is where the hinted closure is its callee ([`Builder::hint`]).
    fn hinted_scope(&self, node: NodeId, depth: u32) -> Option<crate::heap::scope::ScopeId> {
        let (callee, function) = self.hint?;
        if depth > 1024 {
            return None;
        }
        let held = self.graph.node(node);
        match held.op {
            Op::ClosureScope if *held.inputs.first()? == callee => {
                let crate::heap::object::ObjectData::Function { scope, .. } =
                    *self.engine.objects.try_get(function)?.data()
                else {
                    return None;
                };
                scope.is_some().then_some(scope)
            }
            Op::ParentScope => {
                let parent = self
                    .engine
                    .scopes
                    .get(self.hinted_scope(*held.inputs.first()?, depth + 1)?)
                    .parent;
                parent.is_some().then_some(parent)
            }
            _ => None,
        }
    }

    /// Whether `value` is known to be a string here.
    fn is_string(&self, value: NodeId) -> bool {
        self.graph.node(value).ty == Type::String || self.known.strings.contains(&self.held(value))
    }

    /// Whether `node` is the empty string, written in the program.
    fn is_empty_string(&self, node: NodeId) -> bool {
        self.graph.node(node).op
            == Op::Constant(Value::string(self.engine.realm.empty_string.raw()).bits())
    }

    /// A name the site learned is a binding on its scope chain ([`Learned::NameSlot`]).
    fn name_slot(&mut self, site: u32) -> Option<NodeId> {
        let line = self.fb.line(site as usize)?;
        if line.learned != Learned::NameSlot || line.generation != self.engine.name_epoch {
            return None;
        }
        self.guarded(
            Op::CheckNameEpoch(line.generation),
            Vec::new(),
            Repr::None,
            Type::Never,
        );
        Some(self.var(line.name_hops(), line.slot, true))
    }

    /// A name the site learned is the global object's own ([`Learned::NameGlobal`]).
    fn name_global(&mut self, site: u32) -> Option<NodeId> {
        let line = self.fb.line(site as usize)?;
        let global = self.engine.realm.global;
        if self.engine.realm.exotic_global
            || line.learned != Learned::NameGlobal
            || line.generation != self.engine.name_epoch
            || self.failed(Failed::SHAPE)
        {
            return None;
        }
        self.guarded(
            Op::CheckNameEpoch(line.generation),
            Vec::new(),
            Repr::None,
            Type::Never,
        );
        let object = self.constant(Value::object(global.raw()).bits());
        if let Some(folded) = self.fold_own(object, line.key) {
            return Some(folded);
        }
        if line.shape != self.engine.objects.get(global).shape {
            return None;
        }
        self.guard_shape(object, line.shape.raw());
        Some(self.load_slot(Some(object), 0, line.slot))
    }

    /// The one getter a global read called on the global object's present layout, to write out.
    ///
    /// `None` for a proxy global, a site that read anything else, a native getter
    /// ([`Builder::global`] has its own ways for those), or a layout the global has left.
    fn global_getters(&self, site: u32) -> Option<Vec<GetterCase>> {
        if self.engine.realm.exotic_global {
            return None;
        }
        let line = self.fb.line(site as usize)?;
        let shape = self.engine.objects.get(self.engine.realm.global).shape;
        if line.next != shape {
            return None;
        }
        let (cases, given_up) = self.getter_cases(site)?;
        let [case] = cases.as_slice() else {
            return None;
        };
        (!given_up && case.shape == shape.raw()).then_some(cases)
    }

    /// The same for the read a `GetGlobalPropForCall` starts with, the method read of its answer
    /// following ([`Builder::halfway`]).
    fn fused_global_getters(&mut self, site: u32) -> Option<Vec<GetterCase>> {
        if self.micro_at != 0
            || !matches!(
                self.code.instrs[self.at as usize],
                Instr::GetGlobalPropForCall { .. }
            )
        {
            return None;
        }
        let moves = std::mem::replace(&mut self.only_moves_after, true);
        let cases = self.global_getters(site);
        self.only_moves_after = moves;
        cases
    }

    /// A global read from the global object's learned slot, its layout checked.
    fn global(&mut self, site: u32, or_undefined: bool) -> NodeId {
        let line = self.fb.line(site as usize);
        let global = self.engine.realm.global;
        let shape = self.engine.objects.get(global).shape;
        if let Some(line) = line
            && !self.engine.realm.exotic_global
            && line.learned == Learned::Slot
            && line.holder.is_none()
        {
            let object = self.constant(Value::object(global.raw()).bits());
            // A global unwritten since its declaration is a constant.
            if let Some(folded) = self.fold_own(object, line.key) {
                return folded;
            }
        }
        if let Some(line) = line
            && !self.engine.realm.exotic_global
            && line.learned == Learned::Slot
            && line.holder.is_none()
            && line.shape == shape
            && !self.failed(Failed::SHAPE)
        {
            let object = self.constant(Value::object(global.raw()).bits());
            self.guard_shape(object, line.shape.raw());
            // A field past the inline ones is in a run whose room the layout does not promise, so
            // the load can leave, and carries a frame.
            return self.load_slot(Some(object), 0, line.slot);
        }
        // A getter of the global object, called as a property site calls a getter.
        if let Some(line) = line
            && !self.engine.realm.exotic_global
            && !self.failed(Failed::SHAPE)
            && line.next == shape
            && matches!(line.learned, Learned::OwnAccessor | Learned::Getter)
            && (line.learned == Learned::OwnAccessor
                || (line.holder.is_some() && self.line_holds(&line, line.next, true)))
        {
            let object = self.constant(Value::object(global.raw()).bits());
            self.guard_shape(object, line.next.raw());
            let (holder, line) = if line.learned == Learned::OwnAccessor {
                (
                    global,
                    crate::bytecode::Cache {
                        holder: global,
                        ..line
                    },
                )
            } else {
                self.guard_chains(&[line.next.raw()]);
                (line.holder, line)
            };
            let getter = if holder == global {
                self.load_slot(Some(object), line.next.raw(), line.slot)
            } else {
                self.load_slot(None, holder.raw(), line.slot)
            };
            return match self.fast_host_getter(line, getter, object) {
                Some(answer) => answer,
                None => match self.spec_host_accessor(holder, line.slot, getter, object, None) {
                    Some(answer) => answer,
                    None => self.effect(
                        Op::Invoke { argc: 0 },
                        vec![getter, object],
                        Repr::Tagged,
                        Type::Any,
                    ),
                },
            };
        }
        // A script's `let` or `const` is read from the realm's lexical scope.
        if let Some(line) = line
            && line.has_key()
            && let Some((scope, slot)) = self.engine.global_lexical_slot(line.key)
        {
            if let PropertyKey::Name(name) = line.key
                && let Some(value) = self.settled_lexical(name, scope, slot)
            {
                return self.constant(value.bits());
            }
            let scope = self.constant(rockjumper_jit::layout::TAG_SCOPE | u64::from(scope.raw()));
            let values = self.scope_values(scope);
            let value = self.add(
                Op::ScopeVar { index: slot },
                vec![values],
                Repr::Tagged,
                Type::Any,
            );
            return self.initialized(value);
        }
        if self.leave_if_never_ran(site, line) {
            // Never reached, the engine's read stands in for whatever the next compile makes.
            return self.add(Op::Constant(UNDEFINED), Vec::new(), Repr::Tagged, Type::Any);
        }
        self.effect(
            Op::Runtime(RuntimeCall::GetGlobal {
                code: self.id.raw(),
                cache: site,
                or_undefined,
            }),
            Vec::new(),
            Repr::Tagged,
            Type::Any,
        )
    }

    /// A script's `let`, `class` or `const` no compiled body writes, read as its value.
    fn settled_lexical(
        &mut self,
        name: crate::heap::string::StringId,
        scope: crate::heap::scope::ScopeId,
        slot: u32,
    ) -> Option<Value> {
        // A console's, which a later evaluation in REPL mode may declare again.
        if !self.engine.config.const_tracking_let
            || self.engine.realm.repl_lexicals.contains_key(&name)
        {
            return None;
        }
        let held = self.engine.scopes.get(scope);
        let value = *held.values.get(slot as usize)?;
        if value.is_empty() {
            return None;
        }
        if held
            .info()
            .immutable
            .iter()
            .any(|&(fixed, _)| fixed == name)
        {
            return Some(value);
        }
        if self.engine.watches.lexical_may_be_written(name.raw()) {
            return None;
        }
        self.depend(Dependency::Lexical {
            name: name.raw(),
            scope: scope.raw(),
            slot,
            value: value.bits(),
        })
        .then_some(value)
    }

    /// [`Builder::settled_lexical`] for a read through the scope chain.
    fn settled_script_var(&mut self, scope: NodeId, index: u32) -> Option<Value> {
        let known = self.known_scope(scope)?;
        let name = *self
            .engine
            .scopes
            .get(known)
            .info()
            .names
            .get(index as usize)?;
        if self.engine.realm.global_lexicals.get(&name) != Some(&(known, index)) {
            return None;
        }
        self.settled_lexical(name, known, index)
    }

    /// A global written into the global object's learned writable slot, else the engine's way.
    fn set_global(&mut self, site: u32) {
        let value = self.pop();
        let line = self.fb.line(site as usize);
        let global = self.engine.realm.global;
        let shape = self.engine.objects.get(global).shape;
        match line {
            Some(line)
                if !self.engine.realm.exotic_global
                    && line.writable()
                    && line.shape == shape
                    && line.holder.is_none()
                    && !self.failed(Failed::SHAPE) =>
            {
                let object = self.constant(Value::object(global.raw()).bits());
                self.guard_shape(object, line.shape.raw());
                let capacity = self.capacity(line.shape.raw());
                let value = self.fitted(self.slot_owner(line.shape.raw(), line.slot), value);
                self.guarded(
                    Op::StoreField {
                        slot: line.slot,
                        capacity,
                    },
                    vec![object, value],
                    Repr::None,
                    Type::Never,
                );
                self.known.fields.retain(|&(_, slot), _| slot != line.slot);
                let key = self.held(object);
                self.known.fields.insert((key, line.slot), value);
            }
            // A constant slot written with its own value is no write. Not `0` or `NaN`, which `===`
            // cannot tell apart.
            Some(line)
                if !self.engine.realm.exotic_global
                    && line.learned == Learned::Slot
                    && line.shape == shape
                    && line.holder.is_none()
                    && !self.failed(Failed::SHAPE)
                    && self
                        .engine
                        .shapes
                        .lookup(shape, line.key)
                        .is_some_and(|at| {
                            at.slot == line.slot
                                && at.attributes.is_direct_data()
                                && at.attributes.is_writable()
                        })
                    && let Some(held) = self.constant_slot(global, line.slot)
                    && held
                        .to_number()
                        .is_none_or(|number| number != 0.0 && !number.is_nan()) =>
            {
                let object = self.constant(Value::object(global.raw()).bits());
                self.guard_shape(object, line.shape.raw());
                let expected = self.constant(held.bits());
                let same = self.add(
                    Op::StrictEqual { content: false },
                    vec![value, expected],
                    Repr::Bool,
                    Type::Bool,
                );
                self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
            }
            _ => {
                let call = RuntimeCall::SetGlobal {
                    code: self.id.raw(),
                    cache: site,
                };
                self.effect(Op::Runtime(call), vec![value], Repr::None, Type::Never);
            }
        }
        self.effected = true;
    }

    fn binary(&mut self, op: Binary) {
        let right = self.pop();
        let left = self.pop();
        // A bitwise operator where the site met strings beside numbers, each string checked and read
        // as its number, which runs no program, and the operator then the numbers'.
        let (left, right) = match op {
            Binary::BitAnd
            | Binary::BitOr
            | Binary::BitXor
            | Binary::Shl
            | Binary::Shr
            | Binary::UShr
                if !self.bits_bet(left, right)
                    && let Some((text_left, text_right)) = self.text_bits(left, right) =>
            {
                (
                    self.text_number(left, text_left),
                    self.text_number(right, text_right),
                )
            }
            _ => (left, right),
        };
        let answer = match op {
            // `&`, `|`, `^`, `<<`, `>>`, ToInt32 of each side, which never fails on a number.
            Binary::BitAnd | Binary::BitOr | Binary::BitXor | Binary::Shl | Binary::Shr
                if self.bits_bet(left, right) =>
            {
                let (a, b) = (
                    self.truncated(left, Some(right)),
                    self.truncated(right, Some(left)),
                );
                let int = match op {
                    Binary::BitAnd => Op::Int32And,
                    Binary::BitOr => Op::Int32Or,
                    Binary::BitXor => Op::Int32Xor,
                    Binary::Shl => Op::Int32Shl,
                    _ => Op::Int32Shr,
                };
                let answer = self.add(int, vec![a, b], Repr::Int32, Type::Int32);
                Some(self.tag_int32(answer))
            }
            // `>>>`, the same, and the word read as unsigned, a double where a bitwise reader does
            // not take the bits back first, which `fold` sees through.
            Binary::UShr if self.bits_bet(left, right) => {
                let (a, b) = (
                    self.truncated(left, Some(right)),
                    self.truncated(right, Some(left)),
                );
                let bits = self.add(Op::Int32ShrLogical, vec![a, b], Repr::Int32, Type::Int32);
                // By a constant count of one or more, the answer is below 2³¹, an integer.
                let counted = match self.graph.node(b).op {
                    Op::Int32Constant(by) => Some(by),
                    Op::Constant(held) => Value::from_bits(held).as_int(),
                    _ => None,
                };
                if counted.is_some_and(|by| by & 31 != 0) {
                    Some(self.tag_int32(bits))
                } else {
                    let number =
                        self.add(Op::Uint32ToFloat64, vec![bits], Repr::Float64, Type::Number);
                    Some(self.tag_float64(number))
                }
            }
            // An unsigned word by a whole constant, `(x >>> 0) % 65521`, the word's remainder, which
            // never hands back. `fold` reads it signed where it is below the sign.
            Binary::Rem
                if let Some(word) = self.unsigned_word(left)
                    && let Some(divisor) = self.word_divisor(right) =>
            {
                let by = self.add(
                    Op::Int32Constant(divisor as i32),
                    Vec::new(),
                    Repr::Int32,
                    Type::Int32,
                );
                let rest = self.add(Op::Uint32Rem, vec![word, by], Repr::Int32, Type::Int32);
                let number = self.add(Op::Uint32ToFloat64, vec![rest], Repr::Float64, Type::Number);
                Some(self.tag_float64(number))
            }
            // Integers where the site has not lost that bet.
            Binary::Add | Binary::Sub | Binary::Mul | Binary::Rem
                if self.int_bet(left, right) && !self.fb.saw(self.at, Code::SAW_ODDBALL) =>
            {
                let (a, b) = (self.to_int32(left), self.to_int32(right));
                let int = match op {
                    Binary::Add => Op::Int32Add,
                    Binary::Sub => Op::Int32Sub,
                    Binary::Mul => Op::Int32Mul,
                    _ => Op::Int32Rem,
                };
                let answer = self.guarded(int, vec![a, b], Repr::Int32, Type::Int32);
                Some(self.tag_int32(answer))
            }
            // A remainder of doubles, C's `fmod`, the language's `%`, a call with the two in
            // registers. And `**`, which is `Math.pow`'s call.
            Binary::Rem | Binary::Pow
                if let Some((text_left, text_right)) =
                    self.number_bet_texts(left, right, false) =>
            {
                let (a, b) = (
                    self.number_at_site(left, text_left),
                    self.number_at_site(right, text_right),
                );
                let function = if op == Binary::Rem {
                    crate::vm::js_fmod as *const ()
                } else {
                    crate::vm::js_pow as *const ()
                } as usize as u64;
                let answer = self.add(
                    Op::Float64Call { function },
                    vec![a, b],
                    Repr::Float64,
                    Type::Number,
                );
                Some(self.tag_float64(answer))
            }
            // Numbers, `undefined`, `null` and booleans added, each converted in place.
            Binary::Add if self.oddball_sum(left, right) => {
                let (a, b) = (self.number_or_oddball(left), self.number_or_oddball(right));
                let answer = self.add(Op::Float64Add, vec![a, b], Repr::Float64, Type::Number);
                Some(self.tag_float64(answer))
            }
            // `undefined`, `null` and the booleans converted in place where the site has met them,
            // but not at an addition that joined strings.
            Binary::Add if self.number_bet(left, right) => {
                let (a, b) = (self.summand(left), self.summand(right));
                let answer = self.add(Op::Float64Add, vec![a, b], Repr::Float64, Type::Number);
                Some(self.tag_float64(answer))
            }
            Binary::Sub | Binary::Mul | Binary::Div
                if let Some((text_left, text_right)) =
                    self.number_bet_texts(left, right, false) =>
            {
                let (a, b) = (
                    self.number_at_site(left, text_left),
                    self.number_at_site(right, text_right),
                );
                let float = match op {
                    Binary::Sub => Op::Float64Sub,
                    Binary::Mul => Op::Float64Mul,
                    _ => Op::Float64Div,
                };
                let answer = self.add(float, vec![a, b], Repr::Float64, Type::Number);
                Some(self.tag_float64(answer))
            }
            // A string joined with a number.
            Binary::Add if let Some(string_left) = self.number_join(left, right) => {
                let (string, number) = if string_left {
                    (left, right)
                } else {
                    (right, left)
                };
                self.guard_string(string);
                let number = self.boxed_number(number);
                let text = self.add(
                    Op::Runtime(RuntimeCall::NumberToString),
                    vec![number],
                    Repr::Tagged,
                    Type::String,
                );
                // `n + ""`, the number as a string, there is nothing to join it with.
                if self.is_empty_string(string) {
                    Some(text)
                } else {
                    let (first, second) = if string_left {
                        (string, text)
                    } else {
                        (text, string)
                    };
                    Some(self.effect(
                        Op::Runtime(RuntimeCall::JoinStrings { in_place: false }),
                        vec![first, second],
                        Repr::Tagged,
                        Type::String,
                    ))
                }
            }
            // Two strings joined where the site has joined only strings and numbers.
            Binary::Add if self.join_bet(left, right) => {
                self.guard_string(left);
                self.guard_string(right);
                // `s + ""` and `"" + s` are `s`, once it is known to be a string.
                if self.is_empty_string(right) {
                    Some(left)
                } else if self.is_empty_string(left) {
                    Some(right)
                } else {
                    Some(self.effect(
                        Op::Runtime(RuntimeCall::JoinStrings { in_place: false }),
                        vec![left, right],
                        Repr::Tagged,
                        Type::String,
                    ))
                }
            }
            // Two bigints, each checked, by the operator's own entry.
            Binary::Add
            | Binary::Sub
            | Binary::Mul
            | Binary::Rem
            | Binary::Div
            | Binary::BitAnd
            | Binary::BitOr
            | Binary::BitXor
            | Binary::Shl
            | Binary::Shr
                if self.bigint_bet(op, left, right) =>
            {
                self.guard_bigint(left);
                self.guard_bigint(right);
                // In the order of the runtime's entries (`backend::Runtime::bigint_arithmetic`).
                let which = match op {
                    Binary::Add => 0,
                    Binary::Sub => 1,
                    Binary::Mul => 2,
                    Binary::Rem => 3,
                    Binary::Div => 4,
                    Binary::BitAnd => 5,
                    Binary::BitOr => 6,
                    Binary::BitXor => 7,
                    Binary::Shl => 8,
                    _ => 9,
                };
                let call = RuntimeCall::BigIntArithmetic {
                    which,
                    site: self.site(),
                };
                Some(self.effect(
                    Op::Runtime(call),
                    vec![left, right],
                    Repr::Tagged,
                    Type::Any,
                ))
            }
            // A string joined with `true`, `false`, `undefined` or `null`, the word the engine
            // prints for it, one call that runs no program. `"write ret = " + ret` in node's
            // `write_`, which builds its debug line whether or not it is printed.
            Binary::Add if let Some(string_left) = self.string_with_word(left, right) => {
                let (string, word) = if string_left {
                    (left, right)
                } else {
                    (right, left)
                };
                self.guard_string(string);
                let word = if self.graph.node(word).repr == Repr::Bool {
                    self.tag_bool(word)
                } else {
                    word
                };
                Some(self.effect(
                    Op::Runtime(RuntimeCall::ConcatPrimitive { string_left }),
                    vec![string, word],
                    Repr::Tagged,
                    Type::String,
                ))
            }
            Binary::Add if let Some(string_left) = self.string_with_object(left, right) => {
                Some(self.join_object(left, right, string_left))
            }
            // A string joined with strings and with numbers, as the site has met both.
            Binary::Add if let Some(string_left) = self.text_or_number_join(left, right) => {
                Some(self.join_text_or_number(left, right, string_left))
            }
            _ => None,
        };
        let answer = match answer {
            Some(answer) => answer,
            None => self.effect(
                Op::Runtime(RuntimeCall::Binary {
                    op: op as u8,
                    site: self.site(),
                }),
                vec![left, right],
                Repr::Tagged,
                Type::Any,
            ),
        };
        self.push(answer);
    }

    /// `ToInt32` of a number as a bitwise operator takes it.
    fn truncated(&mut self, value: NodeId, beside: Option<NodeId>) -> NodeId {
        let node = self.graph.node(value);
        if node.repr == Repr::Int32 {
            return value;
        }
        if node.op == Op::TagInt32 {
            return node.inputs[0];
        }
        // `undefined` and `null` are zero.
        if matches!(node.ty, Type::Undefined | Type::Null) {
            return self.add(Op::Int32Constant(0), Vec::new(), Repr::Int32, Type::Int32);
        }
        // A boolean is a zero or a one, the one this body made, or the low bit of the singleton.
        if node.ty == Type::Bool {
            if node.op == Op::TagBool {
                let bit = node.inputs[0];
                return self.add(Op::BoolToInt32, vec![bit], Repr::Int32, Type::Int32);
            }
            let word = self.add(Op::UntagToInt32, vec![value], Repr::Int32, Type::Int32);
            let one = self.add(Op::Int32Constant(1), Vec::new(), Repr::Int32, Type::Int32);
            return self.add(Op::Int32And, vec![word, one], Repr::Int32, Type::Int32);
        }
        // Not where the site has met a double, `ToInt32` of any number being total, so a number
        // operand is cut rather than checked.
        let double = matches!(node.op, Op::TagFloat64 | Op::TagFloat64Bits)
            || node.repr == Repr::Float64
            || node.ty == Type::Number;
        let integer = node.ty == Type::Int32;
        // The double the site met may have been the other side's, where that is a constant one,
        // `seed ^ 0xc761c23c`.
        let explained = beside.is_some_and(|other| {
            matches!(self.graph.node(other).op, Op::Constant(bits) if Value::from_bits(bits).is_number() && Value::from_bits(bits).as_int().is_none())
                || matches!(self.graph.node(other).op, Op::Float64Constant(_))
        });
        let seen = if explained {
            Code::SAW_ODDBALL
        } else {
            Code::SAW_ODDBALL | Code::SAW_DOUBLE
        };
        if integer || (!double && !self.failed(Failed::INT32) && !self.fb.saw(self.at, seen)) {
            return self.to_int32(value);
        }
        // A value of any kind where the site met a double or lost that bet, cut where it stands, an
        // integer's word as it is and a double truncated.
        if !double && node.repr == Repr::Tagged && !self.fb.saw(self.at, Code::SAW_ODDBALL) {
            return self.guarded(Op::TruncateToInt32, vec![value], Repr::Int32, Type::Int32);
        }
        let double = self.number_at_site(value, false);
        self.add(Op::Float64ToInt32, vec![double], Repr::Int32, Type::Int32)
    }

    /// A comparison, as a boolean the branch or the boxing after it takes.
    fn compare(&mut self, op: Compare, left: NodeId, right: NodeId) -> NodeId {
        // A site written `===`, only its feedback says which sides were canonical strings.
        let strict = matches!(op, Compare::StrictEq | Compare::StrictNe);
        let ordered = matches!(op, Compare::Lt | Compare::Le | Compare::Gt | Compare::Ge);
        // Which sides may be strings converted in place, as the interpreter's operands were.
        let texts = if ordered {
            self.number_bet_texts(left, right, true)
        } else {
            None
        };
        // `a > b` is `b < a`, and `a >= b` is `b <= a`, for doubles too, NaN included.
        let (op, left, right, texts) = match op {
            Compare::Gt => (Compare::Lt, right, left, texts.map(|(a, b)| (b, a))),
            Compare::Ge => (Compare::Le, right, left, texts.map(|(a, b)| (b, a))),
            other => (other, left, right, texts),
        };
        // Not where the site has met `undefined`, `null` or a boolean, which are no integers. The
        // bit is the ordering's own, at an equality it says something else (`SAW_LEFT_VALUE`).
        if ordered && self.int_bet(left, right) && !self.fb.saw(self.at, Code::SAW_ODDBALL) {
            let (a, b) = (self.to_int32(left), self.to_int32(right));
            return if op == Compare::Lt {
                self.add(Op::Int32LessThan, vec![a, b], Repr::Bool, Type::Bool)
            } else {
                // `a <= b` is `!(b < a)` on integers, which have no NaN.
                let less = self.add(Op::Int32LessThan, vec![b, a], Repr::Bool, Type::Bool);
                self.add(Op::BoolNot, vec![less], Repr::Bool, Type::Bool)
            };
        }
        if ordered && let Some((text_left, text_right)) = texts {
            let (a, b) = (
                self.number_at_site(left, text_left),
                self.number_at_site(right, text_right),
            );
            let node = if op == Compare::Lt {
                Op::Float64LessThan
            } else {
                Op::Float64LessThanOrEqual
            };
            return self.add(node, vec![a, b], Repr::Bool, Type::Bool);
        }
        // Two strings ordered by a leaf shim.
        if ordered && self.ordered_texts(left, right) {
            self.guard_string(left);
            self.guard_string(right);
            return self.add(
                Op::StringLessThan {
                    or_equal: op == Compare::Le,
                },
                vec![left, right],
                Repr::Bool,
                Type::Bool,
            );
        }
        // Two bigints ordered, where the site has ordered nothing else, each checked and their
        // cells compared in place.
        if ordered && self.ordered_bigints(left, right) {
            self.guard_bigint(left);
            self.guard_bigint(right);
            return self.add(
                Op::BigIntLessThan {
                    or_equal: op == Compare::Le,
                },
                vec![left, right],
                Repr::Bool,
                Type::Bool,
            );
        }
        // A bigint ordered against zero by its sign.
        if ordered && let Some(zero_left) = self.bigint_against_zero(left, right) {
            let bigint = if zero_left { right } else { left };
            self.guard_bigint(bigint);
            let sign = self.add(Op::BigIntSign, vec![bigint], Repr::Int32, Type::Int32);
            let zero = self.add(Op::Int32Constant(0), Vec::new(), Repr::Int32, Type::Int32);
            let (a, b) = if zero_left {
                (zero, sign)
            } else {
                (sign, zero)
            };
            return if op == Compare::Lt {
                self.add(Op::Int32LessThan, vec![a, b], Repr::Bool, Type::Bool)
            } else {
                let less = self.add(Op::Int32LessThan, vec![b, a], Repr::Bool, Type::Bool);
                self.add(Op::BoolNot, vec![less], Repr::Bool, Type::Bool)
            };
        }
        // `x == null` is `x` being one of the two, and nothing the program can see, no coercion.
        // Not for an object that says it is `undefined` (`[[IsHTMLDDA]]`), the body leaves for it.
        let nullish = |builder: &Self, value: NodeId| {
            matches!(builder.graph.node(value).ty, Type::Null | Type::Undefined)
        };
        if matches!(op, Compare::LooseEq | Compare::LooseNe) {
            let other = if nullish(self, right) {
                Some(left)
            } else if nullish(self, left) {
                Some(right)
            } else {
                None
            };
            let equal = match other {
                Some(other) if self.detectable(other) => Some(self.is_nullish(other)),
                Some(_) => None,
                // A number beside a string, the string's number compared, which runs no program.
                None if let Some((number, text)) = self.number_beside_text(left, right) => {
                    let converted = self.add(
                        Op::Runtime(RuntimeCall::StringToNumber),
                        vec![text],
                        Repr::Tagged,
                        Type::Number,
                    );
                    let (a, b) = (self.to_float64(number), self.to_float64(converted));
                    Some(self.add(Op::Float64Equal, vec![a, b], Repr::Bool, Type::Bool))
                }
                // Where the interpreter saw only objects and nullish values compared here, what
                // `==` asks is whether they are the same one.
                None if self.fb.saw(self.at, Code::SAW_REFERENCE)
                    && !self.fb.saw(
                        self.at,
                        Code::SAW_OTHER | Code::SAW_DOUBLE | Code::SAW_SYMBOLS,
                    )
                    && !self.failed(Failed::SHAPE)
                    && self.detectable(left)
                    && self.detectable(right) =>
                {
                    Some(self.guarded(
                        Op::ReferenceEqual,
                        vec![left, right],
                        Repr::Bool,
                        Type::Bool,
                    ))
                }
                // Strings, and two of those or one beside a string, what `==` asks is what `===`
                // does but for the nullish pair, and a pair it would convert leaves.
                None if self.fb.saw(self.at, Code::SAW_OTHER)
                    && self
                        .fb
                        .saw(self.at, Code::SAW_REFERENCE | Code::SAW_NOT_TEXT)
                    && !self.fb.saw(
                        self.at,
                        Code::SAW_COERCED | Code::SAW_DOUBLE | Code::SAW_SYMBOLS,
                    )
                    && ![left, right].iter().any(|&side| {
                        matches!(
                            self.graph.node(side).ty,
                            Type::Int32 | Type::Number | Type::Bool
                        )
                    })
                    && !self.failed(Failed::SHAPE)
                    && !self.effected
                    && self.detectable(left)
                    && self.detectable(right) =>
                {
                    Some(self.guarded(
                        Op::TextOrReferenceEqual,
                        vec![left, right],
                        Repr::Bool,
                        Type::Bool,
                    ))
                }
                // Two symbols compared, each checked.
                None if self.fb.saw(self.at, Code::SAW_SYMBOLS)
                    && !self.fb.saw(
                        self.at,
                        Code::SAW_OTHER | Code::SAW_DOUBLE | Code::SAW_REFERENCE,
                    )
                    && !self.failed(Failed::SHAPE)
                    && !self.effected =>
                {
                    for side in [left, right] {
                        let symbol = self.add(Op::TypeOfIs(5), vec![side], Repr::Bool, Type::Bool);
                        self.guarded(Op::CheckTrue, vec![symbol], Repr::None, Type::Never);
                    }
                    Some(self.add(Op::SameBits, vec![left, right], Repr::Bool, Type::Bool))
                }
                // A boolean against a side met as no number, reference or symbol, compared by bits.
                None if (self.graph.node(left).ty == Type::Bool)
                    != (self.graph.node(right).ty == Type::Bool)
                    && !self.fb.saw(
                        self.at,
                        Code::SAW_DOUBLE | Code::SAW_REFERENCE | Code::SAW_SYMBOLS,
                    )
                    && !self.failed(Failed::SHAPE)
                    && !self.effected =>
                {
                    let other = if self.graph.node(left).ty == Type::Bool {
                        right
                    } else {
                        left
                    };
                    let boolean = self.add(Op::TypeOfIs(2), vec![other], Repr::Bool, Type::Bool);
                    self.guarded(Op::CheckTrue, vec![boolean], Repr::None, Type::Never);
                    Some(self.add(Op::SameBits, vec![left, right], Repr::Bool, Type::Bool))
                }
                None => None,
            };
            if let Some(equal) = equal {
                return if op == Compare::LooseNe {
                    self.add(Op::BoolNot, vec![equal], Repr::Bool, Type::Bool)
                } else {
                    equal
                };
            }
        }
        // `==` and `===` on two numbers are one comparison, of integers where the site bets on
        // them, of doubles where it bets on numbers, and `!=` the negation, `NaN` included.
        if matches!(
            op,
            Compare::StrictEq | Compare::StrictNe | Compare::LooseEq | Compare::LooseNe
        ) {
            let negated = matches!(op, Compare::StrictNe | Compare::LooseNe);
            let numeric = |builder: &Self, value: NodeId| builder.graph.node(value).ty.is_number();
            let loose = matches!(op, Compare::LooseEq | Compare::LooseNe);
            let int32 = |builder: &Self, value: NodeId| builder.graph.node(value).ty == Type::Int32;
            let equal = if int32(self, left) && int32(self, right) {
                // Two integers already, nothing to bet, and taking the tag off one is no check.
                let (a, b) = (self.to_int32(left), self.to_int32(right));
                Some(self.add(Op::Int32Equal, vec![a, b], Repr::Bool, Type::Bool))
            } else if numeric(self, left) && numeric(self, right) {
                // Two numbers already, `NaN` unequal to itself as the double compare has it.
                let (a, b) = (self.to_float64(left), self.to_float64(right));
                Some(self.add(Op::Float64Equal, vec![a, b], Repr::Bool, Type::Bool))
            } else if self.int_bet(left, right)
                && (loose || numeric(self, left) || numeric(self, right) || self.saw_numbers())
            {
                let (a, b) = (self.to_int32(left), self.to_int32(right));
                Some(self.add(Op::Int32Equal, vec![a, b], Repr::Bool, Type::Bool))
            } else if (loose || self.saw_numbers()) && self.number_bet(left, right) {
                let (a, b) = (self.to_float64(left), self.to_float64(right));
                Some(self.add(Op::Float64Equal, vec![a, b], Repr::Bool, Type::Bool))
            } else {
                None
            };
            if let Some(equal) = equal {
                return if negated {
                    self.add(Op::BoolNot, vec![equal], Repr::Bool, Type::Bool)
                } else {
                    equal
                };
            }
        }
        // `==` between two values of one known kind is `===`, two strings, two booleans, two
        // objects, `typeof a != typeof b` compares two of `typeof`'s strings.
        let kind = |builder: &Self, value: NodeId| builder.graph.node(value).ty;
        let op = match op {
            Compare::LooseEq | Compare::LooseNe
                if kind(self, left) == kind(self, right)
                    && matches!(kind(self, left), Type::String | Type::Bool | Type::Object) =>
            {
                if op == Compare::LooseEq {
                    Compare::StrictEq
                } else {
                    Compare::StrictNe
                }
            }
            // `==` of two strings, where that is all the site compared, as `===`.
            Compare::LooseEq | Compare::LooseNe if self.texts_only(left, right) => {
                self.guard_string(left);
                self.guard_string(right);
                if op == Compare::LooseEq {
                    Compare::StrictEq
                } else {
                    Compare::StrictNe
                }
            }
            other => other,
        };
        if matches!(op, Compare::StrictEq | Compare::StrictNe)
            && let Some(side) = self.identity_side(left, right)
        {
            // A side only ever a reference, a singleton or a symbol makes `===` a compare of bits.
            self.guard_reference(side);
            let equal = self.add(Op::SameBits, vec![left, right], Repr::Bool, Type::Bool);
            return if op == Compare::StrictNe {
                self.add(Op::BoolNot, vec![equal], Repr::Bool, Type::Bool)
            } else {
                equal
            };
        }
        // Both sides only ever compared by bits, each checked once, and one compare.
        if matches!(op, Compare::StrictEq | Compare::StrictNe)
            && strict
            && self.identities(left, right)
        {
            self.guard_identity(left);
            self.guard_identity(right);
            let equal = self.add(Op::SameBits, vec![left, right], Repr::Bool, Type::Bool);
            return if op == Compare::StrictNe {
                self.add(Op::BoolNot, vec![equal], Repr::Bool, Type::Bool)
            } else {
                equal
            };
        }
        if matches!(op, Compare::StrictEq | Compare::StrictNe) {
            // Two canonical strings are equal exactly where they are the same string.
            let equal = match (self.canonical(left), self.canonical(right)) {
                (true, true) => {
                    Some(self.add(Op::SameBits, vec![left, right], Repr::Bool, Type::Bool))
                }
                (false, true) | (true, false) => {
                    let (value, constant) = if self.canonical(right) {
                        (left, right)
                    } else {
                        (right, left)
                    };
                    self.canonical_length(constant).map(|length| {
                        let units = self.canonical_units(constant);
                        self.add(
                            Op::StrictEqualCanonical { length, units },
                            vec![value, constant],
                            Repr::Bool,
                            Type::Bool,
                        )
                    })
                }
                (false, false) => None,
            };
            if let Some(equal) = equal {
                return if op == Compare::StrictNe {
                    self.add(Op::BoolNot, vec![equal], Repr::Bool, Type::Bool)
                } else {
                    equal
                };
            }
            let content = !(matches!(
                self.graph.node(left).ty,
                Type::Int32 | Type::Number | Type::Bool | Type::Undefined | Type::Null
            ) || matches!(
                self.graph.node(right).ty,
                Type::Int32 | Type::Number | Type::Bool | Type::Undefined | Type::Null
            ) || self.canonical(left) && self.canonical(right));
            let equal = self.add(
                Op::StrictEqual { content },
                vec![left, right],
                Repr::Bool,
                Type::Bool,
            );
            return if op == Compare::StrictNe {
                self.add(Op::BoolNot, vec![equal], Repr::Bool, Type::Bool)
            } else {
                equal
            };
        }
        // `index in array` answered from the element read's bets.
        if op == Compare::In
            && (matches!(self.graph.node(left).ty, Type::Int32 | Type::Number)
                || self
                    .code
                    .flags
                    .contains(crate::bytecode::CodeFlags::PRIVILEGED)
                    && self.graph.node(left).ty == Type::Any)
            && !self.effected
            && !self.fb.saw(self.at, Code::SAW_TYPED | Code::SAW_EXOTIC)
            && !self.failed(Failed::SHAPE)
            && !self.failed(Failed::BOUNDS)
            && !self.failed(Failed::HOLE)
            && !self.failed(Failed::INT32)
        {
            let (key, object) = (left, right);
            self.guard_object(object);
            let classes = self.guard_read_kind(object, self.classes_of(object));
            let index = self.to_int32(key);
            let (run, length) = self.run_of(object);
            self.check_bounds(index, length);
            if classes & kind::HOLEY_CLASS != 0 {
                let doubles = classes & kind::DOUBLE_CLASS != 0;
                let element = self.add(
                    Op::LoadElement { doubles },
                    vec![run, index],
                    Repr::Tagged,
                    Type::Any,
                );
                self.guarded(Op::CheckNotHole, vec![element], Repr::None, Type::Never);
            }
            let yes = self.constant(Value::TRUE.bits());
            return self.truthy(yes);
        }
        // `"name" in object`, a constant name, the shared table's answer where the code is, and the
        // engine's `in`, which writes one, where it has none.
        if op == Compare::In
            && let Some(key) = self.constant_name(left)
        {
            let key = key.word();
            let probe = Engine::probe_of_name(key) as u32;
            let has = Op::HasMegamorphic {
                table: self.table,
                key,
                probe,
                op: op as u8,
                site: self.site(),
            };
            let boxed = self.effect(has, vec![left, right], Repr::Tagged, Type::Bool);
            return self.truthy(boxed);
        }
        // `key in object`, a key of any other kind, the shared table probed by the key's word where
        // it is a string or a symbol, and the engine's `in` otherwise.
        if op == Compare::In && !matches!(self.graph.node(left).ty, Type::Int32 | Type::Number) {
            let has = Op::HasKeyed {
                table: self.table,
                op: op as u8,
                site: self.site(),
            };
            let boxed = self.effect(has, vec![left, right], Repr::Tagged, Type::Bool);
            return self.truthy(boxed);
        }
        let call = if op == Compare::InstanceOf {
            let known = self.instance_cases(right);
            if let Some(answer) = self.instance_is(left, right, known) {
                return answer;
            }
            RuntimeCall::InstanceOfSite {
                op: op as u8,
                site: self.site(),
                known,
            }
        } else {
            RuntimeCall::Compare {
                op: op as u8,
                site: self.site(),
            }
        };
        let boxed = self.effect(
            Op::Runtime(call),
            vec![left, right],
            Repr::Tagged,
            Type::Bool,
        );
        self.truthy(boxed)
    }

    /// The `instanceof` answers of a constant right side by left layout, four at most.
    ///
    /// Answers one more than where the graph keeps them, or zero where there are none.
    fn instance_cases(&mut self, right: NodeId) -> u16 {
        use rockjumper_jit::opt::graph::{INSTANCE_PRIMITIVE, InstanceCases};
        let Op::Constant(bits) = self.graph.node(right).op else {
            return 0;
        };
        let value = Value::from_bits(bits);
        if !value.is_object() {
            return 0;
        }
        let constructor = crate::heap::object::ObjectId::from_raw(value.as_handle());
        let Some((shape, slot, prototype)) = self.engine.prototype_of_constructor(constructor)
        else {
            return 0;
        };
        let (mut layouts, mut answers, mut found) = ([u32::MAX; 4], 0u8, 0usize);
        // The records the index places this constructor's at, not the whole table.
        let positions = self
            .engine
            .instance_index
            .and_then(|index| index.get(&constructor.raw()))
            .map_or(&[][..], |held| &**held);
        for entry in positions
            .iter()
            .filter_map(|&at| self.engine.instances.get(at as usize))
        {
            let holds = entry.constructor == constructor
                && entry.constructor_shape == shape
                && entry.generation == self.engine.protos
                && entry.prototype_slot == slot
                && entry.prototype == prototype;
            let layout = if entry.shape.is_none() {
                INSTANCE_PRIMITIVE
            } else {
                entry.shape.raw()
            };
            if !holds || layouts[..found].contains(&layout) {
                continue;
            }
            if found == layouts.len() {
                break;
            }
            layouts[found] = layout;
            answers |= u8::from(entry.answer) << found;
            found += 1;
        }
        if found == 0 {
            return 0;
        }
        // A left side that is no object is `false` wherever one answer about the constructor holds.
        if found < layouts.len() && !layouts[..found].contains(&INSTANCE_PRIMITIVE) {
            layouts[found] = INSTANCE_PRIMITIVE;
            found += 1;
        }
        // The chains the answers were walked up, each left layout's, and the constructor's own,
        // where a `Symbol.hasInstance` would be found.
        for &layout in &layouts[..found] {
            if layout != INSTANCE_PRIMITIVE {
                self.guard_chains(&[layout]);
            }
        }
        self.guard_chains(&[shape.raw()]);
        let capacity = self.capacity(shape.raw());
        let cases = InstanceCases {
            right: constructor.raw(),
            right_shape: shape.raw(),
            prototype_slot: slot,
            capacity,
            prototype: prototype.raw(),
            layouts,
            answers,
        };
        self.graph.instance_cases.push(cases);
        u16::try_from(self.graph.instance_cases.len()).unwrap_or(0)
    }

    /// `left instanceof C` answered by the left side's layout alone ([`Op::InstanceIs`]).
    ///
    /// A layout the cases do not name leaves. Off with `ROCKJUMPER_JIT_PASSES_OFF=instances`.
    fn instance_is(&mut self, left: NodeId, right: NodeId, known: u16) -> Option<NodeId> {
        let cases = *self
            .graph
            .instance_cases
            .get(usize::from(known.checked_sub(1)?))?;
        if self.effected || self.failed(Failed::SHAPE) || rockjumper_jit::opt::skips("instances") {
            return None;
        }
        // Only of a constructor asked about one kind of object.
        let objects = cases
            .layouts
            .iter()
            .filter(|&&layout| {
                layout != u32::MAX && layout != rockjumper_jit::opt::graph::INSTANCE_PRIMITIVE
            })
            .count();
        if objects > INSTANCE_LAYOUTS {
            return None;
        }
        self.guard_prototype_at(
            right,
            cases.right_shape,
            cases.prototype_slot,
            cases.prototype,
        );
        // Every layout the left side may have answers alike, no test at all.
        let answer_of = |layout: u32| {
            (0..4)
                .find(|&at| cases.layouts[at] == layout)
                .map(|at| cases.answers >> at & 1 != 0)
        };
        if let Some(layouts) = self.known.possible(self.held(left)) {
            let mut answers = layouts.iter().map(|&layout| answer_of(layout));
            if let Some(Some(first)) = answers.next()
                && answers.all(|answer| answer == Some(first))
            {
                return Some(self.add(
                    Op::Int32Constant(i32::from(first)),
                    Vec::new(),
                    Repr::Bool,
                    Type::Bool,
                ));
            }
        }
        Some(self.guarded(Op::InstanceIs { known }, vec![left], Repr::Bool, Type::Bool))
    }

    /// A constant constructor checked to have the layout and `prototype` an answer was found under.
    fn guard_prototype_at(&mut self, constructor: NodeId, shape: u32, slot: u32, prototype: u32) {
        self.guard_shape(constructor, shape);
        let held = self.load_slot(Some(constructor), 0, slot);
        let expected = self.constant(Value::object(prototype).bits());
        let same = self.add(
            Op::StrictEqual { content: false },
            vec![held, expected],
            Repr::Bool,
            Type::Bool,
        );
        self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
    }

    fn unary(&mut self, op: Unary) -> Result<(), Refusal> {
        let value = self.pop();
        let answer = match op {
            Unary::Inc | Unary::Dec if self.int_bet(value, value) => {
                let one = self.add(Op::Int32Constant(1), Vec::new(), Repr::Int32, Type::Int32);
                let int = self.to_int32(value);
                let op = if op == Unary::Inc {
                    Op::Int32Add
                } else {
                    Op::Int32Sub
                };
                let answer = self.guarded(op, vec![int, one], Repr::Int32, Type::Int32);
                self.tag_int32(answer)
            }
            Unary::Inc | Unary::Dec if self.number_bet(value, value) => {
                let one = self.add(
                    Op::Float64Constant(1.0),
                    Vec::new(),
                    Repr::Float64,
                    Type::Number,
                );
                let double = self.to_float64(value);
                let op = if op == Unary::Inc {
                    Op::Float64Add
                } else {
                    Op::Float64Sub
                };
                let answer = self.add(op, vec![double, one], Repr::Float64, Type::Number);
                self.tag_float64(answer)
            }
            // `+s` where the site met strings or oddballs, a number and a short digit string read in
            // place, anything else converted with no native's frame and nothing to leave by.
            Unary::Pos
                if self
                    .fb
                    .saw(self.at, Code::SAW_TEXT_LEFT | Code::SAW_ODDBALL) =>
            {
                self.effect(
                    Op::Runtime(RuntimeCall::ToNumber { bigint: false }),
                    vec![value],
                    Repr::Tagged,
                    Type::Number,
                )
            }
            // A number is its own numeric value. Anything else the engine converts.
            Unary::ToNumeric | Unary::Pos if self.number_bet(value, value) => {
                if !self.graph.node(value).ty.is_number() {
                    self.guarded(Op::CheckNumber, vec![value], Repr::None, Type::Number);
                }
                value
            }
            // A bigint too, where the site met nothing numeric, checked.
            Unary::ToNumeric
                if !self.effected
                    && !self.failed(Failed::SHAPE)
                    && self.fb.saw(self.at, Code::SAW_OTHER)
                    && !self.fb.saw(self.at, Code::SAW_DOUBLE)
                    && self.graph.node(value).ty == Type::Any =>
            {
                self.guard_bigint(value);
                value
            }
            Unary::Not => {
                let truthy = self.truthy(value);
                let not = self.add(Op::BoolNot, vec![truthy], Repr::Bool, Type::Bool);
                self.tag_bool(not)
            }
            // `x == null` and `x != null`, the loose test, which an `[[IsHTMLDDA]]` object passes
            // although it is neither, the body leaves for one.
            Unary::IsNullish | Unary::NotNullish => {
                if self.detectable(value) {
                    let nullish = self.is_nullish(value);
                    let answer = if op == Unary::NotNullish {
                        self.add(Op::BoolNot, vec![nullish], Repr::Bool, Type::Bool)
                    } else {
                        nullish
                    };
                    self.tag_bool(answer)
                } else {
                    self.effect(
                        Op::Runtime(RuntimeCall::Unary {
                            op: op as u8,
                            site: self.site(),
                        }),
                        vec![value],
                        Repr::Tagged,
                        Type::Bool,
                    )
                }
            }
            Unary::Void => self.constant(UNDEFINED),
            // `ToPropertyKey` of a key already an integer is the integer, where the object it is
            // for is one, nothing to coerce and nothing to run.
            Unary::ToPropertyKey
                if self.graph.node(value).ty == Type::Int32
                    && self
                        .frame
                        .stack
                        .last()
                        .is_some_and(|&base| self.graph.node(base).ty == Type::Object) =>
            {
                value
            }
            // A key only ever a primitive needs two checks, the base an object and the key not one.
            Unary::ToPropertyKey if !self.fb.saw(self.at, Code::SAW_OTHER) => {
                let base = *self
                    .frame
                    .stack
                    .last()
                    .ok_or("`ToPropertyKey` with no object under its key")?;
                self.guard_object(base);
                let primitive = matches!(
                    self.graph.node(value).ty,
                    Type::Int32
                        | Type::Number
                        | Type::String
                        | Type::Bool
                        | Type::Undefined
                        | Type::Null
                );
                if !primitive {
                    self.guarded(Op::CheckNotObject, vec![value], Repr::None, Type::Never);
                }
                value
            }
            Unary::ToPropertyKey => {
                let base = *self
                    .frame
                    .stack
                    .last()
                    .ok_or("`ToPropertyKey` with no object under its key")?;
                self.effect(
                    Op::Runtime(RuntimeCall::ToPropertyKey),
                    vec![base, value],
                    Repr::Tagged,
                    Type::Any,
                )
            }
            // Of a value whose kind is known, its name, so a `switch (typeof x)` on it folds before
            // its arms are built.
            Unary::TypeOf
                if let Some(which) = self.graph.type_name(value)
                    && let Some(names) = self.engine.type_of_names =>
            {
                self.constant(Value::string(names[usize::from(which)].raw()).bits())
            }
            // Of a value the site found of one kind, that kind's name behind a check.
            Unary::TypeOf
                if !self.effected
                    && !self.failed(Failed::SHAPE)
                    && let Some(which) = self.one_type_of_answer()
                    && let Some(names) = self.engine.type_of_names =>
            {
                let is = self.add(Op::TypeOfIs(which), vec![value], Repr::Bool, Type::Bool);
                self.guarded(Op::CheckTrue, vec![is], Repr::None, Type::Never);
                self.constant(Value::string(names[usize::from(which)].raw()).bits())
            }
            // By the tag otherwise, which has every value's name and never leaves.
            Unary::TypeOf
                if !self.effected
                    && self.engine.type_of_names.is_some()
                    && self.detectable(value) =>
            {
                let held = self.engine.type_of_names.expect("just asked");
                let names = held.map(crate::heap::arena::Id::raw);
                self.guarded(
                    Op::TypeOfTag { names },
                    vec![value],
                    Repr::Tagged,
                    Type::String,
                )
            }
            // A string is its own, a template literal's `${s}` asks nothing.
            Unary::ToString if self.graph.node(value).ty == Type::String => value,
            // A number's `${i}` written out as `String(i)` and `"v" + i` write it, without the
            // engine's dispatch on what it was given.
            Unary::ToString if matches!(self.graph.node(value).ty, Type::Int32 | Type::Number) => {
                let number = self.boxed_number(value);
                self.add(
                    Op::Runtime(RuntimeCall::NumberToString),
                    vec![number],
                    Repr::Tagged,
                    Type::String,
                )
            }
            // A value no type says is a string, made one, itself where it is one, tested by its
            // tag, and the engine's `ToString` only where not.
            Unary::ToString => {
                let string = self.add(Op::TypeOfIs(4), vec![value], Repr::Bool, Type::Bool);
                let site = self.site();
                self.either(
                    string,
                    Type::String,
                    |_| value,
                    |builder| {
                        builder.effect(
                            Op::Runtime(RuntimeCall::Unary { op: op as u8, site }),
                            vec![value],
                            Repr::Tagged,
                            Type::String,
                        )
                    },
                )
            }
            Unary::TypeOf => self.effect(
                Op::Runtime(RuntimeCall::Unary {
                    op: op as u8,
                    site: self.site(),
                }),
                vec![value],
                Repr::Tagged,
                Type::String,
            ),
            // `~x`, ToInt32, and every bit flipped.
            Unary::BitNot if self.bits_bet(value, value) => {
                let int = self.truncated(value, None);
                let ones = self.add(Op::Int32Constant(-1), Vec::new(), Repr::Int32, Type::Int32);
                let answer = self.add(Op::Int32Xor, vec![int, ones], Repr::Int32, Type::Int32);
                self.tag_int32(answer)
            }
            // `-6` is a constant, not a product, `a + -6` is then an integer sum an index can be.
            Unary::Neg
                if let Op::Constant(bits) = self.graph.node(value).op
                    && Value::from_bits(bits).is_number() =>
            {
                self.constant(Value::number(-Value::from_bits(bits).as_number()).bits())
            }
            // An integer where the site has only ever made one, leaving at zero and at the one that
            // overflows.
            Unary::Neg if self.int_bet(value, value) => {
                let int = self.to_int32(value);
                let answer = self.guarded(Op::Int32Neg, vec![int], Repr::Int32, Type::Int32);
                self.tag_int32(answer)
            }
            // `-x` on a number, a product with -1, which is exact for every double, zeros and `NaN`
            // included.
            Unary::Neg if self.number_bet(value, value) => {
                let double = self.to_float64(value);
                let minus = self.add(
                    Op::Float64Constant(-1.0),
                    Vec::new(),
                    Repr::Float64,
                    Type::Number,
                );
                let answer = self.add(
                    Op::Float64Mul,
                    vec![double, minus],
                    Repr::Float64,
                    Type::Number,
                );
                self.tag_float64(answer)
            }
            // A destructuring's source may not be `null` or `undefined`.
            Unary::RequireCoercible
                if !matches!(
                    self.graph.node(value).ty,
                    Type::Any | Type::Undefined | Type::Null
                ) =>
            {
                value
            }
            Unary::RequireCoercible if !self.failed(Failed::SHAPE) => {
                let nullish = self.is_nullish(value);
                let coercible = self.add(Op::BoolNot, vec![nullish], Repr::Bool, Type::Bool);
                self.guarded(Op::CheckTrue, vec![coercible], Repr::None, Type::Never);
                value
            }
            Unary::Neg
            | Unary::Pos
            | Unary::BitNot
            | Unary::Inc
            | Unary::Dec
            | Unary::ToNumeric
            | Unary::RequireCoercible => self.effect(
                Op::Runtime(RuntimeCall::Unary {
                    op: op as u8,
                    site: self.site(),
                }),
                vec![value],
                Repr::Tagged,
                Type::Any,
            ),
            other @ Unary::ToObject => {
                refuse!("an operator this compiler does not take yet: {other:?}")
            }
        };
        self.push(answer);
        Ok(())
    }

    /// What a value is worth as a condition.
    ///
    /// A boolean is compared with `true`, anything else is `Truthy`, which carries a frame.
    fn truthy(&mut self, value: NodeId) -> NodeId {
        // A boolean this body boxed is the boolean.
        if self.graph.node(value).op == Op::TagBool {
            return self.graph.node(value).inputs[0];
        }
        if self.graph.node(value).ty == Type::Bool {
            let yes = self.constant(TRUE);
            return self.add(
                Op::StrictEqual { content: false },
                vec![value, yes],
                Repr::Bool,
                Type::Bool,
            );
        }
        if self.effected || self.failed(Failed::NUMBER) || !self.detectable(value) {
            // A condition that met a string or a bigint, or an `[[IsHTMLDDA]]` object, the engine
            // answers `!x`, and the answer is whether that was `false`.
            let not = self.effect(
                Op::Runtime(RuntimeCall::Unary {
                    op: Unary::Not as u8,
                    site: self.site(),
                }),
                vec![value],
                Repr::Tagged,
                Type::Bool,
            );
            let no = self.constant(FALSE);
            return self.add(
                Op::StrictEqual { content: false },
                vec![not, no],
                Repr::Bool,
                Type::Bool,
            );
        }
        // A value of a field of objects or nullish is true where it is an object, one tag bit.
        let key = self.held(value);
        if let Some(fact) = self.known.fields_of_objects.get(&key).cloned()
            && self.rely_on_field(&fact, false)
        {
            if !fact.nullable {
                return self.add(Op::Int32Constant(1), Vec::new(), Repr::Bool, Type::Bool);
            }
            let nullish = self.add(Op::IsNullishReference, vec![value], Repr::Bool, Type::Bool);
            return self.add(Op::BoolNot, vec![nullish], Repr::Bool, Type::Bool);
        }
        self.add(Op::Truthy, vec![value], Repr::Bool, Type::Bool)
    }

    /// What an always-constructed body returns, a primitive giving the object `new` made.
    ///
    /// Other bodies answer what they returned and the caller chooses. Off with
    /// `ROCKJUMPER_JIT_PASSES_OFF=answer`.
    fn construct_answer(&mut self, value: NodeId) -> NodeId {
        use crate::bytecode::CodeFlags as F;
        let flags = self.code.flags;
        // A class constructor is a method as well, and the one method that is constructed.
        let class = flags.contains(F::CONSTRUCTOR);
        if !class
            && (flags.intersects(
                F::ARROW
                    .union(F::METHOD)
                    .union(F::GENERATOR)
                    .union(F::ASYNC),
            ) || !rockjumper_jit::opt::skips("answer"))
        {
            return value;
        }
        if self.graph.node(value).ty == Type::Object {
            return value;
        }
        let receiver = self.add(Op::Receiver, Vec::new(), Repr::Tagged, Type::Any);
        if class {
            return self.add(
                Op::ConstructAnswer,
                vec![value, receiver],
                Repr::Tagged,
                Type::Any,
            );
        }
        let new_target = self.frame.special[NEW_TARGET];
        self.add(
            Op::ConstructAnswer,
            vec![value, receiver, new_target],
            Repr::Tagged,
            Type::Any,
        )
    }

    /// Whether a `parseInt` call reads in tens, given no radix or the constant `10`.
    fn radix_ten(&self, inputs: &[NodeId]) -> bool {
        inputs.get(3).is_none_or(|&radix| {
            matches!(self.graph.node(radix).op, Op::Constant(bits) if bits == Value::int(10).bits())
        })
    }

    /// `f.call(t, …)` made `t.f(…)` before anything else looks at the call.
    ///
    /// The interpreter notes `f` at the site, so the call is inlined like any other. A failed check
    /// runs the whole instruction again from the stack it began with.
    fn unwrap_function_call(&mut self, argc: u32) -> Option<u32> {
        let at = self.frame.stack.len() - argc as usize - 2;
        let named = self.named.get(&self.frame.stack[at]).copied();
        let (Native::FunctionCall, call) = self.known_native(argc, named, None)? else {
            return None;
        };
        let expected = self.constant(Value::object(call.raw()).bits());
        let same = self.add(
            Op::StrictEqual { content: false },
            vec![self.frame.stack[at], expected],
            Repr::Bool,
            Type::Bool,
        );
        self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
        self.frame.stack.remove(at);
        self.unwrapped = true;
        if argc == 0 {
            let undefined = self.constant(UNDEFINED);
            self.frame.stack.push(undefined);
            return Some(0);
        }
        Some(argc - 1)
    }

    /// `call` bound to a method, an uncurried method, made the call of that method.
    ///
    /// After [`Builder::unwrap_bound_call`], the call is of `call` with the method as `this`, and
    /// is unwrapped once more so the method is called with the first argument as its receiver.
    fn unwrap_uncurried(&mut self, argc: u32) -> Option<u32> {
        if self.rewritten != Some(self.engine.realm.function_call.raw()) {
            return None;
        }
        let at = self.frame.stack.len() - argc as usize - 2;
        let Op::Constant(bits) = self.graph.node(self.frame.stack[at + 1]).op else {
            return None;
        };
        let method = Value::from_bits(bits);
        if !method.is_object() || !self.engine.is_callable(method) {
            return None;
        }
        let argc = self.unwrap_function_call(argc)?;
        self.rewritten = Some(method.as_handle());
        Some(argc)
    }

    /// A bound function the site always called, made the call it stands for.
    ///
    /// The callee checked and replaced by its target, its bound `this` and arguments constants.
    /// Answers the arguments the call has now.
    fn unwrap_bound_call(&mut self, argc: u32) -> Option<u32> {
        use crate::function::FunctionKind;
        use crate::heap::object::{ObjectData, ObjectId};
        // A fresh `next` bound for each loop is never the one the site saw, the step is split.
        if self.failed(Failed::SHAPE) || self.fb.saw(self.at, Code::SAW_BOUND_NEXT) {
            return None;
        }
        let function = self.fb.only_callee(self.at)?;
        let (mut target, mut this, mut bound) =
            (ObjectId::from_raw(function), UNDEFINED, Vec::new());
        for _ in 0..4 {
            let ObjectData::Function { state, .. } = *self.engine.objects.try_get(target)?.data()
            else {
                break;
            };
            let FunctionKind::Bound {
                target: next,
                this: held,
                args,
            } = &self.engine.functions.get(state).kind
            else {
                break;
            };
            bound.splice(0..0, args.iter().map(|value| value.bits()));
            (target, this) = (*next, held.bits());
        }
        if target == ObjectId::from_raw(function) || bound.len() > 16 {
            return None;
        }
        let at = self.frame.stack.len() - argc as usize - 2;
        let expected = self.constant(Value::object(function).bits());
        let same = self.add(
            Op::StrictEqual { content: false },
            vec![self.frame.stack[at], expected],
            Repr::Bool,
            Type::Bool,
        );
        self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
        self.frame.stack[at] = self.constant(Value::object(target.raw()).bits());
        self.frame.stack[at + 1] = self.constant(this);
        let values: Vec<NodeId> = bound.iter().map(|&bits| self.constant(bits)).collect();
        self.frame.stack.splice(at + 2..at + 2, values);
        self.rewritten = Some(target.raw());
        Some(argc + bound.len() as u32)
    }

    /// Where an `apply` site's `f` is, and `f` where it is a constant, for a call made of it.
    ///
    /// `f.apply(t, list)` and `Reflect.apply(f, t, list)` where the site only ever called the realm's
    /// own, `f` a function or a value whose `typeof` the build can ask.
    fn apply_target(&self, written: u32) -> Option<(usize, usize, u32, Option<Value>)> {
        if self.failed(Failed::SHAPE) {
            return None;
        }
        let only = self.fb.only_callee(self.at)?;
        let realm = &self.engine.realm;
        let base = self.frame.stack.len() - written as usize - 2;
        // Where `f` is under the operands, and how many of them there are.
        let target_at = match (written, only) {
            (2, _) if only == realm.function_apply.raw() => base + 1,
            (3, _) if only == realm.reflect_apply.raw() => base + 2,
            _ => return None,
        };
        let function = match self.graph.node(self.frame.stack[target_at]).op {
            Op::Constant(bits) => Some(Value::from_bits(bits)),
            _ => None,
        };
        // A constant that is no function, and a `typeof` the build cannot ask, are the native's.
        if function
            .is_some_and(|function| !function.is_object() || !self.engine.is_callable(function))
            || function.is_none() && self.engine.type_of_names.is_none()
        {
            return None;
        }
        Some((base, target_at, only, function))
    }

    /// The checks that the site calls the `apply` it called, and calls a function with it.
    fn guard_apply(&mut self, base: usize, target_at: usize, only: u32, function: Option<Value>) {
        let target = self.frame.stack[target_at];
        let expected = self.constant(Value::object(only).bits());
        let same = self.add(
            Op::StrictEqual { content: false },
            vec![self.frame.stack[base], expected],
            Repr::Bool,
            Type::Bool,
        );
        self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
        if function.is_none() {
            let names = self
                .engine
                .type_of_names
                .expect("asked by `apply_target`")
                .map(crate::heap::arena::Id::raw);
            let kind = self.guarded(
                Op::TypeOfTag { names },
                vec![target],
                Repr::Tagged,
                Type::String,
            );
            let function_name = self.constant(Value::string(names[7]).bits());
            let is_function = self.add(
                Op::StrictEqual { content: false },
                vec![kind, function_name],
                Repr::Bool,
                Type::Bool,
            );
            self.guarded(Op::CheckTrue, vec![is_function], Repr::None, Type::Never);
        }
    }

    /// `f.apply(t, list)` and `Reflect.apply(f, t, list)` of a constant array, made a direct call.
    ///
    /// Each element read behind kind and length checks, a packed run of at most
    /// [`Builder::APPLIED_MOST`]. A fresh array's elements and a handed-on rest's arguments, in a
    /// callee written out, are the call's arguments as they are.
    fn unwrap_apply(&mut self, written: u32) -> Option<u32> {
        let (base, target_at, only, function) = self.apply_target(written)?;
        let (list, target) = (
            self.frame.stack[base + written as usize + 1],
            self.frame.stack[target_at],
        );
        let handed = if self.forwarded(list) {
            let from = self.uses.rest?.from as usize;
            let args = self.inline.as_ref()?.args.clone();
            Some(args.get(from..).map_or_default(<[NodeId]>::to_vec))
        } else {
            None
        };
        let constant = if handed.is_none() {
            self.constant_array(list)
        } else {
            None
        };
        let fresh = if handed.is_some() {
            handed
        } else if constant.is_none() {
            Some(self.fresh_list(list)?)
        } else {
            None
        };
        self.guard_apply(base, target_at, only, function);
        let values = match (fresh, constant) {
            (Some(values), _) => values,
            (None, Some((length, classes))) => self.constant_elements(list, length, classes),
            (None, None) => unreachable!("a list either fresh or constant"),
        };
        let length = values.len() as u32;
        let this = self.frame.stack[target_at + 1];
        self.frame.stack.truncate(base);
        self.frame.stack.extend([target, this]);
        self.frame.stack.extend(values);
        // The site's feedback names `apply`, which the call no longer makes
        // ([`Builder::sole_callee`]).
        match function {
            Some(function) => self.rewritten = Some(function.as_handle()),
            None => self.unwrapped = true,
        }
        Some(length)
    }

    /// The elements of an array literal nothing has seen since it was made.
    ///
    /// Only a literal made in the block being built, where everything after it was built after it.
    fn fresh_list(&mut self, list: NodeId) -> Option<Vec<NodeId>> {
        if !self.literals.contains(&list)
            || !self
                .current
                .is_some_and(|block| self.graph.at(block).nodes.contains(&list))
        {
            return None;
        }
        let (leading, appended) = self.listed(list)?;
        let seen = self.graph.nodes[list.0 as usize + 1..].iter().any(|node| {
            node.inputs.contains(&list)
                && !(matches!(node.op, Op::AppendLiteral)
                    && node.inputs[0] == list
                    && node.inputs[1] != list)
        });
        if seen {
            return None;
        }
        let mut values: Vec<NodeId> = leading
            .into_iter()
            .map(|bits| self.constant(bits))
            .collect();
        values.extend(appended);
        Some(values)
    }

    /// A constant array whose elements may become arguments, with its length and element classes.
    fn constant_array(&self, list: NodeId) -> Option<(u32, u8)> {
        use crate::heap::object::{ObjectData, ObjectId};
        let Op::Constant(bits) = self.graph.node(list).op else {
            return None;
        };
        let array = Value::from_bits(bits);
        if !array.is_object() {
            return None;
        }
        let held = self
            .engine
            .objects
            .get(ObjectId::from_raw(array.as_handle()));
        let ObjectData::Array { length } = *held.data() else {
            return None;
        };
        let plain = self
            .engine
            .shapes
            .array_root_of(self.engine.realm.array_prototype)?;
        let elements = held.elements_kind();
        if held.shape != plain
            || length > Self::APPLIED_MOST
            || held.dense_len() != length as usize
            || kind::classes(elements) & kind::HOLEY_CLASS != 0
        {
            return None;
        }
        Some((
            length,
            Self::readable(kind::classes(elements)) & !kind::HOLEY_CLASS,
        ))
    }

    /// The elements of a constant array, each behind checks of its kind and length.
    fn constant_elements(&mut self, list: NodeId, length: u32, classes: u8) -> Vec<NodeId> {
        self.guard_kind(list, classes);
        let now = self.guarded(Op::ArrayLength, vec![list], Repr::Int32, Type::Int32);
        let wanted = self.add(
            Op::Int32Constant(length as i32),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
        );
        let fits = self.add(Op::Int32Equal, vec![now, wanted], Repr::Bool, Type::Bool);
        self.guarded(Op::CheckTrue, vec![fits], Repr::None, Type::Never);
        let mut values = Vec::with_capacity(length as usize);
        if length > 0 {
            let (run, count) = self.run_of(list);
            let last = self.add(
                Op::Int32Constant(length as i32 - 1),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
            );
            self.check_bounds(last, count);
            for at in 0..length {
                let index = self.add(
                    Op::Int32Constant(at as i32),
                    Vec::new(),
                    Repr::Int32,
                    Type::Int32,
                );
                let doubles = classes & kind::DOUBLE_CLASS != 0;
                values.push(self.add(
                    Op::LoadElement { doubles },
                    vec![run, index],
                    Repr::Tagged,
                    Self::element_type(classes),
                ));
            }
        }
        values
    }

    /// `...list` of a constant array onto a literal, appended one element at a time.
    fn spread_constant(&mut self, array: NodeId, iterable: NodeId) -> bool {
        let Some(root) = self.literal_root(array) else {
            return false;
        };
        if self.effected || self.failed(Failed::SHAPE) || !self.appended.contains_key(&root) {
            return false;
        }
        let Some((length, classes)) = self.constant_array(iterable) else {
            return false;
        };
        if self.guard_array_iteration(iterable).is_none() {
            return false;
        }
        let values = self.constant_elements(iterable, length, classes);
        for &value in &values {
            self.add(
                Op::AppendLiteral,
                vec![array, value],
                Repr::None,
                Type::Never,
            );
            self.runs_moved();
            self.kinds_widened(Some(value));
        }
        if !values.is_empty() {
            self.effected = true;
        }
        if let Some(appended) = self.appended.get_mut(&root) {
            appended.extend(values);
        }
        true
    }

    /// `f(...iterable)`, the call with its one spread argument, made without the list it gathers.
    ///
    /// A short dense plain array is the arguments, anything else the engine iterates first.
    fn spread_call(&mut self, list: NodeId, iterable: NodeId) -> bool {
        use rockjumper_jit::opt::graph::ApplyKind;
        let next = self.at + 1;
        if self.effected
            || !self.last_micro
            || next >= self.block_end
            || self.fb.saw(self.at, Code::SAW_OTHER)
            || self.code.instrs.get(next as usize) != Some(&Instr::CallSpread)
            || !self
                .listed(list)
                .is_some_and(|(leading, appended)| leading.is_empty() && appended.is_empty())
        {
            return false;
        }
        let shape = self.spread_shape();
        if shape == 0 {
            return false;
        }
        self.pop();
        let this = self.pop();
        let callee = self.pop();
        let call = RuntimeCall::ApplyArray {
            shape,
            kind: ApplyKind::Spread,
        };
        let answer = self.effect(
            Op::Runtime(call),
            vec![callee, this, iterable],
            Repr::Tagged,
            Type::Any,
        );
        self.push(answer);
        self.answered = Some(next);
        true
    }

    /// `f(...list)` of a list whose every element is known, the call of `f` with them.
    ///
    /// Only hand-backs then build the list.
    fn spread_in_place(&mut self) -> Option<u32> {
        let (leading, appended) = self.listed(*self.frame.stack.last()?)?;
        let mut arguments: Vec<NodeId> = leading
            .into_iter()
            .map(|bits| self.constant(bits))
            .collect();
        arguments.extend(appended);
        self.frame.stack.pop();
        self.frame.stack.extend(&arguments);
        Some(arguments.len() as u32)
    }

    /// The elements of a fully known list, its constants and then its appends.
    ///
    /// None for a list with a hole, `[, a]`, whose place the prototypes answer for and which is
    /// no value a call may be handed.
    fn listed(&self, list: NodeId) -> Option<(Vec<u64>, Vec<NodeId>)> {
        let root = self.literal_root(list)?;
        let appended = self.appended.get(&root)?;
        let leading: Vec<u64> = match &self.graph.node(root).op {
            Op::NewArray { values, .. } => values.to_vec(),
            Op::Runtime(RuntimeCall::MakeArray { .. }) => Vec::new(),
            _ => return None,
        };
        let hole = |value: &NodeId| self.graph.node(*value).op == Op::Constant(EMPTY_BITS);
        if leading.len() + appended.len() > Self::APPLIED_MOST as usize
            || leading.contains(&EMPTY_BITS)
            || appended.iter().any(hole)
        {
            return None;
        }
        Some((leading, appended.clone()))
    }

    /// The most elements [`Builder::unwrap_apply`] makes arguments of.
    const APPLIED_MOST: u32 = 32;

    /// The one function the call being built has called, `f` for an unwrapped `f.call`.
    fn sole_callee(&self) -> Option<u32> {
        if self.rewritten.is_some() {
            return self.rewritten;
        }
        // A site that only ever called `call` says nothing of the `f` it calls.
        if let Some(only) = self.fb.only_callee(self.at) {
            let realm = &self.engine.realm;
            let unwrapping = [
                realm.function_call.raw(),
                realm.function_apply.raw(),
                realm.reflect_apply.raw(),
            ];
            return (!self.unwrapped || !unwrapping.contains(&only)).then_some(only);
        }
        if !self.unwrapped || !self.fb.callees_complete(self.at) {
            return None;
        }
        let call = self.engine.realm.function_call.raw();
        match *self.fb.callees_at(self.at).as_slice() {
            [a, b] if (a == call) != (b == call) => Some(if a == call { b } else { a }),
            _ => None,
        }
    }

    /// A built-in the site always called that compiled code does itself.
    ///
    /// `f.call(t, …)` and the `Math` functions, the callee checked on the way.
    fn known_native(
        &self,
        argc: u32,
        callee_named: Option<PropertyKey>,
        first: Option<NodeId>,
    ) -> Option<(Native, crate::heap::object::ObjectId)> {
        use crate::function::Arithmetic as I;
        // The callee was not the built-in once, a method of the program's that happens to be named
        // `call`, or the site's callee varies.
        if self.failed(Failed::SHAPE) {
            return None;
        }
        // `f.call(t, …)`, the interpreter unwraps it before it notes a callee, so the site's
        // feedback names `f`, and the callee read is the name `call`, which says what it is.
        if callee_named == Some(self.engine.realm.keys.call)
            && self.engine.realm.function_call.is_some()
        {
            return Some((Native::FunctionCall, self.engine.realm.function_call));
        }
        let callee = crate::heap::object::ObjectId::from_raw(self.sole_callee()?);
        if callee == self.engine.realm.function_call {
            return Some((Native::FunctionCall, callee));
        }
        // `o.hasOwnProperty(k)`, and `hasOwnProperty.call(o, k)`, which the site's feedback names
        // after the unwrapping.
        if callee == self.engine.realm.object_has_own_property && argc == 1 {
            return Some((Native::HasOwn, callee));
        }
        if callee == self.engine.realm.object_has_own && argc == 2 {
            return Some((Native::HasOwnOf, callee));
        }
        // `Object.prototype.toString.call(x)`, as programs ask whether `x` is an array.
        if callee == self.engine.realm.object_to_string && argc == 0 {
            return Some((Native::ObjectTag, callee));
        }
        if callee == self.engine.realm.reflect_get && (argc == 2 || argc == 3) {
            return Some((Native::ReflectGet, callee));
        }
        if callee == self.engine.realm.reflect_has && argc == 2 {
            return Some((Native::ReflectHas, callee));
        }
        if callee == self.engine.realm.object_constructor && argc == 1 {
            return Some((Native::ObjectOf, callee));
        }
        if callee == self.engine.realm.string_char_at && argc == 1 && !self.failed(Failed::INT32) {
            return Some((Native::CharAt, callee));
        }
        // `s.toString()` and `s.valueOf()` of a string are the string.
        if (callee == self.engine.realm.string_to_string
            || callee == self.engine.realm.string_value_of)
            && argc == 0
        {
            return Some((Native::StringItself, callee));
        }
        if callee == self.engine.realm.string_char_code_at
            && argc == 1
            && !self.failed(Failed::INT32)
        {
            return Some((Native::CharCodeAt, callee));
        }
        if callee == self.engine.realm.string_code_point_at
            && argc == 1
            && !self.failed(Failed::INT32)
        {
            return Some((Native::CodePointAt, callee));
        }
        // Not where its argument was no number, the truncation would leave for every string of
        // digits.
        if callee == self.engine.realm.string_from_char_code
            && argc == 1
            && !self.failed(Failed::NUMBER)
        {
            return Some((Native::FromCharCode, callee));
        }
        // A string's search for a string from its start, and its piece between integer bounds.
        let realm = &self.engine.realm;
        if argc == 1 {
            let searches = [
                realm.string_starts_with,
                realm.string_ends_with,
                realm.string_includes_fn,
                realm.string_index_of_fn,
            ];
            if let Some(which) = searches.iter().position(|&method| method == callee) {
                return Some((Native::StringSearch(which as u8), callee));
            }
        }
        // And from a position, bet to be an integer.
        if argc == 2 && !self.failed(Failed::INT32) {
            let searches = [
                (realm.string_starts_with, 0),
                (realm.string_includes_fn, 2),
                (realm.string_index_of_fn, 3),
            ];
            if let Some(&(_, which)) = searches.iter().find(|&&(method, _)| method == callee) {
                return Some((Native::StringSearchFrom(which), callee));
            }
        }
        // `a.localeCompare(b)` with no locales and no options, the default collation's answer.
        if argc == 1 && callee == realm.string_locale_compare {
            return Some((Native::StringSearch(4), callee));
        }
        // `s.split(t)` of a separator that is a string by its type, mostly a literal, and no bet on
        // it, a regular expression held in a variable reaches the same sites.
        if argc == 1
            && callee == realm.string_split
            && first.is_some_and(|value| self.graph.node(value).ty == Type::String)
        {
            return Some((Native::StringSplit, callee));
        }
        if argc == 1 && callee == realm.string_split {
            return Some((Native::StringSplitBy, callee));
        }
        if argc == 1 && callee == realm.array_index_of {
            return Some((Native::ArrayIndexOf, callee));
        }
        if argc == 1 && callee == realm.array_includes {
            return Some((Native::ArrayIncludes, callee));
        }
        if argc == 1 && callee == realm.array_at {
            return Some((Native::ArrayAt, callee));
        }
        if argc <= 1 && callee == realm.array_join {
            return Some((Native::ArrayJoin, callee));
        }
        if argc == 1 && callee == realm.object_keys {
            return Some((Native::ObjectKeys, callee));
        }
        if argc == 0
            && (callee == realm.string_to_lower_case || callee == realm.string_to_upper_case)
        {
            return Some((
                Native::ChangeCase {
                    upper: callee == realm.string_to_upper_case,
                },
                callee,
            ));
        }
        if (1..=2).contains(&argc) && !self.failed(Failed::INT32) && callee == realm.string_substr {
            return Some((Native::StringSubstr, callee));
        }
        if (1..=2).contains(&argc)
            && !self.failed(Failed::INT32)
            && (callee == realm.string_slice || callee == realm.string_substring)
        {
            return Some((
                Native::StringSlice {
                    substring: callee == realm.string_substring,
                },
                callee,
            ));
        }
        // `push` of up to eight values, which is `points.push(x, y, z)` as much as `push(x)`.
        if callee == self.engine.realm.array_push
            && (1..=8).contains(&argc)
            && let Some(shape) = self
                .engine
                .shapes
                .array_root_of(self.engine.realm.array_prototype)
        {
            return Some((Native::ArrayPush(shape.raw()), callee));
        }
        if callee == self.engine.realm.array_pop
            && argc == 0
            && let Some(shape) = self
                .engine
                .shapes
                .array_root_of(self.engine.realm.array_prototype)
        {
            return Some((Native::ArrayPop(shape.raw()), callee));
        }
        // `d.getHours()`, `d.getTime()`, the date checked and its time read here, or its field by a
        // leaf of the engine.
        if argc == 0
            && let Some(&(_, which, local)) = self
                .engine
                .realm
                .date_readers
                .iter()
                .find(|&&(reader, _, _)| reader == callee)
        {
            return Some((Native::DateRead(which, local), callee));
        }
        // `String(n)` of a number or a string, or `ToString` of a value checked to be no symbol.
        if argc == 1
            && callee == self.engine.realm.string_constructor
            && first.is_some_and(|value| {
                matches!(
                    self.graph.node(value).ty,
                    Type::Int32 | Type::Number | Type::String
                ) || (!self.effected && !self.failed(Failed::SHAPE))
            })
        {
            return Some((Native::StringOf, callee));
        }
        // `Boolean(x)`, which is `!!x`, and `Number(n)` of a number, which is `n`.
        if argc == 1 && callee == self.engine.realm.boolean_constructor {
            return Some((Native::BooleanOf, callee));
        }
        // `Number(x)`, of a number itself, of anything else with no native's frame.
        if argc == 1 && callee == self.engine.realm.number_constructor && first.is_some() {
            return Some((Native::NumberOf, callee));
        }
        if callee == self.engine.realm.array_shift
            && argc == 0
            && let Some(shape) = self
                .engine
                .shapes
                .array_root_of(self.engine.realm.array_prototype)
        {
            return Some((Native::ArrayShift(shape.raw()), callee));
        }
        // `a.slice()` and `a.slice(0)`, the copy made in place (`Op::CloneArray`). A site that met
        // another kind of receiver asks the native.
        let zero = |value: NodeId| match self.graph.node(value).op {
            Op::Int32Constant(0) => true,
            Op::Constant(bits) => Value::from_bits(bits).as_int() == Some(0),
            _ => false,
        };
        if callee == self.engine.realm.array_slice
            && (argc == 0 || (argc == 1 && first.is_some_and(zero)))
            && !self.failed(Failed::SHAPE)
            && let Some(shape) = self
                .engine
                .shapes
                .array_root_of(self.engine.realm.array_prototype)
        {
            return Some((Native::ArraySlice(shape.raw()), callee));
        }
        // `a.slice(0, end)`, as a parser cuts its stacks, the end bet to be an integer.
        if callee == self.engine.realm.array_slice
            && argc == 2
            && first.is_some_and(zero)
            && !self.failed(Failed::SHAPE)
            && !self.failed(Failed::INT32)
            && let Some(shape) = self
                .engine
                .shapes
                .array_root_of(self.engine.realm.array_prototype)
        {
            return Some((Native::ArraySlicePrefix(shape.raw()), callee));
        }
        // An array iterator made and stepped by the program's own calls, as a `for…of` does.
        if argc == 0
            && callee == self.engine.realm.array_values
            && !self.effected
            && !self.failed(Failed::SHAPE)
            && self.array_iterator_layout().is_some()
            && let Some(shape) = self
                .engine
                .shapes
                .array_root_of(self.engine.realm.array_prototype)
        {
            return Some((Native::ArrayValues(shape.raw()), callee));
        }
        if argc == 0 && callee == self.engine.realm.array_iterator_next && self.array_next_fits() {
            return Some((Native::ArrayIteratorNext, callee));
        }
        if callee == self.engine.realm.array_constructor {
            if let Some(shape) = self.array_of_length(argc) {
                return Some((Native::ArrayOfLength(shape), callee));
            }
            if let Some(shape) = self.array_of_elements(argc) {
                return Some((Native::ArrayOf(shape), callee));
            }
        }
        // A collection's own lookup and write, of as many arguments as the method takes, the
        // receiver checked to be a collection of the kind on the way.
        let realm = &self.engine.realm;
        let table = match argc {
            1 if callee == realm.map_get => {
                Some(Native::TableGet(rockjumper_jit::layout::TABLE_MAP))
            }
            1 if callee == realm.map_has => {
                Some(Native::TableHas(rockjumper_jit::layout::TABLE_MAP))
            }
            1 if callee == realm.set_has => {
                Some(Native::TableHas(rockjumper_jit::layout::TABLE_SET))
            }
            1 if callee == realm.map_delete => {
                Some(Native::TableDelete(rockjumper_jit::layout::TABLE_MAP))
            }
            1 if callee == realm.set_delete => {
                Some(Native::TableDelete(rockjumper_jit::layout::TABLE_SET))
            }
            // A weak one's the same table, a key that cannot be held weakly is in none, as the
            // built-ins answer it.
            1 if callee == realm.weak_map_get => {
                Some(Native::TableGet(rockjumper_jit::layout::TABLE_WEAK_MAP))
            }
            1 if callee == realm.weak_map_has => {
                Some(Native::TableHas(rockjumper_jit::layout::TABLE_WEAK_MAP))
            }
            1 if callee == realm.weak_set_has => {
                Some(Native::TableHas(rockjumper_jit::layout::TABLE_WEAK_SET))
            }
            1 if callee == realm.weak_set_add => {
                Some(Native::TableSet(rockjumper_jit::layout::TABLE_WEAK_SET))
            }
            1 if callee == realm.set_add => {
                Some(Native::TableSet(rockjumper_jit::layout::TABLE_SET))
            }
            2 if callee == realm.map_set => {
                Some(Native::TableSet(rockjumper_jit::layout::TABLE_MAP))
            }
            2 if callee == realm.weak_map_set => {
                Some(Native::TableSet(rockjumper_jit::layout::TABLE_WEAK_MAP))
            }
            _ => None,
        };
        let iterators = [
            (realm.map_keys, false, IterKind::Key),
            (realm.map_values, false, IterKind::Value),
            (realm.map_entries, false, IterKind::Entry),
            (realm.set_values, true, IterKind::Value),
            (realm.set_entries, true, IterKind::Entry),
        ];
        let table = table.or_else(|| {
            let &(_, set, kind) = iterators
                .iter()
                .find(|&&(method, ..)| argc == 0 && method.is_some() && method == callee)?;
            Some(Native::TableIterator {
                set,
                kind,
                layout: self.iterator_layout(set)?,
            })
        });
        if let Some(native) = table {
            return Some((native, callee));
        }
        // A pattern's search of one argument, the method's whole work, called as a stub.
        if argc == 1
            && (callee == realm.regexp_prototype_functions[9] || callee == realm.regexp_test)
        {
            return Some((
                Native::RegExp {
                    test: callee == realm.regexp_test,
                },
                callee,
            ));
        }
        if argc == 1 && callee == realm.string_match {
            return Some((Native::StringMatch, callee));
        }
        if argc == 2 && callee == realm.string_replace {
            return Some((Native::StringReplace, callee));
        }
        // The promise built-ins reduced, `then`, `catch` and `resolve`.
        if argc <= 2 && callee == realm.promise_then {
            return Some((Native::PromiseThen, callee));
        }
        if argc == 1 && callee == realm.promise_catch {
            return Some((Native::PromiseCatch, callee));
        }
        if argc == 1 && callee == realm.promise_resolve {
            return Some((Native::PromiseResolve, callee));
        }
        // A `DataView`'s read of at least an offset, and its write of an offset and a value.
        if let Some(at) = realm
            .data_view_get
            .iter()
            .position(|&getter| getter == callee)
            && argc >= 1
            && !self.failed(Failed::INT32)
            && !self.failed(Failed::BOUNDS)
        {
            return Some((Native::ViewGet(VIEW_KINDS[at]), callee));
        }
        if let Some(at) = realm
            .data_view_set
            .iter()
            .position(|&setter| setter == callee)
            && argc >= 2
            && !self.failed(Failed::INT32)
            && !self.failed(Failed::BOUNDS)
            && !self.failed(Failed::NUMBER)
        {
            return Some((Native::ViewSet(VIEW_KINDS[at]), callee));
        }
        if callee == self.engine.realm.generator_next
            && argc <= 1
            && let shape = self.engine.realm.iter_result_shape
            && shape.is_some()
            && self.engine.shapes.get(shape).slot_count
                <= u32::from(self.engine.shapes.get(shape).capacity.slots())
        {
            return Some((Native::GeneratorNext(shape.raw()), callee));
        }
        let crate::heap::object::ObjectData::Function { state, .. } =
            *self.engine.objects.try_get(callee)?.data()
        else {
            return None;
        };
        let arithmetic = self.engine.functions.get(state).arithmetic?;
        // Two that bet on nothing, whatever the site has lost.
        if arithmetic.kind == I::OBJECT_IS {
            return Some((Native::ObjectIs, callee));
        }
        // A data tag's check bets nothing either, any value answers.
        if arithmetic.kind & !0xff == I::TYPE_TEST && argc >= 1 {
            return Some((Native::TypeTest((arithmetic.kind & 0xff) as u8), callee));
        }
        if arithmetic.kind == I::NUMBER_IS_NAN && argc == 1 {
            return Some((Native::NumberTest(arithmetic.kind), callee));
        }
        // `Number.isFinite` converts nothing, what is no number is not finite, so it is told apart
        // as it runs with nothing bet (`call_native`).
        if arithmetic.kind == I::NUMBER_IS_FINITE && argc == 1 {
            return Some((Native::NumberTest(arithmetic.kind), callee));
        }
        if self.failed(Failed::NUMBER) {
            return None;
        }
        if arithmetic.kind == I::IS_ARRAY && argc == 1 {
            return Some((Native::IsArray, callee));
        }
        if arithmetic.kind == I::IS_INTEGER {
            return Some((Native::IsInteger, callee));
        }
        // asm.js multiplies through its own alias of it, `var imul = stdlib.Math.imul`.
        if arithmetic.kind == I::IMUL && argc == 2 {
            return Some((Native::Imul, callee));
        }
        // `parseInt(x)` of an integer is the integer, its decimal text read back with no radix to
        // change it, and of a short digit string the number it spells. The radix may be a constant
        // ten ([`Builder::radix_ten`]).
        if arithmetic.kind == I::PARSE_INT && (1..=2).contains(&argc) {
            return Some((Native::ParseInt, callee));
        }
        // Only of a value the graph knows to be a number, `isNaN` and `isFinite` meet `null` and
        // strings too often for a bet.
        if matches!(
            arithmetic.kind,
            I::IS_NAN | I::IS_FINITE | I::NUMBER_IS_FINITE
        ) && argc == 1
            && first.is_some_and(|argument| {
                matches!(self.graph.node(argument).ty, Type::Int32 | Type::Number)
            })
        {
            return Some((Native::NumberTest(arithmetic.kind), callee));
        }
        // Of anything else with no bet, the test where the value is a number and the built-in where
        // it is not (`call_native`).
        if matches!(arithmetic.kind, I::IS_NAN | I::IS_FINITE)
            && argc == 1
            && self.direct_native().is_some()
        {
            return Some((Native::NumberTest(arithmetic.kind), callee));
        }
        let op = match (arithmetic.kind, argc) {
            (I::SQRT, 1) => Op::Float64Sqrt,
            (I::ABS, 1) => Op::Float64Abs,
            (I::FLOOR, 1) => Op::Float64Floor,
            (I::CEIL, 1) => Op::Float64Ceil,
            (I::TRUNC, 1) => Op::Float64Trunc,
            // Of any count from two, a chain of the pairwise one.
            (I::MIN, 2..=8) => Op::Float64Min,
            (I::MAX, 2..=8) => Op::Float64Max,
            (I::POW, 2) => Op::Float64Call {
                function: crate::vm::js_pow as *const () as usize as u64,
            },
            (I::HYPOT, 2) => Op::Float64Call {
                function: crate::builtins::math::hypot2 as *const () as usize as u64,
            },
            (I::UNARY, 1) => Op::Float64Call {
                function: arithmetic.unary? as *const () as usize as u64,
            },
            (I::RANDOM, 0) => Op::Float64EngineCall {
                function: crate::builtins::math::drawn as *const () as usize as u64,
            },
            _ => return None,
        };
        Some((Native::Math(op), callee))
    }

    /// A host function the site always called, entered by its fast path.
    ///
    /// It answers only a number, a boolean or nothing, so it needs no frame
    /// ([`FastCall`]).
    ///
    /// [`FastCall`]: crate::host::FastCall
    fn fast_host_call(&mut self, inputs: &[NodeId], argc: u32) -> Option<NodeId> {
        if self.effected
            || self.failed(Failed::SHAPE)
            || self.failed(Failed::INT32)
            || self.failed(Failed::NUMBER)
        {
            return None;
        }
        let callee = crate::heap::object::ObjectId::from_raw(self.sole_callee()?);
        let fast = self.engine.fast_host_of(callee)?;
        // A getter that answers a field is read where its receiver's layout is known, at a getter
        // site, and called as a function the receiver is anything.
        if fast.call.arguments().len() != argc as usize || fast.call.reads_field().is_some() {
            return None;
        }
        let brand = self.fast_brand(fast)?;
        let expected = self.constant(Value::object(callee.raw()).bits());
        let same = self.add(
            Op::StrictEqual { content: false },
            vec![inputs[0], expected],
            Repr::Bool,
            Type::Bool,
        );
        self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
        Some(self.fast_call(fast, callee, brand, inputs[1], &inputs[2..]))
    }

    /// An exported WebAssembly function the site always called, entered directly.
    fn direct_wasm(&mut self, inputs: &[NodeId], argc: u32) -> Option<NodeId> {
        use crate::wasm::types::ValType;
        if !cfg!(any(target_arch = "aarch64", target_arch = "x86_64"))
            || self.effected
            || self.failed(Failed::SHAPE)
            || self.failed(Failed::INT32)
            || self.failed(Failed::NUMBER)
        {
            return None;
        }
        let (callee, direct) = match self.sole_callee() {
            Some(only) => {
                let callee = crate::heap::object::ObjectId::from_raw(only);
                (callee, self.engine.wasm_direct(callee)?)
            }
            // The export a lazily bound wrapper rebinds to is bet on, as emscripten's `Module._f`.
            None if self.fb.callees_complete(self.at) => {
                let mut exports = self
                    .fb
                    .callees_at(self.at)
                    .into_iter()
                    .filter_map(|function| {
                        let callee = crate::heap::object::ObjectId::from_raw(function);
                        self.engine
                            .wasm_direct(callee)
                            .map(|direct| (callee, direct))
                    });
                let found = exports.next()?;
                if exports.next().is_some() {
                    return None;
                }
                found
            }
            None => return None,
        };
        if (argc as usize) < direct.params.len() {
            return None;
        }
        self.same_callee(inputs[0], callee.raw());
        let mut operands = Vec::with_capacity(direct.params.len());
        let mut kinds = Vec::with_capacity(direct.params.len());
        for (&kind, &value) in direct.params.iter().zip(&inputs[2..]) {
            if kind == ValType::F64 {
                operands.push(self.to_float64(value));
                kinds.push(FastKind::Float64);
            } else {
                operands.push(self.to_int32(value));
                kinds.push(FastKind::Int32);
            }
        }
        let (repr, ty) = match direct.result {
            Some(ValType::I32) => (Repr::Int32, Type::Int32),
            Some(_) => (Repr::Float64, Type::Number),
            None => (Repr::None, Type::Never),
        };
        let call = Op::CallWasm {
            context: direct.context,
            entry: direct.entry,
            running: direct.running,
            kinds: rockjumper_jit::opt::graph::pack_fast_kinds(&kinds),
        };
        let answer = self.effect(call, operands, repr, ty);
        Some(match direct.result {
            Some(ValType::I32) => self.tag_int32(answer),
            Some(_) => self.tag_float64(answer),
            None => self.constant(UNDEFINED),
        })
    }

    /// A host getter entered by its fast path, the holder's getter checked.
    ///
    /// A getter that answers a field of its receiver is read from the field, not called.
    fn fast_host_getter(
        &mut self,
        line: crate::bytecode::Cache,
        getter: NodeId,
        object: NodeId,
    ) -> Option<NodeId> {
        if self.effected {
            return None;
        }
        let held = self
            .engine
            .slot(self.engine.objects.try_get(line.holder)?, line.slot);
        let function = held.as_object()?;
        let fast = self.engine.fast_host_of(function)?;
        if !fast.call.arguments().is_empty() {
            return None;
        }
        let read = match fast.call.reads_field() {
            Some(field) => {
                let key = self
                    .engine
                    .host_classes
                    .field_key(fast.receiver?, field as usize)?;
                Some(self.engine.shapes.lookup(line.next, key)?.slot)
            }
            None => None,
        };
        let brand = self.fast_brand(fast)?;
        let expected = self.constant(held.bits());
        let same = self.guarded(
            Op::ReferenceEqual,
            vec![getter, expected],
            Repr::Bool,
            Type::Bool,
        );
        self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
        Some(match read {
            Some(slot) => self.load_slot(Some(object), line.next.raw(), slot),
            None => self.fast_call(fast, function, brand, object, &[]),
        })
    }

    /// A host accessor described by a spec, entered directly ([`Op::CallSpec`]).
    fn spec_host_accessor(
        &mut self,
        holder: crate::heap::object::ObjectId,
        slot: u32,
        accessor: NodeId,
        object: NodeId,
        value: Option<NodeId>,
    ) -> Option<NodeId> {
        if self.effected {
            return None;
        }
        let held = self.engine.slot(self.engine.objects.try_get(holder)?, slot);
        let function = held.as_object()?;
        let (spec, receiver) = self.engine.spec_of(function)?;
        let brand = match receiver {
            None => None,
            Some(held) if held.depth < rockjumper_jit::layout::HOST_DISPLAY_DEPTH => {
                Some((held.class.raw(), held.depth))
            }
            // Checked against the records, which only the trampoline does.
            Some(_) => return None,
        };
        let (_, realm) = self.native_of(function)?;
        let expected = self.constant(held.bits());
        let same = self.guarded(
            Op::ReferenceEqual,
            vec![accessor, expected],
            Repr::Bool,
            Type::Bool,
        );
        self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
        let mut operands = Vec::with_capacity(3);
        if let Some((brand, depth)) = brand {
            let checked = self.is_object(object);
            operands.push(self.guarded(
                Op::HostWord {
                    brand,
                    depth,
                    object: checked,
                },
                vec![object],
                Repr::Address,
                Type::Any,
            ));
        }
        operands.push(object);
        operands.extend(value);
        let call = Op::CallSpec {
            spec: std::ptr::from_ref(spec) as usize as u64,
            function: function.raw(),
            realm,
            argc: u32::from(value.is_some()),
            receiver: brand.is_some(),
        };
        Some(self.effect(call, operands, Repr::Tagged, Type::Any))
    }

    /// A call of the realm's own typed array `length` or `byteLength` getter, read from the window.
    ///
    /// As node's primordials make them, `TypedArrayPrototypeGetByteLength(view)` unwrapped to the
    /// getter called on the view. The receiver is checked to be a view, of the kind a known window
    /// names, else bet to be a byte view as a `Buffer` is. A site whose bet failed once calls it.
    fn view_getter_call(&mut self) -> Option<NodeId> {
        let at = self.frame.stack.len().checked_sub(2)?;
        let Op::Constant(bits) = self.graph.node(self.frame.stack[at]).op else {
            return None;
        };
        let callee = Value::from_bits(bits);
        if !callee.is_object() || self.failed(Failed::SHAPE) {
            return None;
        }
        // `byteOffset` and `buffer` are the engine's answers without the getter's call, which
        // checks the receiver as the getter does.
        if let Some((_, call, answered)) = self.view_getter_named(callee.as_handle()) {
            let object = self.frame.stack[at + 1];
            self.frame.stack.truncate(at);
            return Some(self.effect(Op::Runtime(call), vec![object], Repr::Tagged, answered));
        }
        let realm = &self.engine.realm;
        let bytes = callee.as_handle() == realm.typed_array_byte_length.raw();
        if !bytes && callee.as_handle() != realm.typed_array_length.raw() {
            return None;
        }
        let object = self.frame.stack[at + 1];
        // A guess only, the window's check below decides, so a constant view's kind is peeked at
        // without depending on its window.
        let kind = bytes.then(|| {
            self.constant_view(object)
                .and_then(|(_, [_, packed], _)| {
                    crate::heap::table::ElementKind::all()
                        .get(usize::from((packed >> 32) as u8))
                        .copied()
                })
                .filter(|kind| !kind.is_big() && *kind != crate::heap::table::ElementKind::Raw)
                .unwrap_or(crate::heap::table::ElementKind::Uint8)
        });
        self.frame.stack.truncate(at);
        self.guard_object(object);
        let window = self.add(Op::ViewWindow, vec![object], Repr::Address, Type::Any);
        self.guarded(
            Op::CheckTypedView {
                kind: kind.map(|kind| kind as u8),
                write: false,
            },
            vec![object, window],
            Repr::None,
            Type::Never,
        );
        let count = self.add(
            Op::ViewLength,
            vec![object, window],
            Repr::Int32,
            Type::Int32,
        );
        let width = kind.map_or(1, crate::heap::table::ElementKind::width);
        let answer = if width == 1 {
            count
        } else {
            let width = self.add(
                Op::Int32Constant(width as i32),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
            );
            self.guarded(Op::Int32Mul, vec![count, width], Repr::Int32, Type::Int32)
        };
        Some(self.tag_int32(answer))
    }

    /// The realm's typed array `byteOffset` or `buffer` getter a line learned, the call that
    /// answers in its place and what it answers.
    fn view_getter_of(
        &self,
        line: crate::bytecode::Cache,
    ) -> Option<(crate::heap::object::ObjectId, RuntimeCall, Type)> {
        let holder = self.engine.objects.try_get(line.holder)?;
        self.view_getter_named(self.engine.slot(holder, line.slot).as_handle())
    }

    /// The same for the getter with this handle, if it is one of the two.
    fn view_getter_named(
        &self,
        handle: u32,
    ) -> Option<(crate::heap::object::ObjectId, RuntimeCall, Type)> {
        let realm = &self.engine.realm;
        if realm.typed_array_byte_offset.is_some() && handle == realm.typed_array_byte_offset.raw()
        {
            return Some((
                realm.typed_array_byte_offset,
                RuntimeCall::ViewByteOffset,
                Type::Number,
            ));
        }
        if realm.typed_array_buffer.is_some() && handle == realm.typed_array_buffer.raw() {
            return Some((
                realm.typed_array_buffer,
                RuntimeCall::ViewBuffer,
                Type::Object,
            ));
        }
        None
    }

    /// The element kind of the realm's typed array prototype nearest up a layout's chain.
    ///
    /// What a typed array of that layout is, unless a program moved one under another's
    /// prototype, which compiled code checks for at the window.
    fn typed_kind_of_layout(
        &self,
        shape: crate::heap::shape::ShapeId,
    ) -> Option<crate::heap::table::ElementKind> {
        let prototypes = self.engine.realm.typed_array_prototypes;
        let mut proto = self.engine.shapes.get(shape).proto;
        for _ in 0..8 {
            if proto.is_none() {
                return None;
            }
            if let Some(at) = prototypes.iter().position(|&known| known == proto) {
                // The realm's prototypes are indexed by kind, in `ElementKind::all`'s order.
                let kind = *crate::heap::table::ElementKind::all().get(at)?;
                // A big kind's window is never read by compiled code, nor is a `DataView`'s.
                return (!kind.is_big() && kind != crate::heap::table::ElementKind::Raw)
                    .then_some(kind);
            }
            proto = self
                .engine
                .shapes
                .get(self.engine.objects.try_get(proto)?.shape)
                .proto;
        }
        None
    }

    /// A host setter entered by its fast path, its answer dropped.
    fn fast_host_setter(
        &mut self,
        line: crate::bytecode::Cache,
        setter: NodeId,
        object: NodeId,
        value: NodeId,
    ) -> bool {
        if self.effected || self.failed(Failed::INT32) || self.failed(Failed::NUMBER) {
            return false;
        }
        let Some(held) = self
            .engine
            .objects
            .try_get(line.holder)
            .map(|holder| self.engine.slot(holder, line.slot + 1))
        else {
            return false;
        };
        let Some((function, fast)) = held
            .as_object()
            .and_then(|function| Some((function, self.engine.fast_host_of(function)?)))
        else {
            return false;
        };
        if fast.call.arguments().len() != 1 {
            return false;
        }
        let Some(brand) = self.fast_brand(fast) else {
            return false;
        };
        let expected = self.constant(held.bits());
        let same = self.guarded(
            Op::ReferenceEqual,
            vec![setter, expected],
            Repr::Bool,
            Type::Bool,
        );
        self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
        self.fast_call(fast, function, brand, object, &[value]);
        true
    }

    /// The brand a fast path checks its receiver against, and its depth.
    fn fast_brand(&self, fast: crate::host::native::Fast) -> Option<Option<(u32, u32)>> {
        // An object argument is checked as the receiver is, so its class must be one too.
        for class in fast.objects.into_iter().filter(|&class| class.raw() != 0) {
            self.class_brand(class)?;
        }
        let Some(class) = fast.receiver else {
            return Some(None);
        };
        self.class_brand(class).map(Some)
    }

    /// A host class and its depth, where compiled code's display reaches it.
    fn class_brand(&self, class: crate::host::HostClass) -> Option<(u32, u32)> {
        let depth = u32::try_from(self.engine.host_classes.depth(class)).ok()?;
        (depth < rockjumper_jit::layout::HOST_DISPLAY_DEPTH).then_some((class.raw(), depth))
    }

    /// The fast path's call, its receiver checked and arguments converted as the path takes them.
    fn fast_call(
        &mut self,
        fast: crate::host::native::Fast,
        function: crate::heap::object::ObjectId,
        brand: Option<(u32, u32)>,
        receiver: NodeId,
        arguments: &[NodeId],
    ) -> NodeId {
        use crate::host::FastType;
        // The receiver's word where the path names a class. A function of none is not given one,
        // and whatever it was called on is not looked at.
        let mut operands = Vec::with_capacity(arguments.len() + 1);
        if let Some((brand, depth)) = brand {
            let object = self.is_object(receiver);
            operands.push(self.guarded(
                Op::HostWord {
                    brand,
                    depth,
                    object,
                },
                vec![receiver],
                Repr::Address,
                Type::Any,
            ));
        }
        let mut kinds = Vec::with_capacity(arguments.len());
        let mut objects = fast.objects.into_iter();
        for (&value, &taken) in arguments.iter().zip(fast.call.arguments()) {
            // A string or a byte view is handed where its units are and how many, two words the
            // host's `FastText` or `FastBytes` is laid out as.
            let (operand, kind) = match taken {
                FastType::Int32 => (self.to_int32(value), FastKind::Int32),
                FastType::Float64 => (self.to_float64(value), FastKind::Float64),
                FastType::Text => {
                    self.guard_string(value);
                    let string = vec![value];
                    let units = self.add(Op::StringUnits, string.clone(), Repr::Address, Type::Any);
                    operands.push(units);
                    kinds.push(FastKind::Word);
                    let count = self.add(Op::StringUnitCount, string, Repr::Int32, Type::Int32);
                    (count, FastKind::Int32)
                }
                // A view written is checked not to be over an immutable buffer as well.
                FastType::Bytes | FastType::BytesMut => {
                    self.guard_object(value);
                    let window = self.add(Op::ViewWindow, vec![value], Repr::Address, Type::Any);
                    let view = vec![value, window];
                    let check = Op::CheckTypedView {
                        kind: Some(crate::heap::table::ElementKind::Uint8 as u8),
                        write: taken == FastType::BytesMut,
                    };
                    self.guarded(check, view.clone(), Repr::None, Type::Never);
                    let base = self.add(Op::ViewBase, view.clone(), Repr::Address, Type::Any);
                    operands.push(base);
                    kinds.push(FastKind::Word);
                    let length = self.add(Op::ViewLength, view, Repr::Int32, Type::Int32);
                    (length, FastKind::Int32)
                }
                // Its word, the class checked as a receiver's is, which `fast_brand` let through.
                FastType::Object => {
                    let class = objects.next().unwrap_or_default();
                    let (brand, depth) =
                        self.class_brand(class).unwrap_or_else(|| (class.raw(), 0));
                    let object = self.is_object(value);
                    let word = Op::HostWord {
                        brand,
                        depth,
                        object,
                    };
                    let held = self.guarded(word, vec![value], Repr::Address, Type::Any);
                    (held, FastKind::Word)
                }
                _ => (
                    self.add(Op::Truthy, vec![value], Repr::Bool, Type::Bool),
                    FastKind::Bool,
                ),
            };
            operands.push(operand);
            kinds.push(kind);
        }
        let (repr, ty) = match fast.call.result() {
            FastType::Int32 => (Repr::Int32, Type::Int32),
            FastType::Float64 => (Repr::Float64, Type::Number),
            FastType::Bool => (Repr::Bool, Type::Bool),
            FastType::Held => (Repr::Tagged, Type::Any),
            FastType::Void
            | FastType::Text
            | FastType::Bytes
            | FastType::BytesMut
            | FastType::Object => (Repr::None, Type::Never),
        };
        let refusable = fast.call.refuses();
        let call = Op::CallFast {
            function: fast.call.address() as u64,
            host: function.raw(),
            arguments: kinds.len() as u8,
            kinds: rockjumper_jit::opt::graph::pack_fast_kinds(&kinds),
            receiver: brand.is_some(),
            refusable,
        };
        // Not an effect, the call changes nothing the program holds.
        let answer = self.add(call, operands, repr, ty);
        if refusable {
            self.guarded(Op::CheckFastAccepted, Vec::new(), Repr::None, Type::Never);
        }
        self.effected = true;
        match fast.call.result() {
            FastType::Int32 => self.tag_int32(answer),
            FastType::Float64 => self.tag_float64(answer),
            FastType::Bool => self.tag_bool(answer),
            FastType::Held => answer,
            FastType::Void
            | FastType::Text
            | FastType::Bytes
            | FastType::BytesMut
            | FastType::Object => self.constant(UNDEFINED),
        }
    }

    /// Whether the call's answer is dropped at once by the next micro.
    fn answer_dropped(&self) -> bool {
        let micros = decode(self.code.instrs[self.at as usize]);
        match micros.get(self.micro_at + 1) {
            Some(later) => matches!(later, Micro::Pop(_)),
            None => self
                .code
                .instrs
                .get(self.at as usize + 1)
                .is_some_and(|&next| matches!(decode(next).first(), Some(Micro::Pop(_)))),
        }
    }

    /// A built-in the site always called, entered directly ([`Op::CallNative`]).
    fn direct_native(&self) -> Option<(u64, u32, u32)> {
        if self.effected || self.failed(Failed::SHAPE) {
            return None;
        }
        let callee = crate::heap::object::ObjectId::from_raw(self.sole_callee()?);
        let crate::heap::object::ObjectData::Function { state, .. } =
            *self.engine.objects.try_get(callee)?.data()
        else {
            return None;
        };
        let held = self.engine.functions.get(state);
        let crate::function::FunctionKind::Native { call, .. } = held.kind else {
            return None;
        };
        if held.constructor.is_class()
            || held
                .arithmetic
                .is_some_and(|held| held.kind == crate::function::Arithmetic::NUMBER)
        {
            return None;
        }
        Some((call as *const () as usize as u64, callee.raw(), held.realm))
    }

    /// A host function described by a spec, entered directly ([`DirectSpec`]).
    fn direct_spec(&self) -> Option<DirectSpec> {
        if self.effected || self.failed(Failed::SHAPE) {
            return None;
        }
        let callee = crate::heap::object::ObjectId::from_raw(self.sole_callee()?);
        let (spec, receiver) = self.engine.spec_of(callee)?;
        let brand = match receiver {
            None => None,
            Some(held) if held.depth < rockjumper_jit::layout::HOST_DISPLAY_DEPTH => {
                Some((held.class.raw(), held.depth))
            }
            // Checked against the records, which only the trampoline does.
            Some(_) => return None,
        };
        let (_, realm) = self.native_of(callee)?;
        Some(DirectSpec {
            spec: std::ptr::from_ref(spec) as usize as u64,
            brand,
            function: callee.raw(),
            realm,
        })
    }

    /// The check that the callee is `function`, the one the site has always called.
    fn same_callee(&mut self, callee: NodeId, function: u32) {
        let expected = self.constant(Value::object(function).bits());
        let same = self.add(
            Op::StrictEqual { content: false },
            vec![callee, expected],
            Repr::Bool,
            Type::Bool,
        );
        self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
    }

    /// The engine operation a call's callee is, pushed by `Instr::PushIntrinsic`.
    fn intrinsic_callee(&self, at: usize) -> Option<u32> {
        let Op::Constant(bits) = self.graph.node(self.frame.stack[at]).op else {
            return None;
        };
        let value = Value::from_bits(bits);
        if !value.is_object() {
            return None;
        }
        let function = crate::heap::object::ObjectId::from_raw(value.as_handle());
        self.engine
            .realm
            .privileged_natives
            .iter()
            .position(|&held| held == function)
            .map(|at| at as u32)
    }

    /// An engine operation made what its native does (`builtins::twins::INTRINSICS`).
    ///
    /// `None` where no bet stands and the native runs.
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    fn reduce_intrinsic(&mut self, id: u32, inputs: &[NodeId]) -> Option<NodeId> {
        use crate::builtins::twins;
        // An execution-mode constant, not a speculative check, so it needs no guard after a
        // callback and emits no runtime call in compiled operation loops.
        if id == twins::OPERATION_INTERPRETED {
            return Some(self.constant(Value::FALSE.bits()));
        }
        let argument = |at: usize| inputs.get(2 + at).copied();
        if self.effected || self.failed(Failed::SHAPE) {
            // `ROCKJUMPER_JIT_TRACE=2`, an engine operation of a twin that calls its native, and
            // why.
            if super::tracing() >= 2 {
                let why = if self.effected {
                    "an effect came before"
                } else {
                    "the site lost a bet"
                };
                eprintln!(
                    "[jit] operation {id} in #{} at {}: the native, {why}",
                    self.id.raw(),
                    self.at
                );
            }
            return None;
        }
        match id {
            // An object is its own `ToObject`. Anything else is bet not to come.
            twins::TO_OBJECT => {
                let value = argument(0)?;
                if self.graph.node(value).ty != Type::Object {
                    self.guard_object(value);
                }
                Some(value)
            }
            // An array's own `length`, which the data word keeps. An array-like is bet not to come.
            twins::LENGTH_OF_ARRAY_LIKE => {
                let object = argument(0)?;
                self.guard_object(object);
                let length = self.guarded(Op::ArrayLength, vec![object], Repr::Int32, Type::Int32);
                Some(self.tag_int32(length))
            }
            // A closure the graph made is callable, anything else is told by its record.
            twins::IS_CALLABLE => {
                let value = argument(0)?;
                if self.made_body(value).is_some() {
                    return Some(self.constant(Value::TRUE.bits()));
                }
                let callable = self.add(Op::IsCallable, vec![value], Repr::Bool, Type::Bool);
                Some(self.tag_bool(callable))
            }
            // A plain array's species creation is a plain array of holes.
            twins::ARRAY_SPECIES_CREATE => {
                let (original, length) = (argument(0)?, argument(1)?);
                let plain = self.engine.realm.array_shape;
                if plain.is_none() || !self.array_species_untouched() {
                    return None;
                }
                let shape = self.array_of_length(1)?;
                // Bet on the layout where it is not known, a subclass's array leaves, and the body
                // asks the native again (`Failed::SHAPE`).
                self.guard_shape(original, plain.raw());
                Some(self.new_array_of_length(shape, length, false))
            }
            // `filter`'s result, as a plain array's species creation is one, empty, with room for
            // the source's length, so the appends never grow it through the engine.
            twins::FILTER_SPECIES_CREATE => {
                let (original, length) = (argument(0)?, argument(1)?);
                let plain = self.engine.realm.array_shape;
                if plain.is_none() || !self.array_species_untouched() {
                    return None;
                }
                let shape = self.array_of_length(1)?;
                self.guard_shape(original, plain.raw());
                let length = self.to_int32(length);
                let slots = self.capacity(shape).slots();
                let array = self.guarded(
                    Op::NewArrayOfLength {
                        shape,
                        slots,
                        double: false,
                        room: true,
                    },
                    vec![length],
                    Repr::Tagged,
                    Type::Object,
                );
                self.known.exact(Held::Node(array), shape);
                Some(array)
            }
            // An array of holes, as `new Array(length)` makes one.
            twins::NEW_LIST => {
                let length = argument(0)?;
                let shape = self.array_of_length(1)?;
                Some(self.new_array_of_length(shape, length, false))
            }
            twins::CREATE_DATA_PROPERTY => {
                if self.failed(Failed::BOUNDS) || self.failed(Failed::INT32) {
                    return None;
                }
                let (array, key, value) = (argument(0)?, argument(1)?, argument(2)?);
                let shape = self
                    .engine
                    .shapes
                    .array_root_of(self.engine.realm.array_prototype)?;
                self.guard_object(array);
                let index = self.to_int32(key);
                let numbers = self.graph.node(value).ty.may_be_double();
                let doubles = self.appends_doubles();
                self.assume_no_elements();
                self.guarded(
                    Op::StoreElementAppend {
                        shape: shape.raw(),
                        numbers,
                        doubles,
                    },
                    vec![array, index, value],
                    Repr::None,
                    Type::Never,
                );
                self.runs_moved();
                self.kinds_widened(Some(value));
                self.effected = true;
                Some(self.constant(UNDEFINED))
            }
            _ => None,
        }
    }

    /// A native function's entry and realm.
    fn native_of(&self, function: crate::heap::object::ObjectId) -> Option<(u64, u32)> {
        let crate::heap::object::ObjectData::Function { state, .. } =
            *self.engine.objects.try_get(function)?.data()
        else {
            return None;
        };
        let held = self.engine.functions.get(state);
        let crate::function::FunctionKind::Native { call, .. } = held.kind else {
            return None;
        };
        Some((call as *const () as usize as u64, held.realm))
    }

    /// A call of a native with a twin, written out as the twin (`builtins::twins`).
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    fn inline_twin(&mut self, argc: u32) -> Result<bool, Refusal> {
        let Some(native) = self.fb.only_callee(self.at) else {
            return Ok(false);
        };
        let native = crate::heap::object::ObjectId::from_raw(native);
        let Some(twin) = self.engine.made_twin_for(native, argc) else {
            return Ok(false);
        };
        // `ROCKJUMPER_JIT_TRACE=2`, why a call of a built-in with a twin calls the native.
        let refused = |builder: &Self, why: &str| {
            if super::tracing() >= 2 {
                eprintln!(
                    "[jit] twin #{} at {}: the native, {why}",
                    builder.id.raw(),
                    builder.at
                );
            }
            Ok(false)
        };
        let chain = self.inline.as_ref().map_or(0, |inline| inline.chain.len());
        if chain >= inline_depth_small() {
            return refused(self, "written out too deep");
        }
        if self.effected || self.no_inline() {
            return refused(self, "no inlining here");
        }
        if self.failed(Failed::SHAPE) {
            return refused(self, "the site lost a bet");
        }
        // `sort`'s twin pays where its comparator is written out into it, a closure the caller
        // made or a function the graph holds as a constant. Any other comparator is called from
        // the twin as the native calls it.
        if Some(native) == self.engine.realm.twin_natives.get(11).copied() {
            // And Peak's alone, a Fast graph is for a body not yet known to be hot.
            if self.graph.tier == rockjumper_jit::CompilationTier::Fast {
                return refused(self, "sort in a Fast graph");
            }
            let comparator =
                self.carried_from(self.frame.stack[self.frame.stack.len() - argc as usize]);
            let constant = matches!(
                self.graph.node(comparator).op,
                Op::Constant(bits) if Value::from_bits(bits).is_object()
                    && self.plain_body(Value::from_bits(bits).as_handle()).is_some()
            );
            if !constant && self.made_body(comparator).is_none() {
                return refused(self, "sort of a comparator not known here");
            }
        }
        let twin = Value::object(twin.raw());
        let Some(body) = self.engine.code_of_function(twin) else {
            return refused(self, "a twin with no body");
        };
        // Outside the budget, a twin costs the native call it replaces, and its callback pays as
        // any callee does, as deep as a small callee.
        let root = self
            .inline
            .as_ref()
            .map_or(self.id, |inline| inline.chain[0]);
        let inside = body == self.id
            || self
                .inline
                .as_ref()
                .is_some_and(|inline| inline.chain.contains(&body));
        if inside {
            return refused(self, "inside itself");
        }
        if !super::plan::inlinable(self.engine, root, body, false) {
            return refused(self, "its body is not one to write out");
        }
        let at = self.frame.stack.len() - argc as usize - 2;
        let expected = self.constant(Value::object(native.raw()).bits());
        let same = self.add(
            Op::StrictEqual { content: false },
            vec![self.frame.stack[at], expected],
            Repr::Bool,
            Type::Bool,
        );
        self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
        // The twin's element sites bet on the receivers this call met ([`Code::dense_kind_at`]).
        let seen = self.fb.dense_kind_at(self.at);
        if seen != 0 && seen != kind::ANY_CLASS {
            self.twin_to_come = Some(seen);
        }
        self.frame.stack[at] = self.constant(twin.bits());
        let built = self.inline_call(argc, body);
        self.twin_to_come = None;
        built?;
        Ok(true)
    }

    /// `isNaN`, `isFinite` and the `Number` forms, of a number where the kind converts.
    fn number_test(&mut self, kind: u32, argument: NodeId) -> NodeId {
        use crate::function::Arithmetic as I;
        let answer = if kind == I::NUMBER_IS_NAN {
            let same = self.add(
                Op::StrictEqual { content: false },
                vec![argument, argument],
                Repr::Bool,
                Type::Bool,
            );
            self.add(Op::BoolNot, vec![same], Repr::Bool, Type::Bool)
        } else {
            let number = self.to_float64(argument);
            if kind == I::IS_NAN {
                let same = self.add(
                    Op::Float64Equal,
                    vec![number, number],
                    Repr::Bool,
                    Type::Bool,
                );
                self.add(Op::BoolNot, vec![same], Repr::Bool, Type::Bool)
            } else {
                let difference = self.add(
                    Op::Float64Sub,
                    vec![number, number],
                    Repr::Float64,
                    Type::Number,
                );
                let zero = self.add(
                    Op::Float64Constant(0.0),
                    Vec::new(),
                    Repr::Float64,
                    Type::Number,
                );
                self.add(
                    Op::Float64Equal,
                    vec![difference, zero],
                    Repr::Bool,
                    Type::Bool,
                )
            }
        };
        self.tag_bool(answer)
    }

    fn call_native(
        &mut self,
        native: Native,
        callee: crate::heap::object::ObjectId,
        inputs: &[NodeId],
    ) -> NodeId {
        let expected = self.constant(Value::object(callee.raw()).bits());
        let same = self.add(
            Op::StrictEqual { content: false },
            vec![inputs[0], expected],
            Repr::Bool,
            Type::Bool,
        );
        self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
        match native {
            // `f.call(t, a, b)` is `f(a, b)` with `t` for `this`, and the whole of what the
            // built-in does.
            Native::FunctionCall => {
                let target = inputs[1];
                let this = match inputs.get(2) {
                    Some(&this) => this,
                    None => self.constant(UNDEFINED),
                };
                let mut call = vec![target, this];
                call.extend_from_slice(inputs.get(3..).unwrap_or(&[]));
                let argc = (call.len() - 2) as u32;
                self.effect(Op::Invoke { argc }, call, Repr::Tagged, Type::Any)
            }
            // The receiver a string, the index an integer, and the unit read where it is, bet
            // inside the string until the site has lost that.
            Native::CharCodeAt | Native::CodePointAt => {
                let string = inputs[1];
                self.guard_string(string);
                let index = self.to_int32(inputs[2]);
                let point = matches!(native, Native::CodePointAt);
                // Where the string's units are and how many, values of the string, which a loop
                // over it reads once.
                let units = self.add(Op::StringUnits, vec![string], Repr::Address, Type::Any);
                let length = self.add(Op::StringUnitCount, vec![string], Repr::Int32, Type::Int32);
                let operands = vec![string, index, units, length];
                if self.failed(Failed::BOUNDS) {
                    let (op, ty) = if point {
                        (Op::CodePointAt { in_bounds: false }, Type::Any)
                    } else {
                        (Op::CharCodeAt { in_bounds: false }, Type::Number)
                    };
                    self.add(op, operands, Repr::Tagged, ty)
                } else {
                    let op = if point {
                        Op::CodePointAt { in_bounds: true }
                    } else {
                        Op::CharCodeAt { in_bounds: true }
                    };
                    self.guarded(op, operands, Repr::Int32, Type::Int32)
                }
            }
            // `s.charAt(i)` is `s[i]`, its unit's one-unit string, `""` outside where met.
            Native::StringItself => {
                let string = inputs[1];
                self.guard_string(string);
                string
            }
            Native::CharAt => {
                let string = inputs[1];
                self.guard_string(string);
                let index = self.to_int32(inputs[2]);
                let units = self.add(Op::StringUnits, vec![string], Repr::Address, Type::Any);
                let length = self.add(Op::StringUnitCount, vec![string], Repr::Int32, Type::Int32);
                let unit_string = |builder: &mut Self| {
                    let operands = vec![string, index, units, length];
                    let unit = builder.guarded(
                        Op::CharCodeAt { in_bounds: true },
                        operands,
                        Repr::Int32,
                        Type::Int32,
                    );
                    builder.guarded(Op::UnitString, vec![unit], Repr::Tagged, Type::String)
                };
                if self.failed(Failed::BOUNDS) {
                    let inside =
                        self.add(Op::Int32Below, vec![index, length], Repr::Bool, Type::Bool);
                    let empty = Value::string(self.engine.realm.empty_string.raw()).bits();
                    // A unit past Latin-1 has no kept string, so the built-in makes it.
                    let direct = self.direct_native();
                    let inside_unit = |builder: &mut Self| match direct {
                        Some((native, function, realm)) => {
                            let operands = vec![string, index, units, length];
                            let unit = builder.guarded(
                                Op::CharCodeAt { in_bounds: true },
                                operands,
                                Repr::Int32,
                                Type::Int32,
                            );
                            let kept = builder.add(
                                Op::Int32Constant(0x100),
                                Vec::new(),
                                Repr::Int32,
                                Type::Int32,
                            );
                            let latin = builder.add(
                                Op::Int32Below,
                                vec![unit, kept],
                                Repr::Bool,
                                Type::Bool,
                            );
                            builder.either(
                                latin,
                                Type::String,
                                |builder| {
                                    builder.guarded(
                                        Op::UnitString,
                                        vec![unit],
                                        Repr::Tagged,
                                        Type::String,
                                    )
                                },
                                |builder| {
                                    builder.effect(
                                        Op::CallNative {
                                            native,
                                            function,
                                            realm,
                                            argc: 1,
                                        },
                                        inputs[1..].to_vec(),
                                        Repr::Tagged,
                                        Type::Any,
                                    )
                                },
                            )
                        }
                        None => unit_string(builder),
                    };
                    self.two_ways(inside, inside_unit, |builder| builder.constant(empty))
                } else {
                    unit_string(self)
                }
            }
            Native::ArrayValues(plain) => {
                let array = inputs[1];
                self.guard_object(array);
                self.guard_shape(array, plain);
                self.new_array_iterator(array)
            }
            Native::ArrayIteratorNext => {
                let iterator = inputs[1];
                self.guard_object(iterator);
                self.array_next_call(iterator)
            }
            Native::IsArray => {
                let answer = self.guarded(Op::IsArray, vec![inputs[2]], Repr::Bool, Type::Bool);
                self.tag_bool(answer)
            }
            Native::TypeTest(number) => {
                let (tag, also) = crate::host::TypeTest::numbered(number)
                    .and_then(crate::host::TypeTest::data_check)
                    .expect("a check marked for compiled code is one a data tag tells");
                let answer = self.add(
                    Op::DataIs { tag, also },
                    vec![inputs[2]],
                    Repr::Bool,
                    Type::Bool,
                );
                self.tag_bool(answer)
            }
            Native::DateRead(which, local) => {
                let date = inputs[1];
                self.guarded(Op::CheckDate, vec![date], Repr::None, Type::Never);
                if matches!(which, 0 | 11) {
                    let time = self.add(Op::DateValue, vec![date], Repr::Float64, Type::Number);
                    self.tag_float64(time)
                } else {
                    let effected = self.effected;
                    let field = self.effect(
                        Op::Runtime(RuntimeCall::DateField { which, local }),
                        vec![date],
                        Repr::Tagged,
                        Type::Number,
                    );
                    // A read writes nothing, so its instruction may run again and a bet after it
                    // leaves as one before it would.
                    self.effected = effected;
                    // A valid date's fields are integers, an invalid date's NaN leaves. Not the
                    // zone offset.
                    if which == 9 || self.failed(Failed::INT32) {
                        field
                    } else {
                        let int = self.to_int32(field);
                        self.tag_int32(int)
                    }
                }
            }
            Native::BooleanOf => {
                let truth = self.add(Op::Truthy, vec![inputs[2]], Repr::Bool, Type::Bool);
                self.tag_bool(truth)
            }
            // `-0` stays `-0` and `NaN` `NaN`, the number is its own answer.
            Native::NumberOf if self.graph.node(inputs[2]).ty.is_number() => inputs[2],
            // A number and a short digit string in place, anything else the conversion's.
            Native::NumberOf => self.effect(
                Op::Runtime(RuntimeCall::ToNumber { bigint: true }),
                vec![inputs[2]],
                Repr::Tagged,
                Type::Number,
            ),
            Native::StringOf => {
                let value = inputs[2];
                match self.graph.node(value).ty {
                    Type::String => value,
                    Type::Int32 | Type::Number => {
                        let number = self.boxed_number(value);
                        self.add(
                            Op::Runtime(RuntimeCall::NumberToString),
                            vec![number],
                            Repr::Tagged,
                            Type::String,
                        )
                    }
                    // `String(x)` of an unknown value, itself where a string, else `ToString` if no
                    // symbol.
                    _ => {
                        let symbol = self.add(Op::TypeOfIs(5), vec![value], Repr::Bool, Type::Bool);
                        let other = self.add(Op::BoolNot, vec![symbol], Repr::Bool, Type::Bool);
                        self.guarded(Op::CheckTrue, vec![other], Repr::None, Type::Never);
                        // A string, a number by the number-string cache, and the engine for the
                        // rest.
                        let string = self.add(Op::TypeOfIs(4), vec![value], Repr::Bool, Type::Bool);
                        let site = self.site();
                        self.either(
                            string,
                            Type::String,
                            |_| value,
                            |builder| {
                                let number = builder.add(
                                    Op::TypeOfIs(3),
                                    vec![value],
                                    Repr::Bool,
                                    Type::Bool,
                                );
                                builder.either(
                                    number,
                                    Type::String,
                                    |builder| {
                                        builder.add(
                                            Op::Runtime(RuntimeCall::NumberToString),
                                            vec![value],
                                            Repr::Tagged,
                                            Type::String,
                                        )
                                    },
                                    |builder| {
                                        builder.effect(
                                            Op::Runtime(RuntimeCall::Unary {
                                                op: Unary::ToString as u8,
                                                site,
                                            }),
                                            vec![value],
                                            Repr::Tagged,
                                            Type::String,
                                        )
                                    },
                                )
                            },
                        )
                    }
                }
            }
            // `ML`'s `Matrix` constructor asks it twice on every `new`, a native call each time.
            Native::IsInteger => {
                let argument = match inputs.get(2) {
                    Some(&argument) => argument,
                    None => self.constant(UNDEFINED),
                };
                let answer = self.add(Op::IsInteger, vec![argument], Repr::Bool, Type::Bool);
                self.tag_bool(answer)
            }
            // The integer itself, or the body leaves where the argument is anything else, a double
            // with a fraction or past 2^31 reads back otherwise (`parseInt(1e21)` is 1).
            Native::ParseInt
                if inputs.len() == 3
                    && !self.failed(Failed::INT32)
                    && self.graph.node(inputs[2]).ty != Type::String =>
            {
                let integer = self.to_int32(inputs[2]);
                self.tag_int32(integer)
            }
            // An integer and a string of up to nine digits read in place, anything else the
            // method's with no native's frame, `" 12"`, `"12px"` and `"-1"` among them.
            Native::ParseInt => self.effect(
                Op::Runtime(RuntimeCall::ParseInt {
                    ten: inputs.len() > 3,
                }),
                vec![inputs[2]],
                Repr::Tagged,
                Type::Number,
            ),
            Native::Imul => {
                let (a, b) = (inputs[2], inputs[3]);
                let (a, b) = (self.truncated(a, Some(b)), self.truncated(b, Some(a)));
                let product = self.add(Op::Int32MulWrapped, vec![a, b], Repr::Int32, Type::Int32);
                self.tag_int32(product)
            }
            // `Number.isNaN` and `Number.isFinite` bet on a number, `Object.is` is one comparison.
            Native::ObjectIs => {
                let undefined = self.constant(UNDEFINED);
                let (x, y) = (
                    inputs.get(2).copied().unwrap_or(undefined),
                    inputs.get(3).copied().unwrap_or(undefined),
                );
                let answer = self.add(Op::SameValue, vec![x, y], Repr::Bool, Type::Bool);
                self.tag_bool(answer)
            }
            // `Number.isFinite` of a value that may be anything, the test where it is a number and
            // false where it is not, which the built-in answers with nothing converted.
            Native::NumberTest(kind)
                if kind == crate::function::Arithmetic::NUMBER_IS_FINITE
                    && !matches!(self.graph.node(inputs[2]).ty, Type::Int32 | Type::Number) =>
            {
                let number = self.add(Op::TypeOfIs(3), vec![inputs[2]], Repr::Bool, Type::Bool);
                self.either(
                    number,
                    Type::Bool,
                    |builder| builder.number_test(kind, inputs[2]),
                    |builder| builder.constant(Value::FALSE.bits()),
                )
            }
            // A value that may be anything (`known_native`), the test where it is a number, which
            // converts nothing, and the built-in where it is not.
            Native::NumberTest(kind)
                if !matches!(self.graph.node(inputs[2]).ty, Type::Int32 | Type::Number)
                    && kind != crate::function::Arithmetic::NUMBER_IS_NAN
                    && let Some((native, function, realm)) = self.direct_native() =>
            {
                let number = self.add(Op::TypeOfIs(3), vec![inputs[2]], Repr::Bool, Type::Bool);
                self.either(
                    number,
                    Type::Bool,
                    |builder| builder.number_test(kind, inputs[2]),
                    |builder| {
                        builder.effect(
                            Op::CallNative {
                                native,
                                function,
                                realm,
                                argc: 1,
                            },
                            inputs[1..].to_vec(),
                            Repr::Tagged,
                            Type::Any,
                        )
                    },
                )
            }
            Native::NumberTest(kind) => self.number_test(kind, inputs[2]),
            // The unit is `ToUint16` of the argument, a double cut as a bitwise operator cuts it,
            // the string one load bet to be Latin-1.
            Native::FromCharCode => {
                let code = self.truncated(inputs[2], None);
                let mask = self.add(
                    Op::Int32Constant(0xffff),
                    Vec::new(),
                    Repr::Int32,
                    Type::Int32,
                );
                let unit = self.add(Op::Int32And, vec![code, mask], Repr::Int32, Type::Int32);
                // Where a unit past the kept strings was met, the engine makes those, with no leave.
                if self.failed(Failed::BOUNDS) {
                    let boxed = self.tag_int32(unit);
                    return self.add(
                        Op::Runtime(RuntimeCall::UnitString),
                        vec![boxed],
                        Repr::Tagged,
                        Type::String,
                    );
                }
                self.guarded(Op::UnitString, vec![unit], Repr::Tagged, Type::String)
            }
            Native::ArrayPush(shape) => {
                let array = inputs[1];
                // A literal of this body pushed to is made with room for what is pushed here, as
                // the engine's first growth would make it.
                if let Some(root) = self.literal_root(array)
                    && let Op::NewArray { capacity, .. } = &mut self.graph.node_mut(root).op
                {
                    *capacity = (*capacity + (inputs.len() - 2) as u32)
                        .clamp(Self::PUSH_ROOM, LITERAL_ROOM);
                }
                self.guard_object(array);
                // A value checked to be an object on the way here is no number either.
                let numbers = inputs[2..].iter().any(|&value| {
                    self.graph.node(value).ty.may_be_double() && !self.is_object(value)
                });
                // A push site notes no kinds, only its values, so no double run takes one unless a
                // value may be a number.
                let doubles = self.graph.raw_doubles && (numbers || self.failed(Failed::SHAPE));
                self.assume_no_elements();
                let length = self.guarded(
                    Op::ArrayPush {
                        shape,
                        numbers,
                        doubles,
                    },
                    inputs[1..].to_vec(),
                    Repr::Int32,
                    Type::Int32,
                );
                self.runs_moved();
                for &value in &inputs[2..] {
                    self.kinds_widened(Some(value));
                }
                self.effected = true;
                self.tag_int32(length)
            }
            Native::ArrayPop(shape) => {
                let array = inputs[1];
                self.guard_object(array);
                self.assume_no_elements();
                let value =
                    self.guarded(Op::ArrayPop { shape }, vec![array], Repr::Tagged, Type::Any);
                self.runs_moved();
                self.effected = true;
                value
            }
            Native::ObjectTag => self.effect(
                Op::Runtime(RuntimeCall::ObjectTag),
                vec![inputs[1]],
                Repr::Tagged,
                Type::String,
            ),
            Native::ArraySlice(shape) => {
                let array = inputs[1];
                self.guard_object(array);
                let slots = self.capacity(shape).slots();
                self.guarded(
                    Op::CloneArray {
                        shape,
                        slots,
                        prefix: false,
                    },
                    vec![array],
                    Repr::Tagged,
                    Type::Object,
                )
            }
            Native::ArraySlicePrefix(shape) => {
                let array = inputs[1];
                self.guard_object(array);
                let end = self.to_int32(inputs[3]);
                let slots = self.capacity(shape).slots();
                self.guarded(
                    Op::CloneArray {
                        shape,
                        slots,
                        prefix: true,
                    },
                    vec![array, end],
                    Repr::Tagged,
                    Type::Object,
                )
            }
            Native::ArrayShift(shape) => {
                let array = inputs[1];
                self.guard_object(array);
                self.assume_no_elements();
                let value = self.guarded(
                    Op::ArrayShift { shape },
                    vec![array],
                    Repr::Tagged,
                    Type::Any,
                );
                self.runs_moved();
                self.effected = true;
                value
            }
            Native::Math(op) => {
                let numbers: Vec<NodeId> = inputs[2..]
                    .iter()
                    .map(|&argument| self.to_float64(argument))
                    .collect();
                let answer = match op {
                    // `min` and `max` of more than two, pair by pair from the left, `NaN` and a
                    // zero's sign coming through each step as through the built-in.
                    Op::Float64Min | Op::Float64Max if numbers.len() > 2 => {
                        let mut held = numbers[0];
                        for &next in &numbers[1..] {
                            held =
                                self.add(op.clone(), vec![held, next], Repr::Float64, Type::Number);
                        }
                        held
                    }
                    _ => self.add(op, numbers, Repr::Float64, Type::Number),
                };
                self.tag_float64(answer)
            }
            Native::ArrayOfLength(shape) => {
                let double = self.site_makes_doubles();
                self.new_array_of_length(shape, inputs[2], double)
            }
            Native::ArrayOf(shape) => self.new_array_of(shape, &inputs[2..]),
            // `g.next(v)`, the generator resumed by a call to its body (`Op::GeneratorNext`).
            Native::GeneratorNext(shape) => {
                let sent = match inputs.get(2) {
                    Some(&sent) => sent,
                    None => self.constant(UNDEFINED),
                };
                let (realm, capacity) = (self.engine.realm_index, self.capacity(shape).slots());
                self.effect(
                    Op::GeneratorNext {
                        realm,
                        shape,
                        capacity,
                    },
                    vec![inputs[0], inputs[1], sent],
                    Repr::Tagged,
                    Type::Object,
                )
            }
            // A collection's lookup and write asked of the table directly.
            Native::TableGet(kind) | Native::TableHas(kind) => {
                let collection = inputs[1];
                self.guard_object(collection);
                self.guarded(
                    Op::CheckCollection { kind },
                    vec![collection],
                    Repr::None,
                    Type::Never,
                );
                let (call, ty) = if let Native::TableGet(_) = native {
                    (RuntimeCall::TableGet, Type::Any)
                } else {
                    let set = matches!(
                        kind,
                        rockjumper_jit::layout::TABLE_SET | rockjumper_jit::layout::TABLE_WEAK_SET
                    );
                    (RuntimeCall::TableHas { set }, Type::Bool)
                };
                self.add(
                    Op::Runtime(call),
                    vec![collection, inputs[2]],
                    Repr::Tagged,
                    ty,
                )
            }
            // `map.values()` and its kin, the receiver checked to be a collection of the kind, and
            // its iterator made in place.
            Native::TableIterator { set, kind, layout } => {
                let collection = inputs[1];
                self.guard_object(collection);
                self.table_iterator(collection, set, kind, layout)
            }
            // `o.hasOwnProperty(k)` from the shared table, the built-in for anything else.
            Native::HasOwn => {
                // A function's own names are its layout's but for a sloppy one's `caller` and
                // `arguments`, so a constant name that is neither may ask a function's layout too.
                let keys = &self.engine.realm.keys;
                let functions = self
                    .constant_name(inputs[2])
                    .is_some_and(|key| key != keys.caller && key != keys.arguments);
                self.effect(
                    Op::HasOwn {
                        table: self.table,
                        functions,
                    },
                    vec![inputs[1], inputs[2]],
                    Repr::Tagged,
                    Type::Bool,
                )
            }
            // `Object.hasOwn(o, k)` is `o.hasOwnProperty(k)` for an object, which `ToObject` leaves
            // as it is, so the key is all that is converted, as the built-in converts it. Anything
            // else is the built-in's, which says what it cannot convert.
            Native::HasOwnOf => {
                let (object, key) = (inputs[2], inputs[3]);
                self.guard_object(object);
                let keys = &self.engine.realm.keys;
                let functions = self
                    .constant_name(key)
                    .is_some_and(|name| name != keys.caller && name != keys.arguments);
                self.effect(
                    Op::HasOwn {
                        table: self.table,
                        functions,
                    },
                    vec![object, key],
                    Repr::Tagged,
                    Type::Bool,
                )
            }
            // `Reflect.has(o, k)` is `k in o` for an object.
            Native::ReflectHas => {
                let (object, key) = (inputs[2], inputs[3]);
                self.guard_object(object);
                let has = Op::HasKeyed {
                    table: self.table,
                    op: Compare::In as u8,
                    site: self.site(),
                };
                self.effect(has, vec![key, object], Repr::Tagged, Type::Bool)
            }
            // `Object(x)`, an object is its own answer, and anything else the engine makes one of,
            // a fresh object or a wrapper, running no program.
            Native::ObjectOf => {
                let value = inputs[2];
                if self.graph.node(value).ty == Type::Object {
                    value
                } else {
                    self.add(
                        Op::Runtime(RuntimeCall::ObjectOf),
                        vec![value],
                        Repr::Tagged,
                        Type::Object,
                    )
                }
            }
            // A string's search, of a string checked for a string, which runs no program and
            // changes nothing a load reads, so what is known stays known.
            Native::StringSearch(which) => {
                let (string, needle) = (inputs[1], inputs[2]);
                self.guard_string(string);
                self.guard_string(needle);
                let ty = if which >= 3 { Type::Int32 } else { Type::Bool };
                self.add(
                    Op::Runtime(RuntimeCall::StringSearch { which }),
                    vec![string, needle],
                    Repr::Tagged,
                    ty,
                )
            }
            // `s.substr(start, length)` as the `substring` it is, Annex B.
            Native::StringSubstr => {
                let string = inputs[1];
                self.guard_string(string);
                let length = self.add(Op::StringUnitCount, vec![string], Repr::Int32, Type::Int32);
                let zero = self.add(Op::Int32Constant(0), Vec::new(), Repr::Int32, Type::Int32);
                // The lesser or the greater of two integers, a compare and a `Select`.
                let pick = |builder: &mut Self, a: NodeId, b: NodeId, lesser: bool| {
                    let below = builder.add(Op::Int32LessThan, vec![a, b], Repr::Bool, Type::Bool);
                    let (then, otherwise) = if lesser { (a, b) } else { (b, a) };
                    builder.add(
                        Op::Select,
                        vec![below, then, otherwise],
                        Repr::Int32,
                        Type::Int32,
                    )
                };
                // Neither sum can overflow where it is used, the first only for a negative start,
                // the second of two numbers each no more than the length.
                let sum = |builder: &mut Self, a: NodeId, b: NodeId| {
                    builder.add(Op::Int32AddWrapped, vec![a, b], Repr::Int32, Type::Int32)
                };
                let asked = self.to_int32(inputs[2]);
                let from_end = sum(self, length, asked);
                let counted = pick(self, from_end, zero, false);
                let ahead = pick(self, asked, length, true);
                let negative =
                    self.add(Op::Int32LessThan, vec![asked, zero], Repr::Bool, Type::Bool);
                let start = self.add(
                    Op::Select,
                    vec![negative, counted, ahead],
                    Repr::Int32,
                    Type::Int32,
                );
                let wanted = match inputs.get(3) {
                    Some(&wanted) => self.to_int32(wanted),
                    None => length,
                };
                let wanted = pick(self, wanted, zero, false);
                let wanted = pick(self, wanted, length, true);
                let end = sum(self, start, wanted);
                let end = pick(self, end, length, true);
                let (start, end) = (self.tag_int32(start), self.tag_int32(end));
                self.add(
                    Op::Runtime(RuntimeCall::StringSlice { substring: true }),
                    vec![string, start, end],
                    Repr::Tagged,
                    Type::String,
                )
            }
            Native::StringSearchFrom(which) => {
                let (string, needle) = (inputs[1], inputs[2]);
                self.guard_string(string);
                self.guard_string(needle);
                let position = self.to_int32(inputs[3]);
                let position = self.tag_int32(position);
                let ty = if which >= 3 { Type::Int32 } else { Type::Bool };
                self.add(
                    Op::Runtime(RuntimeCall::StringSearchFrom { which }),
                    vec![string, needle, position],
                    Repr::Tagged,
                    ty,
                )
            }
            // A string's piece between bounds bet to be integers, the end `undefined` where it was
            // not given.
            Native::StringSlice { substring } => {
                let string = inputs[1];
                self.guard_string(string);
                let start = self.to_int32(inputs[2]);
                let start = self.tag_int32(start);
                let end = match inputs.get(3) {
                    Some(&end) => {
                        let end = self.to_int32(end);
                        self.tag_int32(end)
                    }
                    None => self.constant(UNDEFINED),
                };
                self.add(
                    Op::Runtime(RuntimeCall::StringSlice { substring }),
                    vec![string, start, end],
                    Repr::Tagged,
                    Type::String,
                )
            }
            // `s.split(t)` of two strings, the pieces, with nothing converted, a string separator
            // has no `Symbol.split` to ask. A fresh array each time, so an effect, never merged.
            // The same of anything, the engine's split of an expression nothing has changed, or the
            // method, which may run a program.
            Native::StringSplitBy => self.effect(
                Op::Runtime(RuntimeCall::StringSplitBy),
                vec![inputs[1], inputs[2]],
                Repr::Tagged,
                Type::Any,
            ),
            Native::StringSplit => {
                let (string, separator) = (inputs[1], inputs[2]);
                self.guard_string(string);
                self.guard_string(separator);
                self.effect(
                    Op::Runtime(RuntimeCall::StringSplit),
                    vec![string, separator],
                    Repr::Tagged,
                    Type::Object,
                )
            }
            // `Reflect.get(o, k)` is `o[k]` for an object, and anything else leaves for the
            // interpreter to throw the method's own `TypeError`.
            Native::ReflectGet => {
                let (object, key) = (inputs[2], inputs[3]);
                self.guard_object(object);
                // A receiver of its own, `Reflect.get(target, key, receiver)` in a proxy's trap,
                // the object's own data read in place and the rest asked for that receiver.
                if let Some(&receiver) = inputs.get(4) {
                    let read = Op::LoadKeyed {
                        table: self.table,
                        code: self.id.raw(),
                        at: self.at,
                        receiver: true,
                        holes: self.plain_array_layout(),
                        plain: self.plain_object_layout(),
                    };
                    self.effect(read, vec![object, key, receiver], Repr::Tagged, Type::Any)
                } else {
                    let read = Op::LoadKeyed {
                        table: self.table,
                        code: self.id.raw(),
                        at: self.at,
                        receiver: false,
                        holes: self.plain_array_layout(),
                        plain: self.plain_object_layout(),
                    };
                    self.effect(read, vec![object, key], Repr::Tagged, Type::Any)
                }
            }
            // `a.indexOf(x)`, the method's own search, in place where it settles by bits
            // (`backend::lower`'s `index_of_in_place`), without a native's call.
            Native::ArrayIndexOf => self.effect(
                Op::Runtime(RuntimeCall::ArrayIndexOf),
                vec![inputs[1], inputs[2]],
                Repr::Tagged,
                Type::Number,
            ),
            // `a.includes(x)`, the same search answering whether it found, the engine's for a
            // value it cannot settle by bits, `NaN` and `-0` among them.
            Native::ArrayIncludes => self.effect(
                Op::Runtime(RuntimeCall::ArrayIncludes),
                vec![inputs[1], inputs[2]],
                Repr::Tagged,
                Type::Bool,
            ),
            // `a.at(i)`, an element of a dense run read in place, without a native's call.
            Native::ArrayAt => self.effect(
                Op::Runtime(RuntimeCall::ArrayAt),
                vec![inputs[1], inputs[2]],
                Repr::Tagged,
                Type::Any,
            ),
            // `a.join(s)`, the method's own join, from the run where it can be, without a native's
            // call.
            Native::ArrayJoin => {
                let separator = inputs
                    .get(2)
                    .copied()
                    .unwrap_or_else(|| self.constant(UNDEFINED));
                self.effect(
                    Op::Runtime(RuntimeCall::ArrayJoin),
                    vec![inputs[1], separator],
                    Repr::Tagged,
                    Type::String,
                )
            }
            Native::ObjectKeys => self.effect(
                Op::Runtime(RuntimeCall::ObjectKeys),
                vec![inputs[2]],
                Repr::Tagged,
                Type::Object,
            ),
            // A string in the other case, `name.toLowerCase()`, without a native's call.
            Native::ChangeCase { upper } => {
                let string = inputs[1];
                self.guard_string(string);
                self.add(
                    Op::Runtime(RuntimeCall::ChangeCase { upper }),
                    vec![string],
                    Repr::Tagged,
                    Type::String,
                )
            }
            // `re.exec(s)` and `re.test(s)` called without a native's boundary.
            Native::RegExp { test } => {
                let ty = if test { Type::Bool } else { Type::Any };
                // A receiver that came as an argument, as an uncurried `exec` gets it, is bet to be
                // of the realm's pattern layout, so the search runs in place as for `re.exec(s)`.
                let shape = self.engine.realm.regexp_instance_shape;
                if shape.is_some()
                    && !self.effected
                    && !self.failed(Failed::SHAPE)
                    && self.regexp_prototype_untouched()
                {
                    self.guard_shape(inputs[1], shape.raw());
                }
                let untouched = self.regexp_untouched(inputs[1]);
                let last_index = if untouched {
                    self.regexp_last_index()
                } else {
                    0
                };
                let result = if test { None } else { self.regexp_result() };
                self.effect(
                    Op::Runtime(RuntimeCall::RegExpExec {
                        test,
                        untouched,
                        last_index,
                        result,
                    }),
                    vec![inputs[1], inputs[2]],
                    Repr::Tagged,
                    ty,
                )
            }
            // `s.match(re)`, called without a native's boundary and straight to `RegExpMatchFast`
            // for an expression nothing has touched.
            Native::StringMatch => {
                let last_index = if self.regexp_prototype_untouched()
                    && self.regexp_symbol_untouched(crate::realm::WellKnown::Match)
                {
                    self.regexp_last_index()
                } else {
                    0
                };
                let shape = self.engine.realm.regexp_instance_shape.raw();
                let result = self.regexp_result();
                self.effect(
                    Op::Runtime(RuntimeCall::StringMatch {
                        shape,
                        last_index,
                        result,
                    }),
                    vec![inputs[1], inputs[2]],
                    Repr::Tagged,
                    Type::Any,
                )
            }
            // `s.replace(re, x)`, the replacement of an expression nothing has touched without a
            // native's boundary, and the method for anything else.
            // Searched in place where the expression and its `Symbol.replace` are the realm's
            // (`backend::lower`'s `regexp_in_place`), the engine's where something is found.
            Native::StringReplace => {
                // A literal searched for as text has no code to search with.
                let text = self
                    .literal_pattern(self.carried_from(inputs[2]))
                    .is_some_and(|pattern| self.engine.text_pattern(pattern));
                let last_index = if !text
                    && self.regexp_prototype_untouched()
                    && self.regexp_symbol_untouched(crate::realm::WellKnown::Replace)
                {
                    self.regexp_last_index()
                } else {
                    0
                };
                let shape = self.engine.realm.regexp_instance_shape.raw();
                self.effect(
                    Op::Runtime(RuntimeCall::StringReplace { shape, last_index }),
                    vec![inputs[1], inputs[2], inputs[3]],
                    Repr::Tagged,
                    Type::Any,
                )
            }
            // `p.then`, `p.catch` and `Promise.resolve`, each through the stub of its name.
            Native::PromiseThen => {
                let handler = |builder: &mut Self, at: usize| match inputs.get(at) {
                    Some(&handler) => handler,
                    None => builder.constant(UNDEFINED),
                };
                let (on_ok, on_err) = (handler(self, 2), handler(self, 3));
                let shape = self.engine.realm.promise_shape;
                if shape.is_none() {
                    return self.effect(
                        Op::Runtime(RuntimeCall::PromiseThen),
                        vec![inputs[1], on_ok, on_err],
                        Repr::Tagged,
                        Type::Object,
                    );
                }
                // A realm promise's `then`, made here behind the protector.
                self.perform_then(
                    shape.raw(),
                    false,
                    inputs[1],
                    on_ok,
                    on_err,
                    RuntimeCall::PromiseThen,
                )
            }
            // `p.catch(g)` is `p.then(undefined, g)` while the realm's `then` is untouched.
            Native::PromiseCatch => {
                let on_err = match inputs.get(2) {
                    Some(&handler) => handler,
                    None => self.constant(UNDEFINED),
                };
                match self.engine.realm.promise_shape {
                    shape if shape.is_some() => {
                        let on_ok = self.constant(UNDEFINED);
                        self.perform_then(
                            shape.raw(),
                            true,
                            inputs[1],
                            on_ok,
                            on_err,
                            RuntimeCall::PromiseCatch,
                        )
                    }
                    _ => self.effect(
                        Op::Runtime(RuntimeCall::PromiseCatch),
                        vec![inputs[1], on_err],
                        Repr::Tagged,
                        Type::Any,
                    ),
                }
            }
            // `Promise.resolve` of a value no `then` is read off, the fulfilled promise made here.
            Native::PromiseResolve => match self.engine.realm.promise_shape {
                shape if shape.is_some() => {
                    let (shape, constructor) = (
                        shape.raw(),
                        Value::object(self.engine.realm.promise_constructor.raw()).bits(),
                    );
                    let key = self.engine.realm.keys.then.word();
                    let probe = Engine::probe_of_name(key) as u32;
                    let resolve = Op::PlainResolve {
                        constructor,
                        shape,
                        table: self.table,
                        key,
                        probe,
                    };
                    let plain =
                        self.add(resolve, vec![inputs[1], inputs[2]], Repr::Bool, Type::Bool);
                    self.either(
                        plain,
                        Type::Object,
                        |builder| {
                            builder.from_window(
                                Op::NewPromise {
                                    shape,
                                    fulfilled: true,
                                },
                                vec![inputs[2]],
                            )
                        },
                        |builder| {
                            builder.effect(
                                Op::Runtime(RuntimeCall::PromiseResolve),
                                vec![inputs[1], inputs[2]],
                                Repr::Tagged,
                                Type::Object,
                            )
                        },
                    )
                }
                _ => self.effect(
                    Op::Runtime(RuntimeCall::PromiseResolve),
                    vec![inputs[1], inputs[2]],
                    Repr::Tagged,
                    Type::Object,
                ),
            },
            Native::TableDelete(kind) => {
                let collection = inputs[1];
                self.guard_object(collection);
                self.guarded(
                    Op::CheckCollection { kind },
                    vec![collection],
                    Repr::None,
                    Type::Never,
                );
                self.effect(
                    Op::Runtime(RuntimeCall::TableDelete),
                    vec![collection, inputs[2]],
                    Repr::Tagged,
                    Type::Bool,
                )
            }
            Native::TableSet(kind) => {
                let collection = inputs[1];
                self.guard_object(collection);
                self.guarded(
                    Op::CheckCollection { kind },
                    vec![collection],
                    Repr::None,
                    Type::Never,
                );
                let value = inputs.get(3).copied().unwrap_or(inputs[2]);
                // `set.add(k)` of a member already held changes nothing and answers the set.
                if matches!(
                    kind,
                    rockjumper_jit::layout::TABLE_SET | rockjumper_jit::layout::TABLE_WEAK_SET
                ) {
                    let has = self.add(
                        Op::Runtime(RuntimeCall::TableHas { set: true }),
                        vec![collection, inputs[2]],
                        Repr::Tagged,
                        Type::Bool,
                    );
                    let yes = self.constant(TRUE);
                    let held = self.add(Op::SameBits, vec![has, yes], Repr::Bool, Type::Bool);
                    let member = inputs[2];
                    return self.either(
                        held,
                        Type::Object,
                        |_| collection,
                        |builder| {
                            builder.effect(
                                Op::Runtime(RuntimeCall::TableSet { map: false }),
                                vec![collection, member, value],
                                Repr::Tagged,
                                Type::Object,
                            )
                        },
                    );
                }
                self.effect(
                    Op::Runtime(RuntimeCall::TableSet { map: true }),
                    vec![collection, inputs[2], value],
                    Repr::Tagged,
                    Type::Object,
                )
            }
            // A `DataView` read.
            Native::ViewGet(kind) => {
                let (base, at) = self.raw_element(inputs[1], inputs[2], kind, false);
                let (order, little) = self.byte_order(kind, inputs.get(3).copied());
                let mut operands = vec![base, at];
                operands.extend(little);
                match kind {
                    0..=5 => {
                        let value = self.add(
                            Op::LoadRaw { kind, order },
                            operands,
                            Repr::Int32,
                            Type::Int32,
                        );
                        self.tag_int32(value)
                    }
                    6 => {
                        let word = self.add(
                            Op::LoadRaw { kind: 5, order },
                            operands,
                            Repr::Int32,
                            Type::Int32,
                        );
                        let value =
                            self.add(Op::Uint32ToFloat64, vec![word], Repr::Float64, Type::Number);
                        self.tag_float64(value)
                    }
                    _ => {
                        let value = self.add(
                            Op::LoadRaw { kind, order },
                            operands,
                            Repr::Float64,
                            Type::Number,
                        );
                        self.tag_float64(value)
                    }
                }
            }
            // A `DataView` write, the value converted before anything may leave.
            Native::ViewSet(kind) => {
                let stored = if kind <= 6 {
                    self.truncated(inputs[3], None)
                } else {
                    self.to_float64(inputs[3])
                };
                let (base, at) = self.raw_element(inputs[1], inputs[2], kind, true);
                let (order, little) = self.byte_order(kind, inputs.get(4).copied());
                let mut operands = vec![base, at, stored];
                operands.extend(little);
                self.add(
                    Op::StoreRaw { kind, order },
                    operands,
                    Repr::None,
                    Type::Never,
                );
                self.effected = true;
                self.constant(UNDEFINED)
            }
        }
    }

    /// Whether `Array(length)` is made by generated code, and the layout to make it with.
    fn array_of_length(&self, argc: u32) -> Option<u32> {
        if argc != 1 || self.failed(Failed::INT32) || self.failed(Failed::BOUNDS) {
            return None;
        }
        self.engine
            .shapes
            .array_root_of(self.engine.realm.array_prototype)
            .map(crate::heap::arena::Id::raw)
    }

    /// Whether `Array(a, b, …)` is made by generated code, and the layout to make it with.
    fn array_of_elements(&self, argc: u32) -> Option<u32> {
        if argc == 1 || argc > LITERAL_ROOM {
            return None;
        }
        self.engine
            .shapes
            .array_root_of(self.engine.realm.array_prototype)
            .map(crate::heap::arena::Id::raw)
    }

    /// `new Array()` or `new Array(a, b, …)` made as a literal's array.
    fn new_array_of(&mut self, shape: u32, elements: &[NodeId]) -> NodeId {
        self.new_array_of_kind(shape, elements, kind::PACKED_SMI)
    }

    /// Whether an append at this site may meet a double run of doubles' own bits.
    fn appends_doubles(&self) -> bool {
        self.graph.raw_doubles
            && (self.site_classes() & kind::DOUBLE_CLASS != 0 || self.failed(Failed::SHAPE))
    }

    /// [`Builder::new_array_of`] beginning as a run of `kind`.
    fn new_array_of_kind(&mut self, shape: u32, elements: &[NodeId], kind: u8) -> NodeId {
        let capacity = (elements.len() as u32).max(PREALLOCATED_ELEMENTS);
        let slots = self.capacity(shape).slots();
        let array = self.from_window(
            Op::NewArray {
                shape,
                capacity,
                slots,
                kind,
                values: Box::default(),
            },
            Vec::new(),
        );
        for &value in elements {
            self.add(
                Op::AppendLiteral,
                vec![array, value],
                Repr::None,
                Type::Never,
            );
            self.runs_moved();
            self.kinds_widened(Some(value));
        }
        if !elements.is_empty() {
            self.effected = true;
        }
        self.known.exact(Held::Node(array), shape);
        array
    }

    /// `new Array(length)` of an integer made in place ([`Op::NewArrayOfLength`]).
    fn new_array_of_length(&mut self, shape: u32, length: NodeId, double: bool) -> NodeId {
        let length = self.to_int32(length);
        let slots = self.capacity(shape).slots();
        let array = self.guarded(
            Op::NewArrayOfLength {
                shape,
                slots,
                double,
                room: false,
            },
            vec![length],
            Repr::Tagged,
            Type::Object,
        );
        self.known.exact(Held::Node(array), shape);
        array
    }

    /// Whether `new Array(length)` here makes a double run, as the site's arrays became.
    fn site_makes_doubles(&self) -> bool {
        let classes = self.fb.dense_kind_at(self.at);
        classes & kind::DOUBLE_CLASS != 0 && classes & kind::VALUE_CLASS == 0
    }

    /// An object literal's object from the window where its fields fit the record.
    fn object_literal(&mut self, index: u32) -> NodeId {
        let line = self.fb.line(index as usize);
        let count = match self.code.constants.get(index as usize) {
            Some(Constant::Object { keys }) => keys.len(),
            _ => usize::MAX,
        };
        match line {
            Some(line)
                if line.learned == Learned::ObjectLiteral
                    && line.holder == self.engine.realm.object_prototype
                    && line.next.is_some()
                    && count <= usize::from(self.capacity(line.next.raw()).slots()) =>
            {
                let object = self.new_literal(line.next.raw());
                self.known.exact(Held::Node(object), line.next.raw());
                object
            }
            _ => {
                let call = RuntimeCall::NewObjectConst {
                    code: self.id.raw(),
                    index,
                };
                self.effect(Op::Runtime(call), Vec::new(), Repr::Tagged, Type::Object)
            }
        }
    }

    /// The constructor a `new` site always called, and what it makes, where compiled code can.
    ///
    /// An ordinary function or a base class without private methods, `prototype` its own object.
    fn known_constructor(&self) -> Option<Creation> {
        use crate::function::{ConstructorKind, FunctionKind};
        if self.failed(Failed::SHAPE) {
            return None;
        }
        let constructor = crate::heap::object::ObjectId::from_raw(self.fb.called_by(self.at)?);
        let crate::heap::object::ObjectData::Function { state, .. } =
            *self.engine.objects.try_get(constructor)?.data()
        else {
            return None;
        };
        let held = self.engine.functions.get(state);
        let derived = matches!(held.constructor, ConstructorKind::Derived);
        // A class with no constructor of its own and nothing to put on its instance is its parent's
        // construct with itself for `new.target` (`Builder::construct_known` follows the chain).
        let passes_through = matches!(held.constructor, ConstructorKind::DefaultDerived)
            && held.initializer.is_none()
            && !held.private_methods;
        if passes_through {
            let (constructor_shape, prototype_slot, prototype, shape) =
                self.engine.creation_facts_of(constructor)?;
            let fixed = self.engine.prototype_is_fixed(constructor);
            return Some(Creation {
                constructor,
                constructor_shape,
                prototype_slot,
                prototype,
                shape,
                private: Vec::new(),
                derived: true,
                empty: false,
                fixed,
            });
        }
        if matches!(held.constructor, ConstructorKind::ClassBase)
            && !matches!(held.kind, FunctionKind::Js { .. })
            && !held.private_methods
        {
            let (constructor_shape, prototype_slot, prototype, shape) =
                self.engine.creation_of(constructor)?;
            let fixed = self.engine.prototype_is_fixed(constructor);
            return Some(Creation {
                constructor,
                constructor_shape,
                prototype_slot,
                prototype,
                shape,
                private: Vec::new(),
                derived: false,
                empty: true,
                fixed,
            });
        }
        // A derived class's private methods go on what its `super()` answers, where its body
        // puts them ([`Builder::private_methods_in_place`]), so none are written here for it.
        if !matches!(held.kind, FunctionKind::Js { .. })
            || !matches!(
                held.constructor,
                ConstructorKind::Base | ConstructorKind::ClassBase | ConstructorKind::Derived
            )
        {
            return None;
        }
        // A derived class makes no object from its own layout, so none has to be settled for it.
        let (constructor_shape, prototype_slot, prototype, shape) = if derived {
            self.engine.creation_facts_of(constructor)?
        } else {
            self.engine.creation_of(constructor)?
        };
        let private = if held.private_methods && !derived {
            self.engine.private_method_additions(constructor, shape)?
        } else {
            Vec::new()
        };
        let fixed = self.engine.prototype_is_fixed(constructor);
        Some(Creation {
            constructor,
            constructor_shape,
            prototype_slot,
            prototype,
            shape,
            private,
            derived,
            empty: false,
            fixed,
        })
    }

    /// The initializer of a constant class, what [`Op::Initializer`] would read.
    ///
    /// Set once when the class is defined ([`Engine::set_initializer`]), before any constructing
    /// body.
    fn constant_initializer(&self, callee: NodeId) -> Option<u64> {
        let Op::Constant(bits) = self.graph.node(callee).op else {
            return None;
        };
        let value = Value::from_bits(bits);
        if !value.is_object() {
            return None;
        }
        let function = self
            .engine
            .objects
            .try_get(crate::heap::object::ObjectId::from_raw(value.as_handle()))?;
        let crate::heap::object::ObjectData::Function { state, .. } = *function.data() else {
            return None;
        };
        let initializer = self.engine.functions.get(state).initializer;
        Some(if initializer.is_none() {
            UNDEFINED
        } else {
            Value::object(initializer.raw()).bits()
        })
    }

    /// The check that `constructor.prototype` is the object the instance layout was made for.
    fn guard_prototype(&mut self, facts: &Creation, constructor: NodeId) {
        if !facts.fixed {
            self.guard_prototype_at(
                constructor,
                facts.constructor_shape.raw(),
                facts.prototype_slot,
                facts.prototype.raw(),
            );
        }
    }

    /// `new f(a, …)`, made in place, inlined, or the engine's construct.
    fn new_call(&mut self, argc: u32) -> Result<(), Refusal> {
        let at = self.frame.stack.len() - argc as usize - 1;
        let inputs: Vec<NodeId> = self.frame.stack.drain(at..).collect();
        // `new Array(length)`, the constructor checked to be the realm's own.
        let array =
            crate::heap::object::ObjectId::from_raw(self.fb.called_by(self.at).unwrap_or(u32::MAX));
        if array == self.engine.realm.array_constructor && !self.failed(Failed::SHAPE) {
            let length = self.array_of_length(argc);
            let elements = self.array_of_elements(argc);
            if length.is_some() || elements.is_some() {
                let expected = self.constant(Value::object(array.raw()).bits());
                let same = self.add(
                    Op::StrictEqual { content: false },
                    vec![inputs[0], expected],
                    Repr::Bool,
                    Type::Bool,
                );
                self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
                let made = match (length, elements) {
                    (Some(shape), _) => {
                        let double = self.site_makes_doubles();
                        self.new_array_of_length(shape, inputs[1], double)
                    }
                    (None, Some(shape)) => {
                        let kind = if self.graph.raw_doubles && self.site_makes_doubles() {
                            kind::PACKED_DOUBLE
                        } else {
                            kind::PACKED_SMI
                        };
                        let made = self.new_array_of_kind(shape, &inputs[1..], kind);
                        // And the room the site's arrays came to need ([`Code::room_at`]).
                        let room = self.fb.room_at(self.at) as u32;
                        if let Op::NewArray { capacity, .. } = &mut self.graph.node_mut(made).op {
                            *capacity = (*capacity).max(room);
                        }
                        made
                    }
                    (None, None) => unreachable!("one of the two was found"),
                };
                self.push(made);
                return Ok(());
            }
        }
        // `new Map()`, `new Set()`, `new WeakMap()` and `new WeakSet()`, the constructor checked to
        // be the realm's own.
        let called =
            crate::heap::object::ObjectId::from_raw(self.fb.called_by(self.at).unwrap_or(u32::MAX));
        // `new String(value)`, the constructor checked to be the realm's own, the wrapper made with
        // no constructor called ([`RuntimeCall::StringWrapper`]).
        if called.is_some()
            && called == self.engine.realm.string_constructor
            && argc == 1
            && !self.failed(Failed::SHAPE)
        {
            let expected = self.constant(Value::object(called.raw()).bits());
            let same = self.add(
                Op::StrictEqual { content: false },
                vec![inputs[0], expected],
                Repr::Bool,
                Type::Bool,
            );
            self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
            let made = self.effect(
                Op::Runtime(RuntimeCall::StringWrapper),
                vec![inputs[1]],
                Repr::Tagged,
                Type::Object,
            );
            self.push(made);
            self.known_after_a_call();
            return Ok(());
        }
        // `new Proxy(target, handler)`, the constructor checked to be the realm's own, the proxy made
        // without the general construct ([`RuntimeCall::NewProxy`]).
        if called.is_some()
            && called == self.engine.realm.proxy_constructor
            && argc == 2
            && !self.failed(Failed::SHAPE)
        {
            let expected = self.constant(Value::object(called.raw()).bits());
            let same = self.add(
                Op::StrictEqual { content: false },
                vec![inputs[0], expected],
                Repr::Bool,
                Type::Bool,
            );
            self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
            let made = self.effect(
                Op::Runtime(RuntimeCall::NewProxy),
                vec![inputs[1], inputs[2]],
                Repr::Tagged,
                Type::Object,
            );
            self.push(made);
            return Ok(());
        }
        let realm = &self.engine.realm;
        let collection = [
            (realm.map_constructor, rockjumper_jit::layout::TABLE_MAP),
            (realm.set_constructor, rockjumper_jit::layout::TABLE_SET),
            (
                realm.weak_map_constructor,
                rockjumper_jit::layout::TABLE_WEAK_MAP,
            ),
            (
                realm.weak_set_constructor,
                rockjumper_jit::layout::TABLE_WEAK_SET,
            ),
        ]
        .into_iter()
        .find_map(|(constructor, kind)| {
            (called.is_some() && called == constructor).then_some(kind)
        });
        if let Some(kind) = collection
            && argc <= 1
            && !self.failed(Failed::SHAPE)
        {
            let expected = self.constant(Value::object(called.raw()).bits());
            let same = self.add(
                Op::StrictEqual { content: false },
                vec![inputs[0], expected],
                Repr::Bool,
                Type::Bool,
            );
            self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
            let empty = |builder: &mut Self| {
                builder.add(
                    Op::Runtime(RuntimeCall::NewCollection { kind }),
                    Vec::new(),
                    Repr::Tagged,
                    Type::Object,
                )
            };
            // `new Set(items)` takes nothing from `undefined` or `null`, and anything else is the
            // constructor's own walk.
            let made = match inputs.get(1) {
                None => empty(self),
                Some(&items) if matches!(self.graph.node(items).op, Op::Constant(bits) if bits == UNDEFINED || bits == NULL) => {
                    empty(self)
                }
                Some(&items) => {
                    let nullish = self.add(Op::IsNullish, vec![items], Repr::Bool, Type::Bool);
                    self.two_ways(nullish, empty, |builder| {
                        builder.effect(
                            Op::Runtime(RuntimeCall::NewCollectionFrom { kind }),
                            vec![items],
                            Repr::Tagged,
                            Type::Object,
                        )
                    })
                }
            };
            self.push(made);
            return Ok(());
        }
        // `new Uint32Array(x)` and the other typed arrays, of the realm's own constructor, with up
        // to three arguments, its body without the general construct around it.
        if argc <= 3
            && called.is_some()
            && !self.failed(Failed::SHAPE)
            && let Some(which) = self.typed_constructor(called)
        {
            let expected = self.constant(Value::object(called.raw()).bits());
            let same = self.add(
                Op::StrictEqual { content: false },
                vec![inputs[0], expected],
                Repr::Bool,
                Type::Bool,
            );
            self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
            let made = if argc == 1 {
                self.effect(
                    Op::Runtime(RuntimeCall::NewTyped { which }),
                    vec![inputs[1]],
                    Repr::Tagged,
                    Type::Object,
                )
            } else {
                self.typed_made_for(which, expected, &inputs[1..])
            };
            self.push(made);
            return Ok(());
        }
        if let Some(facts) = self.known_constructor() {
            return self.construct_known(&facts, &inputs, argc);
        }
        let made = self.effect(Op::Construct { argc }, inputs, Repr::Tagged, Type::Object);
        self.push(made);
        Ok(())
    }

    /// Which of the realm's typed array constructors `function` is, by element kind.
    fn typed_constructor(&self, function: crate::heap::object::ObjectId) -> Option<u8> {
        self.engine
            .realm
            .typed_array_constructors
            .iter()
            .position(|&constructor| constructor == function)
            .map(|which| which as u8)
    }

    /// A typed array of kind `which` for `new.target`, from up to three of `args`, the rest
    /// undefined, as its constructor reads no more.
    fn typed_made_for(&mut self, which: u8, new_target: NodeId, args: &[NodeId]) -> NodeId {
        let mut inputs = Vec::with_capacity(4);
        inputs.push(new_target);
        inputs.extend(args.iter().take(3).copied());
        while inputs.len() < 4 {
            let undefined = self.constant(UNDEFINED);
            inputs.push(undefined);
        }
        let made = self.effect(
            Op::Runtime(RuntimeCall::ConstructTyped { which }),
            inputs,
            Repr::Tagged,
            Type::Object,
        );
        let key = self.held(made);
        self.known.objects.insert(key);
        made
    }

    /// `new` of a known constructor written out.
    ///
    /// The callee and its `prototype` checked, the object taken from the window.
    fn construct_known(
        &mut self,
        facts: &Creation,
        inputs: &[NodeId],
        argc: u32,
    ) -> Result<(), Refusal> {
        let callee = inputs[0];
        let constructor = self.constant(Value::object(facts.constructor.raw()).bits());
        let same = self.add(
            Op::StrictEqual { content: false },
            vec![callee, constructor],
            Repr::Bool,
            Type::Bool,
        );
        self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
        // A derived constructor makes no object, its `super()` does.
        if facts.derived {
            if let Some(answer) = self.construct_through(facts, inputs, argc)? {
                self.push(answer);
                return Ok(());
            }
            if let Some(body) = self.construct_target(facts.constructor.raw(), argc) {
                let at = self.frame.stack.len();
                let empty = self.constant(EMPTY_BITS);
                self.frame.stack.push(constructor);
                self.frame.stack.push(empty);
                self.frame.stack.extend_from_slice(&inputs[1..]);
                let (join, returns) =
                    self.inline_into(argc, body, None, Some(constructor), special::INLINED)?;
                self.after_inline(at, join, &returns);
                return Ok(());
            }
            // Called directly where it is not written out, its body entered with no `this` and
            // itself for `new.target` as the engine's construct enters it.
            let empty = self.constant(EMPTY_BITS);
            let mut call = Vec::with_capacity(inputs.len() + 1);
            call.push(constructor);
            call.push(empty);
            call.extend_from_slice(&inputs[1..]);
            let made = self.effect(Op::ConstructCall { argc }, call, Repr::Tagged, Type::Object);
            self.push(made);
            return Ok(());
        }
        self.guard_prototype(facts, constructor);
        let this = self.new_object(facts.shape.raw());
        // What is known of it, its layout and that it may grow, so the inlined constructor checks
        // neither before its first addition.
        let key = self.held(this);
        self.known.exact(key, facts.shape.raw());
        self.known.plain.insert(key);
        // A class whose supplied constructor runs nothing, the object is the answer.
        if facts.empty {
            self.push(this);
            return Ok(());
        }
        // A class's private methods, put on the fresh object as the engine's install puts them,
        // additions to an object nothing else has seen, which may grow and has no setter above it.
        for &(slot, to, method) in &facts.private {
            let method = self.constant(method.bits());
            let capacity = self.capacity(to.raw());
            let method = self.fitted(Some(to), method);
            self.add_field(slot, to.raw(), capacity, vec![this, method]);
            self.effected = true;
            self.known.exact(key, to.raw());
        }
        // The body inlined from the stack the interpreter's `New` leaves, for a construct frame.
        if let Some(body) = self.construct_target(facts.constructor.raw(), argc) {
            let at = self.frame.stack.len();
            self.frame.stack.push(constructor);
            self.frame.stack.push(this);
            self.frame.stack.extend_from_slice(&inputs[1..]);
            let (join, returns) =
                self.inline_into(argc, body, None, Some(constructor), special::INLINED)?;
            self.after_inline(at, join, &returns);
            // A constructor that never returns leaves no answer, and nothing after it is reached.
            if returns.is_empty() {
                return Ok(());
            }
            let value = self.pop();
            let answer = if self.graph.node(value).ty == Type::Object {
                value
            } else if matches!(self.graph.node(value).op, Op::Constant(bits) if bits == UNDEFINED) {
                this
            } else {
                self.add(
                    Op::ConstructAnswer,
                    vec![value, this],
                    Repr::Tagged,
                    Type::Object,
                )
            };
            self.push(answer);
            return Ok(());
        }
        let mut call = Vec::with_capacity(inputs.len() + 1);
        call.push(constructor);
        call.push(this);
        call.extend_from_slice(&inputs[1..]);
        let answer = self.effect(Op::ConstructCall { argc }, call, Repr::Tagged, Type::Any);
        let made = self.add(
            Op::ConstructAnswer,
            vec![answer, this],
            Repr::Tagged,
            Type::Object,
        );
        self.push(made);
        Ok(())
    }

    /// `new` of a class with no constructor, written as its parent's construct.
    ///
    /// The chain is followed past every such class to a base constructor or a derived one.
    fn construct_through(
        &mut self,
        facts: &Creation,
        inputs: &[NodeId],
        argc: u32,
    ) -> Result<Option<NodeId>, Refusal> {
        use crate::function::{ConstructorKind, FunctionKind};
        let kind_of = |engine: super::view::View<'_>, function: crate::heap::object::ObjectId| {
            let crate::heap::object::ObjectData::Function { state, .. } =
                *engine.objects.try_get(function)?.data()
            else {
                return None;
            };
            let held = engine.functions.get(state);
            Some((
                held.constructor,
                matches!(held.kind, FunctionKind::Js { .. }),
                held.initializer.is_none() && !held.private_methods,
            ))
        };
        if !matches!(
            kind_of(self.engine, facts.constructor),
            Some((ConstructorKind::DefaultDerived, _, _))
        ) {
            return Ok(None);
        }
        let chain = self.inline.as_ref().map_or(0, |inline| inline.chain.len());
        let deep = chain >= inline_depth_small() || self.no_inline();
        let target = self.constant(Value::object(facts.constructor.raw()).bits());
        self.guard_shape(
            target,
            self.engine.objects.get(facts.constructor).shape.raw(),
        );
        let parent = self.engine.ordinary_prototype_of(facts.constructor);
        let parent = match self.ending(parent) {
            Some(Ends::Body(parent)) => parent,
            // The chain ends at a base class that runs nothing, so the object made for the class is
            // the whole construct.
            Some(Ends::Empty(_)) => {
                if facts.shape.is_none() {
                    return Ok(None);
                }
                self.guard_prototype(facts, target);
                let object = self.new_object(facts.shape.raw());
                let key = self.held(object);
                self.known.exact(key, facts.shape.raw());
                self.known.plain.insert(key);
                return Ok(Some(object));
            }
            Some(Ends::Array) => return Ok(self.array_made_for(target, &inputs[1..])),
            Some(Ends::Object) => return Ok(self.object_made_for(target)),
            Some(Ends::Typed(which)) => {
                return Ok(Some(self.typed_made_for(which, target, &inputs[1..])));
            }
            None => return Ok(None),
        };
        let crate::heap::object::ObjectData::Function { state, .. } =
            *self.engine.objects.get(parent).data()
        else {
            return Ok(None);
        };
        let record = self.engine.functions.get(state);
        let derived = matches!(record.constructor, ConstructorKind::Derived);
        if record.private_methods {
            return Ok(None);
        }
        let Some(body) = self.plain_body(parent.raw()) else {
            return Ok(None);
        };
        let direct = deep || !self.fits_as(body, argc, true);
        let receiver = if derived {
            self.constant(EMPTY_BITS)
        } else {
            if facts.shape.is_none() {
                return Ok(None);
            }
            self.guard_prototype(facts, target);
            let object = self.new_object(facts.shape.raw());
            let key = self.held(object);
            self.known.exact(key, facts.shape.raw());
            self.known.plain.insert(key);
            object
        };
        let parent = self.constant(Value::object(parent.raw()).bits());
        // Not written out, the parent's body is called for the class as a `super()` calls it,
        // rather than the engine's construct walking the chain on every `new`.
        if direct {
            let mut call = Vec::with_capacity(inputs.len() + 2);
            call.push(parent);
            call.push(receiver);
            call.extend_from_slice(&inputs[1..]);
            call.push(target);
            let value = self.effect(Op::ConstructFor { argc }, call, Repr::Tagged, Type::Any);
            return Ok(Some(if derived {
                value
            } else {
                self.add(
                    Op::ConstructAnswer,
                    vec![value, receiver],
                    Repr::Tagged,
                    Type::Object,
                )
            }));
        }
        let at = self.frame.stack.len();
        self.frame.stack.push(parent);
        self.frame.stack.push(receiver);
        self.frame.stack.extend_from_slice(&inputs[1..]);
        let (join, returns) = self.inline_into(argc, body, None, Some(target), special::INLINED)?;
        self.after_inline(at, join, &returns);
        // A constructor that never returns leaves no answer, and the receiver stands for it on a
        // way nothing reaches.
        if returns.is_empty() {
            return Ok(Some(receiver));
        }
        let value = self.pop();
        Ok(Some(
            if derived || self.graph.node(value).ty == Type::Object {
                value
            } else if matches!(self.graph.node(value).op, Op::Constant(bits) if bits == UNDEFINED) {
                receiver
            } else {
                self.add(
                    Op::ConstructAnswer,
                    vec![value, receiver],
                    Repr::Tagged,
                    Type::Object,
                )
            },
        ))
    }

    /// The body of the constructor a `new` site always called, where it may be inlined.
    fn construct_target(&self, constructor: u32, argc: u32) -> Option<CodeId> {
        let chain = self.inline.as_ref().map_or(0, |inline| inline.chain.len());
        if chain >= inline_depth_small() || self.no_inline() {
            return None;
        }
        if !matches!(decode(self.code.instrs[self.at as usize]).last(), Some(Micro::New { argc: last }) if *last == argc)
            && !matches!(
                decode(self.code.instrs[self.at as usize]).last(),
                Some(Micro::NewSpread)
            )
        {
            return None;
        }
        let body = self.plain_body(constructor)?;
        self.fits_as(body, argc, true).then_some(body)
    }

    /// A derived constructor's `this` where read, checked not to be the hole.
    fn bound_this(&mut self, this: NodeId) -> Result<NodeId, Refusal> {
        if matches!(self.graph.node(this).op, Op::Constant(bits) if bits == EMPTY_BITS) {
            refuse!("`this` before `super()`");
        }
        if self.is_object(this) {
            return Ok(this);
        }
        self.guarded(Op::CheckNotHole, vec![this], Repr::None, Type::Never);
        let key = self.held(this);
        self.known.objects.insert(key);
        Ok(this)
    }

    /// What a derived constructor answers, an object it returns, or its bound `this`.
    ///
    /// A value not proved an object is bet to be one.
    fn derived_answer(&mut self, value: NodeId) -> Result<NodeId, Refusal> {
        if self.graph.node(value).ty == Type::Object || self.is_object(value) {
            return Ok(value);
        }
        if !matches!(self.graph.node(value).op, Op::Constant(bits) if bits == UNDEFINED) {
            if self.failed(Failed::SHAPE) {
                refuse!("a derived constructor that returned what was not an object");
            }
            self.guard_object(value);
            return Ok(value);
        }
        let Some(at) = self.uses.this else {
            // A `this` kept in a scope is read there, as the interpreter's `derived_this` reads
            // it, from a scope the body opened itself.
            let Some((place, index)) = self.this_slot else {
                refuse!("a derived constructor that never binds `this`")
            };
            let Some(&scope) = self.frame.pushed.get(place) else {
                refuse!("a derived constructor that answers outside the scope of its `this`")
            };
            let values = self.scope_values(scope);
            let this = self.add(
                Op::ScopeVar { index },
                vec![values],
                Repr::Tagged,
                Type::Any,
            );
            return self.bound_this(this);
        };
        let this = self.frame.special[at];
        self.bound_this(this)
    }

    /// A call of `written` arguments, by the most direct way the site's feedback allows.
    fn call(&mut self, written: u32) -> Result<(), Refusal> {
        let at = self.frame.stack.len() - written as usize - 2;
        let argc = match self.intrinsic_callee(at) {
            // `%Call(f, this, …)` of a twin, unwrapped as `f.call(t, …)` so `f` can be inlined.
            Some(crate::builtins::twins::CALL) if written >= 2 => {
                self.frame.stack.drain(at..at + 2);
                written - 2
            }
            // Any other engine operation, what its native does, where a bet makes it that
            // (`Builder::reduce_intrinsic`), and its native run directly where none does.
            Some(id) => {
                let inputs: Vec<NodeId> = self.frame.stack.drain(at..).collect();
                let answer = if let Some(answer) = self.reduce_intrinsic(id, &inputs) {
                    answer
                } else {
                    let function = self.engine.realm.privileged_natives[id as usize];
                    let (native, realm) = self
                        .native_of(function)
                        .ok_or("an engine operation that is not a native")?;
                    self.effect(
                        Op::CallNative {
                            native,
                            function: function.raw(),
                            realm,
                            argc: written,
                        },
                        inputs[1..].to_vec(),
                        Repr::Tagged,
                        Type::Any,
                    )
                };
                self.push(answer);
                return Ok(());
            }
            None => {
                let unwrapped = self
                    .unwrap_function_call(written)
                    .or_else(|| {
                        let argc = self.unwrap_bound_call(written)?;
                        Some(self.unwrap_uncurried(argc).unwrap_or(argc))
                    })
                    .or_else(|| self.unwrap_apply(written));
                if unwrapped.is_none() && self.split_by_layout(written)? {
                    return Ok(());
                }
                if unwrapped.is_none() && self.inline_twin(written)? {
                    return Ok(());
                }
                unwrapped.unwrap_or(written)
            }
        };
        // A read-only `arguments` goes into no call but `slice`'s, any other hands the body back,
        // whose next compile makes the object ([`arguments_read_only`]).
        let at = self.frame.stack.len() - argc as usize - 2;
        if self.frame.stack[at + 1..]
            .iter()
            .any(|&value| self.unmade(value))
            && self.sliced_from(argc, &self.frame.stack[at..]).is_none()
        {
            self.guarded(Op::SoftDeopt, Vec::new(), Repr::None, Type::Never);
            self.frame.stack.truncate(at);
            let undefined = self.constant(UNDEFINED);
            self.push(undefined);
            return Ok(());
        }
        let argc = self.unbind_call(argc);
        if argc == 0
            && let Some(answer) = self.view_getter_call()
        {
            self.push(answer);
            return Ok(());
        }
        if argc == 0 && self.split_array_iteration() {
            return Ok(());
        }
        let targets = self.inline_targets(written, argc);
        let root = self
            .inline
            .as_ref()
            .map_or(self.id, |inline| inline.chain[0])
            .raw();
        if super::reporting() && matches!(targets, Inlining::None | Inlining::Leave) {
            self.note_missed(root, &targets, argc);
        }
        if inline_tracing(root) {
            if !super::plan::plans_only() {
                self.trace_inline(&targets, argc);
            } else if matches!(targets, Inlining::None | Inlining::Leave) {
                // The calls a compile leaves, in numbers only, cheap enough not to move the race.
                let seen = self.fb.callees_at(self.at);
                let callee = self.frame.stack[self.frame.stack.len() - argc as usize - 2];
                let known = match self.graph.node(callee).op {
                    Op::Constant(bits) if Value::from_bits(bits).is_object() => {
                        self.plain_body(Value::from_bits(bits).as_handle())
                    }
                    _ => None,
                };
                let body = known.or_else(|| seen.first().and_then(|&id| self.plain_body(id)));
                let decides = body.and_then(|code| {
                    self.plan_node
                        .and_then(|node| self.plan.decides(node, self.at, code))
                });
                let shape = matches!(decode(self.code.instrs[self.at as usize]).last(), Some(Micro::Call { argc: last }) if *last == written);
                let why = seen.first().map(|&id| {
                    match self
                        .engine
                        .objects
                        .try_get(crate::heap::object::ObjectId::from_raw(id))
                        .map(super::super::heap::object::Object::data)
                    {
                        None => "no object".to_string(),
                        Some(crate::heap::object::ObjectData::Function { state, .. }) => {
                            let held = self.engine.functions.get(*state);
                            let kind = match held.kind {
                                crate::function::FunctionKind::Js { .. } => "bytecode",
                                crate::function::FunctionKind::Native { .. } => "native",
                                crate::function::FunctionKind::Bound { .. } => "bound",
                            };
                            format!(
                                "{kind}, realm {} of {}",
                                held.realm, self.engine.realm_index
                            )
                        }
                        Some(_) => "not a function".to_string(),
                    }
                });
                super::plan::trace(format!(
                    "[left] #{root} in #{} pc {} {targets:?} seen {} {why:?} sure {} known {:?} body {:?} node {:?} decides {decides:?} fits {:?} call {shape} count {:?}",
                    self.id.raw(),
                    self.at,
                    seen.len(),
                    self.fb.called_by(self.at).is_some(),
                    known.map(CodeId::raw),
                    body.map(CodeId::raw),
                    self.plan_node,
                    body.map(|code| self.fits(code, argc)),
                    self.code.call_count(self.at)
                ));
            }
        }
        match targets {
            Inlining::One(callee) => return self.inline_call(argc, callee),
            Inlining::Many { targets, every } => {
                return self.inline_polymorphic(argc, &targets, every);
            }
            Inlining::None => {}
            // What follows a hand-back is never reached, no call is built behind it.
            Inlining::Leave => {
                self.guarded(Op::SoftDeopt, Vec::new(), Repr::None, Type::Never);
                let at = self.frame.stack.len() - argc as usize - 2;
                self.frame.stack.truncate(at);
                let undefined = self.constant(UNDEFINED);
                self.push(undefined);
                return Ok(());
            }
        }
        let at = self.frame.stack.len() - argc as usize - 2;
        // Checked while the call's operands are still the frame's, a hand-back runs the call.
        let body = self.one_body_called(self.frame.stack[at]);
        if let Some(body) = body {
            self.guarded(
                Op::CheckCode { code: body.raw() },
                vec![self.frame.stack[at]],
                Repr::None,
                Type::Never,
            );
        }
        let inputs: Vec<NodeId> = self.frame.stack.drain(at..).collect();
        if let Some(answer) = self
            .apply_array(argc, &inputs)
            .or_else(|| self.bind_closure(argc, &inputs))
            .or_else(|| self.arguments_slice(argc, &inputs))
            .or_else(|| self.object_create(argc, &inputs))
            .or_else(|| self.prototype_of_known(argc, &inputs))
        {
            self.push(answer);
            return Ok(());
        }
        // A callee made the call it stands for was read by no name of its own.
        let named = if self.rewritten.is_some() {
            None
        } else {
            self.named.get(&inputs[0]).copied()
        };
        // A copy `slice` makes is the realm's plain array only while its species stands, which the
        // body then depends on.
        let known = self
            .known_native(argc, named, inputs.get(2).copied())
            .filter(|(native, _)| {
                !matches!(native, Native::ArraySlice(_) | Native::ArraySlicePrefix(_))
                    || self.array_species_untouched()
            })
            .filter(|(native, _)| !matches!(native, Native::ParseInt) || self.radix_ten(&inputs));
        let fast = if known.is_none() {
            self.fast_host_call(&inputs, argc)
        } else {
            None
        };
        let fast = if known.is_none() && fast.is_none() {
            self.direct_wasm(&inputs, argc)
        } else {
            fast
        };
        let answer = match (known, fast) {
            (Some((native, callee)), _) => self.call_native(native, callee, &inputs),
            (None, Some(answer)) => answer,
            (None, None) => match self.direct_spec() {
                // A host function described by a spec, entered directly.
                Some(DirectSpec {
                    spec,
                    brand,
                    function,
                    realm,
                }) => {
                    self.same_callee(inputs[0], function);
                    let mut operands = Vec::with_capacity(inputs.len());
                    if let Some((brand, depth)) = brand {
                        let object = self.is_object(inputs[1]);
                        operands.push(self.guarded(
                            Op::HostWord {
                                brand,
                                depth,
                                object,
                            },
                            vec![inputs[1]],
                            Repr::Address,
                            Type::Any,
                        ));
                    }
                    operands.extend_from_slice(&inputs[1..]);
                    let call = Op::CallSpec {
                        spec,
                        function,
                        realm,
                        argc,
                        receiver: brand.is_some(),
                    };
                    self.effect(call, operands, Repr::Tagged, Type::Any)
                }
                None => match self.direct_native() {
                    // A built-in entered directly, the callee checked to be the one the site has
                    // always called, and its native run without the general call.
                    Some((native, function, realm)) => {
                        self.same_callee(inputs[0], function);
                        // `splice` as a statement makes no array of what it removes.
                        let dropping: crate::function::NativeFn =
                            crate::builtins::array::splice_dropped;
                        let native = if function == self.engine.realm.array_splice.raw()
                            && self.answer_dropped()
                        {
                            dropping as *const () as usize as u64
                        } else {
                            native
                        };
                        self.effect(
                            Op::CallNative {
                                native,
                                function,
                                realm,
                                argc,
                            },
                            inputs[1..].to_vec(),
                            Repr::Tagged,
                            Type::Any,
                        )
                    }
                    None => self.call_left(inputs, argc, body),
                },
            },
        };
        self.push(answer);
        Ok(())
    }

    /// `GetSuperConstructor`, read behind a check of the function's layout.
    fn super_constructor(&mut self) {
        let function = *self
            .frame
            .stack
            .last()
            .expect("the function a `super()` is written in");
        let parent = match self.graph.node(function).op {
            Op::Constant(bits) if Value::from_bits(bits).is_object() => {
                let known =
                    crate::heap::object::ObjectId::from_raw(Value::from_bits(bits).as_handle());
                let shape = self.engine.objects.get(known).shape;
                self.guard_shape(function, shape.raw());
                let parent = self.engine.ordinary_prototype_of(known);
                self.constant(if parent.is_none() {
                    NULL
                } else {
                    Value::object(parent.raw()).bits()
                })
            }
            // The parent is in the callee's layout, so the checked layout makes it a constant.
            _ if function == self.frame.special[CALLEE]
                && let Some(known) = self.requested
                && !self.failed(Failed::SHAPE) =>
            {
                let shape = self.engine.objects.get(known).shape;
                self.guard_shape(function, shape.raw());
                let parent = self.engine.ordinary_prototype_of(known);
                self.constant(if parent.is_none() {
                    NULL
                } else {
                    Value::object(parent.raw()).bits()
                })
            }
            _ => self.effect(
                Op::Runtime(RuntimeCall::SuperConstructor),
                vec![function],
                Repr::Tagged,
                Type::Any,
            ),
        };
        self.push(parent);
    }

    /// `super(…)`, the parent inlined where known and it fits, else the engine's construct.
    ///
    /// Binding `this` and making the fields are the instructions after.
    fn super_call(&mut self, argc: u32) -> Result<(), Refusal> {
        let new_target = self.pop();
        let at = self.frame.stack.len() - argc as usize - 1;
        let (parent, function) = (self.frame.stack[at], self.frame.stack[at - 1]);
        let new_target = self.own_new_target(parent, new_target, function);
        let instance = if let Some(instance) = self.super_in_place(argc, at, parent, new_target)? {
            instance
        } else {
            let inputs: Vec<NodeId> = self.frame.stack.drain(at..).collect();
            let mut call = vec![inputs[0], new_target];
            call.extend_from_slice(&inputs[1..]);
            self.effect(
                Op::SuperConstruct { argc },
                call,
                Repr::Tagged,
                Type::Object,
            )
        };
        let key = self.held(instance);
        self.known.objects.insert(key);
        self.push(instance);
        Ok(())
    }

    /// `super(...list)`, a `super(…)` of the list's elements where they are known, else the
    /// engine's construct with the list.
    fn super_call_spread(&mut self) -> Result<(), Refusal> {
        let new_target = self.pop();
        if let Some(argc) = self.spread_in_place() {
            self.push(new_target);
            return self.super_call(argc);
        }
        let array = self.pop();
        let parent = self.pop();
        let instance = self.effect(
            Op::Runtime(RuntimeCall::SuperConstructSpread),
            vec![parent, array, new_target],
            Repr::Tagged,
            Type::Object,
        );
        let key = self.held(instance);
        self.known.objects.insert(key);
        self.push(instance);
        Ok(())
    }

    /// The instance on top bound as the derived constructor's `this`.
    fn bind_this(&mut self) -> Result<(), Refusal> {
        let Some(this_at) = self.uses.this else {
            refuse!("`super()` with nowhere to bind `this`")
        };
        if self.is_object(self.frame.special[this_at]) {
            refuse!("a second `super()`");
        }
        self.frame.special[this_at] = *self
            .frame
            .stack
            .last()
            .expect("the instance a `super()` made");
        Ok(())
    }

    /// The running function's home object, a constant where the callee is one.
    fn home(&mut self) -> NodeId {
        let callee = self.frame.special[CALLEE];
        if let Op::Constant(bits) = self.graph.node(callee).op
            && Value::from_bits(bits).is_object()
        {
            let home = self.engine.home_of(crate::heap::object::ObjectId::from_raw(
                Value::from_bits(bits).as_handle(),
            ));
            return self.constant(if home.is_none() {
                UNDEFINED
            } else {
                Value::object(home.raw()).bits()
            });
        }
        self.add(
            Op::Runtime(RuntimeCall::Home),
            vec![callee],
            Repr::Tagged,
            Type::Any,
        )
    }

    /// The parent of a `super()` inlined, a constant constructor whose body fits.
    ///
    /// The parent's words end with [`special::SUPER`], so a hand-back runs it to its end.
    fn super_in_place(
        &mut self,
        argc: u32,
        at: usize,
        parent: NodeId,
        new_target: NodeId,
    ) -> Result<Option<NodeId>, Refusal> {
        use crate::function::{ConstructorKind, FunctionKind};
        let chain = self.inline.as_ref().map_or(0, |inline| inline.chain.len());
        let deep = chain >= inline_depth_small() || self.no_inline();
        let Op::Constant(bits) = self.graph.node(parent).op else {
            return Ok(None);
        };
        let held = Value::from_bits(bits);
        if !held.is_object() {
            return Ok(None);
        }
        let function = match self.ending(crate::heap::object::ObjectId::from_raw(held.as_handle()))
        {
            Some(Ends::Body(function)) => function,
            // A base class that runs nothing answers with the object made for `new.target`.
            Some(Ends::Empty(base)) => {
                let object = match self.made_for(new_target) {
                    Some(object) => object,
                    None => self.this_made_for(base, new_target),
                };
                // The parent and its arguments are spent, as an inlined parent's return spends
                // them.
                self.frame.stack.truncate(at);
                return Ok(Some(object));
            }
            Some(Ends::Array) => {
                let args: Vec<NodeId> = self.frame.stack[at + 1..].to_vec();
                let Some(array) = self.array_made_for(new_target, &args) else {
                    return Ok(None);
                };
                self.frame.stack.truncate(at);
                return Ok(Some(array));
            }
            Some(Ends::Typed(which)) => {
                let args: Vec<NodeId> = self.frame.stack[at + 1..].to_vec();
                let made = self.typed_made_for(which, new_target, &args);
                self.frame.stack.truncate(at);
                return Ok(Some(made));
            }
            Some(Ends::Object) => {
                let object = if let Some(object) = self.object_made_for(new_target) {
                    object
                } else {
                    let value = match self.frame.stack.get(at + 1) {
                        Some(&value) => value,
                        None => self.constant(UNDEFINED),
                    };
                    let function = self.engine.realm.object_constructor.raw();
                    let object = self.effect(
                        Op::Runtime(RuntimeCall::ObjectFor { function }),
                        vec![new_target, value],
                        Repr::Tagged,
                        Type::Object,
                    );
                    let key = self.held(object);
                    self.known.objects.insert(key);
                    object
                };
                self.frame.stack.truncate(at);
                return Ok(Some(object));
            }
            None => return Ok(None),
        };
        // The parent written out is the one the chain ends at.
        let parent = self.constant(Value::object(function.raw()).bits());
        self.frame.stack[at] = parent;
        let crate::heap::object::ObjectData::Function { state, .. } =
            *self.engine.objects.get(function).data()
        else {
            return Ok(None);
        };
        let record = self.engine.functions.get(state);
        let derived = match record.constructor {
            ConstructorKind::Base | ConstructorKind::ClassBase => false,
            ConstructorKind::Derived => true,
            _ => return Ok(None),
        };
        // A derived body puts its class's private methods on its `super()` answer itself.
        if !matches!(record.kind, FunctionKind::Js { .. }) || (record.private_methods && !derived) {
            return Ok(None);
        }
        let Some(body) = self.plain_body(function.raw()) else {
            return Ok(None);
        };
        // Called directly where it is not written out.
        if deep || !self.fits_as(body, argc, true) {
            return Ok(Some(
                self.super_called(argc, at, parent, function, derived, new_target),
            ));
        }
        let receiver = if derived {
            self.constant(EMPTY_BITS)
        } else {
            self.this_made_for(function, new_target)
        };
        self.frame.stack.insert(at + 1, receiver);
        let (join, returns) =
            self.inline_into(argc, body, None, Some(new_target), special::SUPER)?;
        self.after_inline(at, join, &returns);
        // As a constructor's, a parent that never returns leaves no answer.
        if returns.is_empty() {
            return Ok(Some(receiver));
        }
        let value = self.pop();
        let answer = if derived || self.graph.node(value).ty == Type::Object {
            value
        } else if matches!(self.graph.node(value).op, Op::Constant(bits) if bits == UNDEFINED) {
            receiver
        } else {
            self.add(
                Op::ConstructAnswer,
                vec![value, receiver],
                Repr::Tagged,
                Type::Object,
            )
        };
        Ok(Some(answer))
    }

    /// Where constructing a constant constructor ends, past classes that only forward.
    fn ending(&mut self, mut function: crate::heap::object::ObjectId) -> Option<Ends> {
        use crate::function::{ConstructorKind, FunctionKind};
        for _ in 0..16 {
            // A built-in at the chain's end, `Object` makes the object `new.target` names and runs
            // nothing (`OrdinaryCreateFromConstructor`), and `Array` makes an array for it.
            if function == self.engine.realm.object_constructor {
                return Some(Ends::Object);
            }
            if function == self.engine.realm.array_constructor {
                return Some(Ends::Array);
            }
            if let Some(which) = self.typed_constructor(function) {
                return Some(Ends::Typed(which));
            }
            let crate::heap::object::ObjectData::Function { state, .. } =
                *self.engine.objects.try_get(function)?.data()
            else {
                return None;
            };
            let held = self.engine.functions.get(state);
            let js = matches!(held.kind, FunctionKind::Js { .. });
            if held.private_methods {
                return None;
            }
            match held.constructor {
                ConstructorKind::DefaultDerived if held.initializer.is_none() => {
                    let constant = self.constant(Value::object(function.raw()).bits());
                    self.guard_shape(constant, self.engine.objects.get(function).shape.raw());
                    function = self.engine.ordinary_prototype_of(function);
                }
                ConstructorKind::ClassBase if !js => return Some(Ends::Empty(function)),
                ConstructorKind::Base | ConstructorKind::ClassBase | ConstructorKind::Derived
                    if js =>
                {
                    return Some(Ends::Body(function));
                }
                _ => return None,
            }
        }
        None
    }

    /// A parent run by a direct call for `new.target` ([`Op::ConstructFor`]).
    fn super_called(
        &mut self,
        argc: u32,
        at: usize,
        parent: NodeId,
        function: crate::heap::object::ObjectId,
        derived: bool,
        new_target: NodeId,
    ) -> NodeId {
        let receiver = if derived {
            self.constant(EMPTY_BITS)
        } else {
            self.this_made_for(function, new_target)
        };
        let arguments: Vec<NodeId> = self.frame.stack.drain(at + 1..).collect();
        self.frame.stack.truncate(at);
        let mut inputs = Vec::with_capacity(arguments.len() + 3);
        inputs.push(parent);
        inputs.push(receiver);
        inputs.extend(arguments);
        inputs.push(new_target);
        let value = self.effect(Op::ConstructFor { argc }, inputs, Repr::Tagged, Type::Any);
        if derived {
            value
        } else {
            self.add(
                Op::ConstructAnswer,
                vec![value, receiver],
                Repr::Tagged,
                Type::Object,
            )
        }
    }

    /// The object base constructor `function` runs on for `new_target`.
    fn this_made_for(
        &mut self,
        function: crate::heap::object::ObjectId,
        new_target: NodeId,
    ) -> NodeId {
        if let Some(object) = self.made_for(new_target) {
            return object;
        }
        let object = self.effect(
            Op::Runtime(RuntimeCall::ThisFor {
                function: function.raw(),
            }),
            vec![new_target],
            Repr::Tagged,
            Type::Object,
        );
        let key = self.held(object);
        self.known.objects.insert(key);
        object
    }

    /// `new.target` is the class itself where this `super()` met nothing else.
    fn own_new_target(&mut self, parent: NodeId, new_target: NodeId, callee: NodeId) -> NodeId {
        let constant =
            |builder: &Self, node: NodeId| matches!(builder.graph.node(node).op, Op::Constant(_));
        if constant(self, new_target)
            || !constant(self, parent)
            || self.fb.saw(self.at, Code::SAW_OTHER)
            || self.failed(Failed::SHAPE)
        {
            return new_target;
        }
        // The class itself, the callee where the body is built for it, else the function the
        // compile was asked for.
        let class = if constant(self, callee) {
            callee
        } else if let Some(function) = self.requested {
            self.constant(Value::object(function.raw()).bits())
        } else {
            return new_target;
        };
        let same = self.add(
            Op::StrictEqual { content: false },
            vec![new_target, class],
            Repr::Bool,
            Type::Bool,
        );
        self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
        self.frame.special[NEW_TARGET] = class;
        class
    }

    /// The array `Array` makes for a constant `new.target`.
    fn array_made_for(&mut self, new_target: NodeId, args: &[NodeId]) -> Option<NodeId> {
        let Op::Constant(target) = self.graph.node(new_target).op else {
            return None;
        };
        let target = crate::heap::object::ObjectId::from_raw(Value::from_bits(target).as_handle());
        let (target_shape, prototype_slot, prototype) =
            self.engine.prototype_of_constructor(target)?;
        let shape = self.engine.shapes.array_root_of(prototype)?.raw();
        let by_length =
            args.len() == 1 && !self.failed(Failed::INT32) && !self.failed(Failed::BOUNDS);
        if !by_length && (args.len() == 1 || args.len() > LITERAL_ROOM as usize) {
            return None;
        }
        self.guard_prototype_at(
            new_target,
            target_shape.raw(),
            prototype_slot,
            prototype.raw(),
        );
        Some(if by_length {
            self.new_array_of_length(shape, args[0], false)
        } else {
            self.new_array_of(shape, args)
        })
    }

    /// The object `Object` makes for a constant `new.target`.
    fn object_made_for(&mut self, new_target: NodeId) -> Option<NodeId> {
        let Op::Constant(target) = self.graph.node(new_target).op else {
            return None;
        };
        let target = crate::heap::object::ObjectId::from_raw(Value::from_bits(target).as_handle());
        let (target_shape, prototype_slot, prototype) =
            self.engine.prototype_of_constructor(target)?;
        let shape = self
            .engine
            .shapes
            .root_of(prototype, crate::heap::object::capacity::ORDINARY)?
            .raw();
        self.guard_prototype_at(
            new_target,
            target_shape.raw(),
            prototype_slot,
            prototype.raw(),
        );
        let object = self.new_object(shape);
        let key = self.held(object);
        self.known.exact(key, shape);
        self.known.plain.insert(key);
        Some(object)
    }

    /// The object a base class makes for a constant `new.target`, behind layout checks.
    fn made_for(&mut self, new_target: NodeId) -> Option<NodeId> {
        let Op::Constant(target) = self.graph.node(new_target).op else {
            return None;
        };
        let target = crate::heap::object::ObjectId::from_raw(Value::from_bits(target).as_handle());
        let (target_shape, prototype_slot, prototype, shape) = self.engine.creation_of(target)?;
        self.guard_prototype_at(
            new_target,
            target_shape.raw(),
            prototype_slot,
            prototype.raw(),
        );
        let object = self.new_object(shape.raw());
        let key = self.held(object);
        self.known.exact(key, shape.raw());
        self.known.plain.insert(key);
        Some(object)
    }

    /// The field initializer of a known class written out on its `super()` answer, as a call the
    /// plan inlines, where the class puts no private methods on it. Its answer is dropped and the
    /// instance stays on the stack, which a hand-back keeps too ([`special::INITIALIZER`]).
    ///
    /// A base class's constructor calls its initializer at a call site of its own, which is
    /// inlined as any call is.
    fn inline_initializer(&mut self, callee: NodeId, instance: NodeId) -> Result<bool, Refusal> {
        let Op::Constant(bits) = self.graph.node(callee).op else {
            return Ok(false);
        };
        let held = Value::from_bits(bits);
        if !held.is_object() {
            return Ok(false);
        }
        let crate::heap::object::ObjectData::Function { state, .. } = *self
            .engine
            .objects
            .get(crate::heap::object::ObjectId::from_raw(held.as_handle()))
            .data()
        else {
            return Ok(false);
        };
        let class = self.engine.functions.get(state);
        if class.private_methods || class.initializer.is_none() {
            return Ok(false);
        }
        let initializer = Value::object(class.initializer.raw());
        let Some(code) = self.engine.code_of_function(initializer) else {
            return Ok(false);
        };
        let chain = self.inline.as_ref().map_or(0, |inline| inline.chain.len());
        if chain >= inline_depth_small() || self.effected || self.no_inline() || !self.fits(code, 0)
        {
            return Ok(false);
        }
        // The instance kept under the call's operands, the initializer and its receiver.
        self.push(instance);
        let function = self.constant(initializer.bits());
        self.push(function);
        self.push(instance);
        let at = self.frame.stack.len() - 2;
        let (join, returns) = self.inline_into(0, code, None, None, special::INITIALIZER)?;
        let answered = !returns.is_empty();
        self.after_inline(at, join, &returns);
        if answered {
            self.pop();
        }
        Ok(true)
    }

    /// A known class's private methods put on its `super()` answer where the base made it in
    /// place, its layout known and nothing else having seen it, as a base class's `new` puts them
    /// on its object, and then its field initializer called.
    ///
    /// Where a method's addition has no layout yet, or a member is an accessor, the engine's
    /// install runs ([`Engine::private_method_additions`]).
    fn private_methods_in_place(&mut self, callee: NodeId, instance: NodeId) -> bool {
        let Op::Constant(bits) = self.graph.node(callee).op else {
            return false;
        };
        let held = Value::from_bits(bits);
        if !held.is_object() {
            return false;
        }
        let class = crate::heap::object::ObjectId::from_raw(held.as_handle());
        let crate::heap::object::ObjectData::Function { state, .. } =
            *self.engine.objects.get(class).data()
        else {
            return false;
        };
        if !self.engine.functions.get(state).private_methods {
            return false;
        }
        let key = self.held(instance);
        let Some(&shape) = self.known.shapes.get(&key) else {
            return false;
        };
        if !self.known.plain.contains(&key) {
            return false;
        }
        let from = crate::heap::shape::ShapeId::from_raw(shape);
        let Some(additions) = self.engine.private_method_additions(class, from) else {
            return false;
        };
        for (slot, to, method) in additions {
            let method = self.constant(method.bits());
            let capacity = self.capacity(to.raw());
            let method = self.fitted(Some(to), method);
            self.add_field(slot, to.raw(), capacity, vec![instance, method]);
            self.effected = true;
            self.known.exact(key, to.raw());
        }
        let initializer = self.engine.functions.get(state).initializer;
        if initializer.is_some() {
            let function = self.constant(Value::object(initializer.raw()).bits());
            self.effect(
                Op::Invoke { argc: 0 },
                vec![function, instance],
                Repr::Tagged,
                Type::Any,
            );
        }
        self.push(instance);
        true
    }

    /// The class's private methods and field initializers run on its `super()` answer.
    fn field_initializers(&mut self, callee: NodeId, instance: NodeId) {
        if let Op::Constant(bits) = self.graph.node(callee).op
            && Value::from_bits(bits).is_object()
            && let crate::heap::object::ObjectData::Function { state, .. } = *self
                .engine
                .objects
                .get(crate::heap::object::ObjectId::from_raw(
                    Value::from_bits(bits).as_handle(),
                ))
                .data()
            && !self.engine.functions.get(state).private_methods
        {
            let initializer = self.engine.functions.get(state).initializer;
            if initializer.is_some() {
                let function = self.constant(Value::object(initializer.raw()).bits());
                self.effect(
                    Op::Invoke { argc: 0 },
                    vec![function, instance],
                    Repr::Tagged,
                    Type::Any,
                );
            }
            return;
        }
        // A class that puts nothing on its instance, known from any function of this body, its
        // fields and private methods are its text's, the same for every function the body makes.
        if let Some(function) = self.requested
            && let crate::heap::object::ObjectData::Function { state, .. } =
                *self.engine.objects.get(function).data()
            && !self.engine.functions.get(state).private_methods
            && self.engine.functions.get(state).initializer.is_none()
        {
            return;
        }
        self.effect(
            Op::Runtime(RuntimeCall::FieldInitializers),
            vec![callee, instance],
            Repr::None,
            Type::Never,
        );
    }

    fn this(&self) -> Result<NodeId, Refusal> {
        match self.uses.this {
            Some(at) => Ok(self.frame.special[at]),
            None => refuse!("`this` the scan of the body did not see"),
        }
    }

    /// The scope `depth` out from the innermost, a pure load each.
    fn scope_at(&mut self, depth: u32) -> NodeId {
        let pushed = self.frame.pushed.len();
        if (depth as usize) < pushed {
            return self.frame.pushed[pushed - 1 - depth as usize];
        }
        // A scope the code knows is named as a constant.
        let base = self.frame.special[self.uses.scopes_at];
        if let Some(mut known) = self.closure_scope().or_else(|| self.known_scope(base)) {
            let mut reached = true;
            for _ in pushed..depth as usize {
                known = self.engine.scopes.get(known).parent;
                reached &= known.is_some();
            }
            if reached {
                return self.constant(rockjumper_jit::layout::TAG_SCOPE | u64::from(known.raw()));
            }
        }
        let mut scope = base;
        for _ in pushed..depth as usize {
            scope = self.scope_step(Walk::Parent, scope, Op::ParentScope, Repr::Tagged);
        }
        scope
    }

    /// Where a scope's variables are, a constant address for a known scope.
    fn scope_values(&mut self, scope: NodeId) -> NodeId {
        let known = self
            .known_scope(scope)
            .map_or(0, |id| self.engine.scopes.get(id).values.as_ptr() as u64);
        // A known scope's is a constant, cheaper made again than kept across a call.
        if known != 0 {
            return self.add(
                Op::ScopeValues { known },
                vec![scope],
                Repr::Address,
                Type::Any,
            );
        }
        self.scope_step(
            Walk::Values,
            scope,
            Op::ScopeValues { known },
            Repr::Address,
        )
    }

    /// A step through the scopes, made once ([`Known::walks`]).
    fn scope_step(&mut self, step: Walk, from: NodeId, op: Op, repr: Repr) -> NodeId {
        let key = (step, self.held(from));
        if let Some(&made) = self.known.walks.get(&key) {
            return made;
        }
        let made = self.add(op, vec![from], repr, Type::Any);
        self.known.walks.insert(key, made);
        made
    }

    /// The scope a node stands for, where the code knows it.
    fn known_scope(&self, node: NodeId) -> Option<crate::heap::scope::ScopeId> {
        let held = self.graph.node(node);
        match held.op {
            Op::ClosureScope => {
                let Op::Constant(bits) = self.graph.node(*held.inputs.first()?).op else {
                    return None;
                };
                let function = Value::from_bits(bits);
                if !function.is_object() {
                    return None;
                }
                let crate::heap::object::ObjectData::Function { scope, .. } = *self
                    .engine
                    .objects
                    .try_get(crate::heap::object::ObjectId::from_raw(
                        function.as_handle(),
                    ))?
                    .data()
                else {
                    return None;
                };
                scope.is_some().then_some(scope)
            }
            Op::ParentScope => {
                let parent = self
                    .engine
                    .scopes
                    .get(self.known_scope(*held.inputs.first()?)?)
                    .parent;
                parent.is_some().then_some(parent)
            }
            Op::Constant(bits) => {
                rockjumper_jit::layout::scope_of(bits).map(crate::heap::scope::ScopeId::from_raw)
            }
            _ => None,
        }
    }

    /// The scope of the module the code belongs to (`Engine::stamp_module`).
    fn module_scope_now(&self) -> Option<crate::heap::scope::ScopeId> {
        self.engine.module_scope_of(self.id)
    }

    /// The closure scope of the function the body is built for ([`Builder::closure`]).
    fn closure_scope(&self) -> Option<crate::heap::scope::ScopeId> {
        let function = self.closure?;
        let crate::heap::object::ObjectData::Function { scope, .. } =
            *self.engine.objects.try_get(function)?.data()
        else {
            return None;
        };
        scope.is_some().then_some(scope)
    }

    /// A captured variable bet to hold the typed array it holds now, as asm.js views.
    ///
    /// The view and window are then constants.
    fn settled_view(&mut self, scope: NodeId, index: u32, read: NodeId) -> Option<NodeId> {
        if self.effected || self.failed(Failed::SHAPE) {
            return None;
        }
        let known = self.bet_scope(scope, 0)?;
        let value = *self.engine.scopes.get(known).values.get(index as usize)?;
        if !value.is_object() {
            return None;
        }
        let crate::heap::object::ObjectData::Internal(slot) = *self
            .engine
            .objects
            .try_get(crate::heap::object::ObjectId::from_raw(value.as_handle()))?
            .data()
        else {
            return None;
        };
        let [_, packed] = self.engine.jit.window(slot)?;
        if (packed >> 32) as u8 == rockjumper_jit::layout::WINDOW_NONE {
            return None;
        }
        let constant = self.constant(value.bits());
        let same = self.add(Op::SameBits, vec![read, constant], Repr::Bool, Type::Bool);
        self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
        Some(constant)
    }

    /// The scope a node most likely is, for a bet that checks what it reads.
    ///
    /// Not for a fold, which checks nothing ([`Builder::known_scope`]).
    fn bet_scope(&self, node: NodeId, depth: u32) -> Option<crate::heap::scope::ScopeId> {
        if depth > 1024 {
            return None;
        }
        let held = self.graph.node(node);
        match held.op {
            Op::Phi => self.bet_scope(*held.inputs.first()?, depth + 1),
            Op::ClosureScope
                if matches!(self.graph.node(*held.inputs.first()?).op, Op::LoadCallee) =>
            {
                // Not the function that asked where the body has made more than one, another's
                // scope may hold another view.
                let function = self.asked?;
                let crate::heap::object::ObjectData::Function { scope, .. } =
                    *self.engine.objects.try_get(function)?.data()
                else {
                    return None;
                };
                scope.is_some().then_some(scope)
            }
            Op::ParentScope => {
                let parent = self
                    .engine
                    .scopes
                    .get(self.bet_scope(*held.inputs.first()?, depth + 1)?)
                    .parent;
                parent.is_some().then_some(parent)
            }
            _ => self.known_scope(node),
        }
    }

    /// A variable that can only hold what it holds now, read as the value.
    fn fixed_var(&self, scope: NodeId, index: u32) -> Option<Value> {
        let known = self.known_scope(scope)?;
        let held = self.engine.scopes.get(known);
        let name = *held.info().names.get(index as usize)?;
        if name == crate::heap::string::StringId::NONE
            || !held
                .info()
                .immutable
                .iter()
                .any(|&(immutable, _)| immutable == name)
        {
            return None;
        }
        // A console's `const`, which a later evaluation in REPL mode may declare again, immutable
        // to the program and not to the console ([`Instr::InitReplLexical`]).
        if self.engine.realm.repl_lexicals.contains_key(&name)
            && self.engine.realm.global_lexicals.get(&name) == Some(&(known, index))
        {
            return None;
        }
        let value = *held.values.get(index as usize)?;
        (!value.is_empty()).then_some(value)
    }

    /// `object.name`, by what the site learned, behind the guard that makes it true.
    fn get_prop(&mut self, site: u32) -> Result<(), Refusal> {
        let object = self.pop();
        // A read-only `arguments` not made, whose only property read is its length.
        if self.unmade(object) {
            let count = self.tag_int32(self.frame.special[ARGC]);
            self.push(count);
            return Ok(());
        }
        let line = self.fb.line(site as usize);
        if let Some((cases, given_up)) = self.getter_cases(site) {
            return if given_up {
                self.shared_getter_or_engine(object, site, line, &cases, false)
            } else {
                self.getters(object, &cases, special::INLINED)
            };
        }
        // A site of a getter's layouts and of others, each read the way the site met it.
        if let Some((cases, other)) = self.getters_among_cases(site) {
            return self.shared_getter_or_engine(object, site, Some(other), &cases, true);
        }
        if let Some((line, code)) = self.proxy_trap_case(site) {
            self.proxy_get(object, line, code);
            return Ok(());
        }
        if let Some((trap, code)) = self.proxy_among_cases(site) {
            let value = self.split_proxy_get(object, site, trap, code);
            self.push(value);
            return Ok(());
        }
        let value = self.get_prop_value(object, site, line);
        if let Some(line) = line {
            self.named.insert(value, line.key);
        }
        self.push(value);
        Ok(())
    }

    /// An own field read through its layouts' bases ([`Known::bases`]).
    ///
    /// For a site whose layouts are many to a base, so no bet names the next new one.
    fn read_by_base(&mut self, object: NodeId, site: u32) -> Option<NodeId> {
        use crate::heap::shape::ShapeId;
        if matches!(self.graph.node(object).op, Op::Constant(_))
            || self.known.possible(self.held(object)).is_some()
        {
            return None;
        }
        let cases = self.field_cases(site)?;
        if cases.iter().any(|case| case.holder != FieldCase::OWN) {
            return None;
        }
        let mut bases: Vec<BaseCase> = Vec::new();
        for case in &cases {
            let base = self.engine.shapes.base(ShapeId::from_raw(case.shape));
            // A slot the base owns is at that slot in every layout grown from it.
            let owned = |held: &crate::heap::shape::Shape| {
                case.slot < held.slot_count
                    && (held.unique() || self.engine.shapes.slot_owner(base, case.slot).is_some())
            };
            if !self.engine.shapes.try_get(base).is_some_and(owned) {
                return None;
            }
            match bases.iter().find(|known| known.base == base.raw()) {
                Some(known) if known.slot != case.slot || known.capacity != case.capacity => {
                    return None;
                }
                Some(_) => {}
                None => bases.push(BaseCase {
                    base: base.raw(),
                    capacity: case.capacity,
                    slot: case.slot,
                }),
            }
        }
        let key = self.held(object);
        let one_place = bases
            .iter()
            .all(|case| (case.slot, case.capacity) == (bases[0].slot, bases[0].capacity));
        // Checked already by a read through the same bases, with nothing since that calls or
        // reshapes, the value where it was read. Otherwise the field, with nothing to check.
        let checked = self.known.bases.get(&key).is_some_and(|known| {
            known
                .iter()
                .all(|&base| bases.iter().any(|case| case.base == base))
        });
        if checked && one_place {
            if let Some(&value) = self.known.fields.get(&(key, bases[0].slot)) {
                return Some(value);
            }
            let under: Vec<u32> = self
                .known
                .bases
                .get(&key)
                .map_or_else(Vec::new, |known| known.to_vec());
            let (ty, fact) = self.field_holds_under(&under, bases[0].slot);
            let value = self.guarded(
                Op::LoadField {
                    slot: bases[0].slot,
                    capacity: bases[0].capacity,
                },
                vec![object],
                Repr::Tagged,
                ty,
            );
            if let Some(fact) = fact {
                let held = self.held(value);
                self.known.fields_of_objects.insert(held, fact);
            }
            self.known.fields.insert((key, bases[0].slot), value);
            return Some(value);
        }
        let open = cases.len() > POLYMORPHIC_MOST
            || self.failed(Failed::SHAPE)
            || self.open_layouts(cases.iter().map(|case| case.shape));
        // A closed set of layouts many to a base goes through the bases.
        let many = cases.len() >= 3 && 2 * bases.len() <= cases.len();
        // A base that many layouts have, however few the site met, the kinds of one constructor's
        // instances, of which the site has met only the first.
        let wide = bases
            .iter()
            .all(|case| self.engine.shapes.width(ShapeId::from_raw(case.base)) >= WIDE_BASE);
        if bases.len() > POLYMORPHIC_MOST || !(open || many || wide) {
            return None;
        }
        self.guard_object(object);
        // What the field holds, from its owner, which every layout grown from a base shares.
        let (ty, fact) = if bases.iter().all(|case| case.slot == bases[0].slot) {
            let under: Vec<u32> = bases.iter().map(|case| case.base).collect();
            self.field_holds_under(&under, bases[0].slot)
        } else {
            (Type::Any, None)
        };
        let (slot, read) = (
            bases[0].slot,
            bases.iter().map(|case| case.base).collect::<Layouts>(),
        );
        let value = self.guarded(
            Op::LoadByBase {
                cases: bases.into_boxed_slice(),
            },
            vec![object],
            Repr::Tagged,
            ty,
        );
        if let Some(fact) = fact {
            let held = self.held(value);
            self.known.fields_of_objects.insert(held, fact);
        }
        self.known.bases.insert(key, read);
        if one_place {
            self.known.fields.insert((key, slot), value);
        }
        Some(value)
    }

    fn get_prop_value(
        &mut self,
        object: NodeId,
        site: u32,
        line: Option<crate::bytecode::Cache>,
    ) -> NodeId {
        // After an effect in the same instruction nothing may bet, a hand-back would run the effect
        // again, so the read is the shared table's and then the engine's, which bets on nothing.
        if self.effected {
            let read = self.megamorphic_read(site, line);
            return self.effect(read, vec![object], Repr::Tagged, Type::Any);
        }
        // A site that lost a bet on several layouts goes to the shared table.
        let given_up =
            self.generic || feedback::given_up(self.engine, self.id, Site::instruction(self.at));
        if !given_up && let Some(read) = self.read_by_base(object, site) {
            return read;
        }
        let cases = if given_up {
            None
        } else {
            self.field_cases(site).filter(|cases| {
                cases.len() <= POLYMORPHIC_MOST
                    || !(self.failed(Failed::SHAPE)
                        || self.open_layouts(cases.iter().map(|case| case.shape)))
            })
        };
        // A receiver of known layouts takes only their cases.
        let key = self.held(object);
        // Or the case the one layout says, where the site's record has none to give.
        let cases = match cases {
            None if !given_up => self.case_on_known_layout(key, line),
            cases => cases,
        };
        let (cases, covered) = match cases {
            Some(cases) => {
                let (cases, covered) = self.known_cases(key, cases, |case| case.shape);
                (Some(cases), covered)
            }
            None => (None, false),
        };
        match (line, cases) {
            // An object the body names as a constant is the one it is, whatever layouts the site
            // met.
            (Some(line), _) if let Some(folded) = self.fold_own(object, line.key) => folded,
            (_, Some(cases)) => self.read_cases(object, cases, covered),
            // `s.length`, the tag and one load, the count `s.charCodeAt(i)` bounds its index by, so
            // a scanner's `pos < input.length` and its unit read load it once.
            (Some(line), None)
                if !self.failed(Failed::SHAPE) && line.learned == Learned::StringLength =>
            {
                self.guard_string(object);
                let length = self.add(Op::StringUnitCount, vec![object], Repr::Int32, Type::Int32);
                self.tag_int32(length)
            }
            // A method of `String.prototype` read off a string, the prototype's slot, where nothing
            // on any prototype has moved since the site learned.
            (Some(line), None)
                if !self.failed(Failed::SHAPE)
                    && line.learned == Learned::Primitive
                    && line.holder == self.engine.realm.string_prototype
                    && line.holder.is_some()
                    && (line.generation == self.engine.protos
                        || self.chain_finds(line.holder, &line, false)) =>
            {
                self.guard_string(object);
                self.guard_prototypes(self.engine.realm.string_prototype);
                self.load_slot(None, line.holder.raw(), line.slot)
            }
            (Some(line), None)
                if !self.failed(Failed::SHAPE) && line.learned == Learned::ArrayLength =>
            {
                let proved = self.array_by_its_field(object);
                let length = self.guarded(Op::ArrayLength, vec![object], Repr::Int32, Type::Int32);
                if proved {
                    self.graph.known_arrays.insert(length, ());
                }
                self.tag_int32(length)
            }
            // A collection's `size` read in place behind its getter's checks.
            (Some(line), None)
                if !self.failed(Failed::SHAPE)
                    && line.learned == Learned::Getter
                    && line.next.is_some()
                    && line.holder.is_some()
                    && self.line_holds(&line, line.next, true)
                    && self.size_getter(line).is_some() =>
            {
                let (builtin, kind) = self.size_getter(line).expect("the arm's own condition");
                self.guard_shape(object, line.next.raw());
                self.guard_chains(&[line.next.raw()]);
                let getter = self.load_slot(None, line.holder.raw(), line.slot);
                let builtin = self.constant(Value::object(builtin.raw()).bits());
                let same = self.guarded(
                    Op::ReferenceEqual,
                    vec![getter, builtin],
                    Repr::Bool,
                    Type::Bool,
                );
                self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
                self.guarded(
                    Op::CheckCollection { kind },
                    vec![object],
                    Repr::None,
                    Type::Never,
                );
                let size = self.add(Op::CollectionSize, vec![object], Repr::Int32, Type::Int32);
                self.tag_int32(size)
            }
            // A `DataView`'s `byteLength`, the built-in getter's answer read in place under the
            // same checks, the receiver a view with a window, then the window's byte count.
            (Some(line), None)
                if !self.failed(Failed::SHAPE)
                    && line.learned == Learned::Getter
                    && line.next.is_some()
                    && line.holder.is_some()
                    && self.line_holds(&line, line.next, true)
                    && self.engine.realm.data_view_byte_length.is_some()
                    && self
                        .engine
                        .objects
                        .try_get(line.holder)
                        .is_some_and(|holder| {
                            self.engine.slot(holder, line.slot).as_handle()
                                == self.engine.realm.data_view_byte_length.raw()
                        }) =>
            {
                self.guard_shape(object, line.next.raw());
                self.guard_chains(&[line.next.raw()]);
                let getter = self.load_slot(None, line.holder.raw(), line.slot);
                let builtin = self
                    .constant(Value::object(self.engine.realm.data_view_byte_length.raw()).bits());
                let same = self.guarded(
                    Op::ReferenceEqual,
                    vec![getter, builtin],
                    Repr::Bool,
                    Type::Bool,
                );
                self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
                let raw = rockjumper_jit::layout::WINDOW_RAW;
                let length = if let Some((_, length, _)) =
                    self.constant_window(object, Some(raw), false)
                {
                    self.add(
                        Op::Int32Constant(length as i32),
                        Vec::new(),
                        Repr::Int32,
                        Type::Int32,
                    )
                } else {
                    let window = self.add(Op::ViewWindow, vec![object], Repr::Address, Type::Any);
                    self.guarded(
                        Op::CheckTypedView {
                            kind: Some(raw),
                            write: false,
                        },
                        vec![object, window],
                        Repr::None,
                        Type::Never,
                    );
                    self.add(
                        Op::ViewLength,
                        vec![object, window],
                        Repr::Int32,
                        Type::Int32,
                    )
                };
                self.tag_int32(length)
            }
            // A typed array's `byteLength`, the built-in getter's answer read in place, the count
            // its window holds times the width of the kind its layout's prototypes name. Another
            // kind under that layout leaves at the window's check.
            (Some(line), None)
                if !self.failed(Failed::SHAPE)
                    && line.learned == Learned::Getter
                    && line.next.is_some()
                    && line.holder.is_some()
                    && self.line_holds(&line, line.next, true)
                    && self.engine.realm.typed_array_byte_length.is_some()
                    && self
                        .engine
                        .objects
                        .try_get(line.holder)
                        .is_some_and(|holder| {
                            self.engine.slot(holder, line.slot).as_handle()
                                == self.engine.realm.typed_array_byte_length.raw()
                        })
                    && let Some(kind) = self.typed_kind_of_layout(line.next) =>
            {
                self.guard_shape(object, line.next.raw());
                self.guard_chains(&[line.next.raw()]);
                let getter = self.load_slot(None, line.holder.raw(), line.slot);
                let builtin = self.constant(
                    Value::object(self.engine.realm.typed_array_byte_length.raw()).bits(),
                );
                let same = self.guarded(
                    Op::ReferenceEqual,
                    vec![getter, builtin],
                    Repr::Bool,
                    Type::Bool,
                );
                self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
                let window = self.add(Op::ViewWindow, vec![object], Repr::Address, Type::Any);
                self.guarded(
                    Op::CheckTypedView {
                        kind: Some(kind as u8),
                        write: false,
                    },
                    vec![object, window],
                    Repr::None,
                    Type::Never,
                );
                let count = self.add(
                    Op::ViewLength,
                    vec![object, window],
                    Repr::Int32,
                    Type::Int32,
                );
                let width = kind.width();
                let bytes = if width == 1 {
                    count
                } else {
                    // Checked, since the count fits an `i32` and its bytes need not.
                    let width = self.add(
                        Op::Int32Constant(width as i32),
                        Vec::new(),
                        Repr::Int32,
                        Type::Int32,
                    );
                    self.guarded(Op::Int32Mul, vec![count, width], Repr::Int32, Type::Int32)
                };
                self.tag_int32(bytes)
            }
            // A typed array's `byteOffset` or `buffer`, the built-in getter's answer asked of the
            // engine directly, which spares the call a getter takes, its checks the engine's.
            (Some(line), None)
                if !self.failed(Failed::SHAPE)
                    && line.learned == Learned::Getter
                    && line.next.is_some()
                    && line.holder.is_some()
                    && self.line_holds(&line, line.next, true)
                    && let Some((builtin, call, answered)) = self.view_getter_of(line) =>
            {
                self.guard_shape(object, line.next.raw());
                self.guard_chains(&[line.next.raw()]);
                let getter = self.load_slot(None, line.holder.raw(), line.slot);
                let builtin = self.constant(Value::object(builtin.raw()).bits());
                let same = self.guarded(
                    Op::ReferenceEqual,
                    vec![getter, builtin],
                    Repr::Bool,
                    Type::Bool,
                );
                self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
                self.effect(Op::Runtime(call), vec![object], Repr::Tagged, answered)
            }
            // An inherited getter, called, its layout and prototypes checked.
            (Some(line), None)
                if !self.failed(Failed::SHAPE)
                    && line.learned == Learned::Getter
                    && line.next.is_some()
                    && line.holder.is_some()
                    && self.line_holds(&line, line.next, true) =>
            {
                self.guard_shape(object, line.next.raw());
                self.guard_chains(&[line.next.raw()]);
                let getter = self.load_slot(None, line.holder.raw(), line.slot);
                match self.fast_host_getter(line, getter, object) {
                    Some(answer) => answer,
                    None => {
                        match self.spec_host_accessor(line.holder, line.slot, getter, object, None)
                        {
                            Some(answer) => answer,
                            None => self.effect(
                                Op::Invoke { argc: 0 },
                                vec![getter, object],
                                Repr::Tagged,
                                Type::Any,
                            ),
                        }
                    }
                }
            }
            // A typed array's `length` from its window, behind the getter's checks.
            (Some(line), None)
                if !self.failed(Failed::SHAPE)
                    && line.learned == Learned::ViewLength
                    && line.next.is_some()
                    && line.holder.is_some()
                    && self.line_holds(&line, line.next, true)
                    && self
                        .engine
                        .slot(self.engine.objects.get(line.holder), line.slot)
                        .as_handle()
                        == self.engine.realm.typed_array_length.raw() =>
            {
                self.guard_shape(object, line.next.raw());
                self.guard_chains(&[line.next.raw()]);
                let getter = self.load_slot(None, line.holder.raw(), line.slot);
                let builtin = Value::object(self.engine.realm.typed_array_length.raw()).bits();
                let builtin = self.constant(builtin);
                let same = self.guarded(
                    Op::ReferenceEqual,
                    vec![getter, builtin],
                    Repr::Bool,
                    Type::Bool,
                );
                self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
                let length = match self.constant_window(object, None, false) {
                    Some((_, length, _)) => self.add(
                        Op::Int32Constant(length as i32),
                        Vec::new(),
                        Repr::Int32,
                        Type::Int32,
                    ),
                    // A view checked and measured already has the length it was measured with.
                    None if let Some(view) = self.known.views.get(&self.held(object)).copied() => {
                        view.length
                    }
                    None => {
                        let window =
                            self.add(Op::ViewWindow, vec![object], Repr::Address, Type::Any);
                        self.guarded(
                            Op::CheckTypedView {
                                kind: None,
                                write: false,
                            },
                            vec![object, window],
                            Repr::None,
                            Type::Never,
                        );
                        self.add(
                            Op::ViewLength,
                            vec![object, window],
                            Repr::Int32,
                            Type::Int32,
                        )
                    }
                };
                self.tag_int32(length)
            }
            // Anything else, the shared table probed where the code is and the engine asked where
            // it has no answer. A site that has never run leaves first.
            _ => {
                self.leave_if_never_ran(site, line);
                let read = self.megamorphic_read(site, line);
                self.effect(read, vec![object], Repr::Tagged, Type::Any)
            }
        }
    }

    /// The line of the computed access here and the one name or symbol it served, if one to bet on.
    ///
    /// A site whose line took a second key, or that gave up its bets, is the shared table's.
    fn keyed_site(&self) -> Option<(u32, crate::bytecode::Cache)> {
        if self.effected
            || self.generic
            || feedback::given_up(self.engine, self.id, Site::instruction(self.at))
        {
            return None;
        }
        let site = self.fb.keyed_line(self.at)? as u32;
        let line = self.fb.line(site as usize)?;
        // Lines of another key stay in `seen` where a dead key emptied the line, and are no case.
        // Nor is a receiver no line describes, a proxy, which the site's layouts cannot cover.
        let one_key = self.fb.seen_at(site).iter().all(|held| {
            !matches!(held.learned, Learned::Elsewhere | Learned::ProxyTrap)
                && (!held.has_key() || held.key == line.key)
        });
        (matches!(line.key, PropertyKey::Name(_) | PropertyKey::Symbol(_))
            && line.learned != Learned::Elsewhere
            && one_key)
            .then_some((site, line))
    }

    /// The key checked to be the one a keyed site served, as the bits the engine holds.
    ///
    /// `false` where it cannot be, a number or another constant, and nothing is written then.
    fn guard_key(&mut self, key: NodeId, served: PropertyKey) -> bool {
        let wanted = match served {
            PropertyKey::Name(id) => Value::string(id.raw()),
            PropertyKey::Symbol(id) => Value::symbol(id.raw()),
            _ => return false,
        };
        if let Op::Constant(held) = self.graph.node(key).op {
            return held == wanted.bits();
        }
        if matches!(
            self.graph.node(key).ty,
            Type::Int32 | Type::Number | Type::Bool | Type::Undefined | Type::Null | Type::Object
        ) {
            return false;
        }
        let expected = self.constant(wanted.bits());
        let same = self.add(Op::SameBits, vec![key, expected], Repr::Bool, Type::Bool);
        self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
        true
    }

    /// `object[key]` at a site that has served one name or symbol, read as a named site is.
    ///
    /// Behind a check that the key is that one, which leaves for the engine where it is not.
    fn keyed_read(&mut self, object: NodeId, key: NodeId) -> Option<NodeId> {
        let (site, line) = self.keyed_site()?;
        let cases = self
            .field_cases(site)
            .filter(|cases| cases.len() <= POLYMORPHIC_MOST)?;
        if !self.guard_key(key, line.key) {
            return None;
        }
        let (cases, covered) = self.known_cases(self.held(object), cases, |case| case.shape);
        Some(self.read_cases(object, cases, covered))
    }

    /// `object[key] = value` at a site that has served one name or symbol, written as a named one.
    ///
    /// The key is checked before anything else, a store that holds the value already included.
    fn keyed_write(&mut self, object: NodeId, key: NodeId, value: NodeId) -> bool {
        let Some((site, line)) = self.keyed_site() else {
            return false;
        };
        if !matches!(line.learned, Learned::Slot | Learned::AddProp)
            || !self.guard_key(key, line.key)
        {
            return false;
        }
        self.store_property(object, value, site, true)
    }

    /// A read of the name the layouts a site met each hold, the layouts checked first.
    ///
    /// One load under one layout or where every layout has the name in one place, else a load that
    /// asks each layout where it is. `covered` says what is known of the receiver already does it.
    fn read_cases(&mut self, object: NodeId, cases: Vec<FieldCase>, covered: bool) -> NodeId {
        let key = self.held(object);
        let layouts: Vec<u32> = cases.iter().map(|case| case.shape).collect();
        let one_place = cases
            .iter()
            .all(|case| (case.holder, case.slot) == (cases[0].holder, cases[0].slot))
            && Self::one_place(cases.iter().map(|case| (case.slot, case.capacity)));
        if cases.len() == 1 || one_place {
            if cases.len() == 1 {
                self.guard_shape(object, cases[0].shape);
            } else if !covered {
                self.guard_layouts(object, layouts.iter().copied().collect());
            }
            let case = cases[0];
            if case.holder == FieldCase::OWN {
                return self.load_slot(Some(object), 0, case.slot);
            }
            self.guard_chains(&layouts);
            if case.holder == FieldCase::ABSENT {
                return self.constant(UNDEFINED);
            }
            return self.load_slot(None, case.holder, case.slot);
        }
        self.guard_object(object);
        self.guard_chains(
            &cases
                .iter()
                .filter(|case| case.holder != FieldCase::OWN)
                .map(|case| case.shape)
                .collect::<Vec<_>>(),
        );
        let (ty, fact) = if cases.iter().all(|case| case.holder == FieldCase::OWN) {
            self.field_holds_at(cases.iter().map(|case| (case.shape, case.slot)))
        } else {
            (Type::Any, None)
        };
        let cases = cases.into_boxed_slice();
        let read = self.guarded(
            Op::LoadPolymorphic { cases },
            vec![object],
            Repr::Tagged,
            ty,
        );
        if let Some(fact) = fact {
            let held = self.held(read);
            self.known.fields_of_objects.insert(held, fact);
        }
        self.known.one_of(key, layouts.into_iter().collect());
        read
    }

    /// Which collection's built-in `size` getter a getter site's line reads.
    fn size_getter(
        &self,
        line: crate::bytecode::Cache,
    ) -> Option<(crate::heap::object::ObjectId, u32)> {
        let getter = self
            .engine
            .slot(self.engine.objects.try_get(line.holder)?, line.slot);
        if !getter.is_object() {
            return None;
        }
        let (getter, realm) = (getter.as_handle(), &self.engine.realm);
        if getter == realm.map_size.raw() {
            Some((realm.map_size, rockjumper_jit::layout::TABLE_MAP))
        } else if getter == realm.set_size.raw() {
            Some((realm.set_size, rockjumper_jit::layout::TABLE_SET))
        } else {
            None
        }
    }

    /// The shared table's read of the site's name ([`Op::LoadMegamorphic`]).
    fn megamorphic_read(&self, site: u32, line: Option<crate::bytecode::Cache>) -> Op {
        let name = line.map_or(PropertyKey::Index(u32::MAX), |line| line.key);
        let key = name.word();
        let probe = Engine::probe_of_name(key) as u32;
        let length = name == self.engine.length_key();
        Op::LoadMegamorphic {
            table: self.table,
            key,
            probe,
            code: self.id.raw(),
            cache: site,
            length,
        }
    }

    /// The layouts a store site met one setter through.
    fn setter_layouts(&self, site: u32, line: crate::bytecode::Cache) -> Layouts {
        let mut layouts: Layouts = smallvec::smallvec![line.next.raw()];
        for held in &self.fb.seen_at(site) {
            let same = held.learned == Learned::Getter
                && (held.holder, held.slot, held.generation)
                    == (line.holder, line.slot, line.generation)
                && held.next.is_some();
            if same && !layouts.contains(&held.next.raw()) {
                layouts.push(held.next.raw());
            }
        }
        layouts
    }

    /// The getters a property site has called, one per layout it met them through.
    ///
    /// `None` where the site is not one to write out so ([`Builder::shared_getter_or_engine`]).
    fn getter_cases(&self, site: u32) -> Option<(Vec<GetterCase>, bool)> {
        let line = self.fb.line(site as usize)?;
        if !matches!(line.learned, Learned::Getter | Learned::OwnAccessor)
            || self.effected
            || !self.only_moves_after
        {
            return None;
        }
        let given_up = feedback::given_up(self.engine, self.id, Site::instruction(self.at));
        // An own getter, bet to be the one the site called.
        if line.learned == Learned::OwnAccessor {
            if given_up || self.failed(Failed::SHAPE) {
                return None;
            }
            let code = self.plain_body(line.holder.raw())?;
            return Some((
                vec![GetterCase {
                    shape: line.next.raw(),
                    function: line.holder.raw(),
                    code,
                    own: Some(line.slot),
                }],
                false,
            ));
        }
        let older: Vec<crate::bytecode::Cache> = self.fb.seen_at(site).to_vec();
        if older.len() >= Code::SEEN {
            return None;
        }
        let mut cases: Vec<GetterCase> = Vec::with_capacity(older.len() + 1);
        for held in std::iter::once(line).chain(older) {
            if held.learned != Learned::Getter
                || held.next.is_none()
                || held.holder.is_none()
                || !self.line_holds(&held, held.next, true)
            {
                return None;
            }
            if cases.iter().any(|case| case.shape == held.next.raw()) {
                continue;
            }
            let getter = self
                .engine
                .slot(self.engine.objects.get(held.holder), held.slot);
            if !getter.is_object() {
                return None;
            }
            let code = self.plain_body(getter.as_handle())?;
            cases.push(GetterCase {
                shape: held.next.raw(),
                function: getter.as_handle(),
                code,
                own: None,
            });
        }
        // Many layouts with one inherited getter get one guard over them ([`Builder::getters`]).
        if given_up {
            return shared_getter(&cases).then_some((cases, true));
        }
        (cases.len() <= POLYMORPHIC_MOST || shared_getter(&cases)).then_some((cases, false))
    }

    /// The one getter a site met through some layouts, and a line of what it met through others.
    ///
    /// As a stream's `writable`, a getter a duplex inherits and a name a request lacks, read at one
    /// site. `None` for a site of getters only ([`Builder::getter_cases`]), of none, or of anything
    /// no field case describes.
    fn getters_among_cases(&self, site: u32) -> Option<(Vec<GetterCase>, crate::bytecode::Cache)> {
        let line = self.fb.line(site as usize)?;
        if self.effected || !self.only_moves_after {
            return None;
        }
        let older = self.fb.seen_at(site);
        if older.len() >= Code::SEEN {
            return None;
        }
        let mut cases: Vec<GetterCase> = Vec::new();
        let mut other = None;
        for held in std::iter::once(line).chain(older.iter().copied()) {
            match held.learned {
                Learned::Getter => {
                    if held.next.is_none()
                        || held.holder.is_none()
                        || !self.line_holds(&held, held.next, true)
                    {
                        return None;
                    }
                    if cases.iter().any(|case| case.shape == held.next.raw()) {
                        continue;
                    }
                    let getter = self
                        .engine
                        .slot(self.engine.objects.get(held.holder), held.slot);
                    if !getter.is_object() {
                        return None;
                    }
                    let code = self.plain_body(getter.as_handle())?;
                    cases.push(GetterCase {
                        shape: held.next.raw(),
                        function: getter.as_handle(),
                        code,
                        own: None,
                    });
                }
                Learned::Slot => {
                    other.get_or_insert(held);
                }
                Learned::Nothing if held.is_absence() => {
                    other.get_or_insert(held);
                }
                _ => return None,
            }
        }
        let other = other?;
        (!cases.is_empty() && cases.len() <= POLYMORPHIC_MOST && shared_getter(&cases))
            .then_some((cases, other))
    }

    /// One inherited getter behind the layouts a given-up site met, with no bet.
    ///
    /// `among` for a site that met other layouts without the getter too, whose arm that is no
    /// getter's reads by their cases and `line` is one of theirs
    /// ([`Builder::getters_among_cases`]).
    fn shared_getter_or_engine(
        &mut self,
        object: NodeId,
        site: u32,
        line: Option<crate::bytecode::Cache>,
        cases: &[GetterCase],
        among: bool,
    ) -> Result<(), Refusal> {
        // An object, as every receiver the site met was, the one bet, which the getters' own make.
        self.guard_object(object);
        self.guard_chains(&cases.iter().map(|case| case.shape).collect::<Vec<_>>());
        let at = self.frame.stack.len();
        let join = self.graph.block(self.at);
        let hit = self.graph.block(self.at);
        let general = self.graph.block(self.at);
        let (frame, known) = (self.frame.clone(), self.known.clone());
        let mut returns: Returns = Vec::new();
        let layout = self.add(Op::LoadShape, vec![object], Repr::Int32, Type::Int32);
        for case in cases {
            let is = self.add(
                Op::ShapeIs(case.shape),
                vec![layout],
                Repr::Bool,
                Type::Bool,
            );
            let next = self.graph.block(self.at);
            let from = self.current.expect("a test in a block");
            self.graph.at_mut(hit).predecessors.push(from);
            self.graph.at_mut(next).predecessors.push(from);
            self.end(End::Branch {
                condition: is,
                then_to: hit,
                else_to: next,
            });
            self.current = Some(next);
        }
        // A layout none of the cases is, the general way too.
        let from = self.current.expect("the last test's block");
        self.graph.at_mut(general).predecessors.push(from);
        self.end(End::Goto(general));
        self.current = Some(general);
        self.known = known.clone();
        let split = std::mem::replace(&mut self.getter_split, among);
        let value = self.get_prop_value(object, site, line);
        self.getter_split = split;
        let from = self.current.expect("the general read's block");
        self.graph.at_mut(join).predecessors.push(from);
        returns.push((from, value, self.known.clone()));
        self.end(End::Goto(join));
        // The getter, once, for every layout that has it.
        self.current = Some(hit);
        self.frame.clone_from(&frame);
        self.known = known;
        let case = cases[0];
        self.effected = false;
        let getter = self.constant(Value::object(case.function).bits());
        self.push(getter);
        self.push(object);
        if self.last_micro && self.fits(case.code, 0) {
            let (_, answered) =
                self.inline_into(0, case.code, Some(join), None, special::INLINED)?;
            returns.extend(answered);
        } else {
            let inputs: Vec<NodeId> = self.frame.stack.drain(at..).collect();
            let answer = self.effect(Op::Invoke { argc: 0 }, inputs, Repr::Tagged, Type::Any);
            let from = self.current.expect("the call's block");
            self.graph.at_mut(join).predecessors.push(from);
            returns.push((from, answer, self.known.clone()));
            self.end(End::Goto(join));
        }
        self.frame.clone_from(&frame);
        self.after_inline(at, join, &returns);
        Ok(())
    }

    /// `object.name` through inherited getters, each met layout's getter inlined.
    ///
    /// A layout the site has not met leaves.
    /// `marker` names how a hand-back from inside a getter written out carries on in its caller,
    /// [`special::FUSED`] where the caller still reads the method of its answer.
    fn getters(
        &mut self,
        object: NodeId,
        cases: &[GetterCase],
        marker: u32,
    ) -> Result<(), Refusal> {
        self.guard_object(object);
        self.guard_chains(
            &cases
                .iter()
                .filter(|case| case.own.is_none())
                .map(|case| case.shape)
                .collect::<Vec<_>>(),
        );
        // One getter behind every layout, a guard over them all, and the getter once.
        let shared = cases.len() > 1 && shared_getter(cases);
        if shared {
            self.guard_layouts(object, cases.iter().map(|case| case.shape).collect());
        }
        let cases = if shared { &cases[..1] } else { cases };
        let layout = self.add(Op::LoadShape, vec![object], Repr::Int32, Type::Int32);
        let at = self.frame.stack.len();
        let join = self.graph.block(self.at);
        let (frame, known) = (self.frame.clone(), self.known.clone());
        let mut returns: Returns = Vec::new();
        // Each case is a path of its own from the instruction's start.
        let (effected, mut any_effect) = (self.effected, false);
        for (index, case) in cases.iter().enumerate() {
            self.effected = effected;
            let otherwise = if shared {
                None
            } else if index + 1 < cases.len() {
                let is = self.add(
                    Op::ShapeIs(case.shape),
                    vec![layout],
                    Repr::Bool,
                    Type::Bool,
                );
                let (then_to, else_to) = (self.graph.block(self.at), self.graph.block(self.at));
                let from = self.current.expect("a read in a block");
                self.graph.at_mut(then_to).predecessors.push(from);
                self.graph.at_mut(else_to).predecessors.push(from);
                self.end(End::Branch {
                    condition: is,
                    then_to,
                    else_to,
                });
                self.current = Some(then_to);
                Some(else_to)
            } else {
                let is = self.add(
                    Op::ShapeIs(case.shape),
                    vec![layout],
                    Repr::Bool,
                    Type::Bool,
                );
                self.guarded(Op::CheckTrue, vec![is], Repr::None, Type::Never);
                None
            };
            self.known = known.clone();
            let getter = self.constant(Value::object(case.function).bits());
            if let Some(slot) = case.own {
                self.known.exact(self.held(object), case.shape);
                let held = self.load_slot(Some(object), 0, slot);
                let same = self.guarded(
                    Op::ReferenceEqual,
                    vec![held, getter],
                    Repr::Bool,
                    Type::Bool,
                );
                self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
            }
            self.push(getter);
            self.push(object);
            // Inlined only where the read is the instruction's last step, or where the caller
            // carries on with the method read that follows it.
            if (self.last_micro || marker == special::FUSED) && self.fits(case.code, 0) {
                let (_, answered) = self.inline_into(0, case.code, Some(join), None, marker)?;
                returns.extend(answered);
            } else {
                let inputs: Vec<NodeId> = self.frame.stack.drain(at..).collect();
                let answer = self.effect(Op::Invoke { argc: 0 }, inputs, Repr::Tagged, Type::Any);
                let from = self.current.expect("the call's block");
                self.graph.at_mut(join).predecessors.push(from);
                returns.push((from, answer, self.known.clone()));
                self.end(End::Goto(join));
            }
            any_effect |= self.effected;
            self.frame.clone_from(&frame);
            if let Some(else_to) = otherwise {
                self.current = Some(else_to);
            }
        }
        self.effected = any_effect;
        self.after_inline(at, join, &returns);
        Ok(())
    }

    /// The `get` trap a property site met its proxies with ([`Learned::ProxyTrap`]).
    fn proxy_trap_case(&self, site: u32) -> Option<(crate::bytecode::Cache, CodeId)> {
        let line = self.fb.line(site as usize)?;
        if line.learned != Learned::ProxyTrap
            || line.holder.is_none()
            || line.next.is_none()
            || self.effected
            || !self.only_moves_after
            || self.failed(Failed::SHAPE)
            || feedback::given_up(self.engine, self.id, Site::instruction(self.at))
            || !self.fb.seen_at(site).is_empty()
        {
            return None;
        }
        let code = self.plain_body(line.holder.raw())?;
        Some((line, code))
    }

    /// The one proxy line of a site that met other receivers too.
    fn proxy_among_cases(&self, site: u32) -> Option<(crate::bytecode::Cache, CodeId)> {
        let line = self.fb.line(site as usize)?;
        let seen = self.fb.seen_at(site);
        let mut traps = std::iter::once(line)
            .chain(seen.iter().copied())
            .filter(|held| held.learned == Learned::ProxyTrap);
        let trap = traps.next()?;
        // A proxy the line does not describe, met as well, would leave the proxy's way every time.
        if traps.next().is_some()
            || seen.is_empty()
            || seen.iter().any(|held| held.learned == Learned::Elsewhere)
            || trap.holder.is_none()
            || trap.next.is_none()
            || self.effected
            || !self.only_moves_after
            // A layout lost here is a lesson the site's lines have learned, as a read's is, so only
            // a site that keeps losing is given up on.
            || feedback::given_up(self.engine, self.id, Site::instruction(self.at))
        {
            return None;
        }
        let code = self.plain_body(trap.holder.raw())?;
        Some((trap, code))
    }

    /// A read site split on whether the receiver is a proxy ([`Builder::proxy_get`]).
    fn split_proxy_get(
        &mut self,
        object: NodeId,
        site: u32,
        trap: crate::bytecode::Cache,
        code: CodeId,
    ) -> NodeId {
        let is_proxy = self.add(Op::IsProxy, vec![object], Repr::Bool, Type::Bool);
        let (frame, effected) = (self.frame.clone(), self.effected);
        let answer = self.either(
            is_proxy,
            Type::Any,
            |builder| {
                builder.proxy_get(object, trap, code);
                builder.pop()
            },
            |builder| {
                builder.frame.clone_from(&frame);
                builder.effected = effected;
                let line = builder.fb.line(site as usize);
                builder.proxy_split = true;
                let value = builder.get_prop_value(object, site, line);
                builder.proxy_split = false;
                value
            },
        );
        self.frame = frame;
        // The proxy's way made a call.
        self.known_after_a_call();
        answer
    }

    /// What a call leaves known, what no program can change.
    fn known_after_a_call(&mut self) {
        let strings = std::mem::take(&mut self.known.strings);
        let objects = std::mem::take(&mut self.known.objects);
        let identities = std::mem::take(&mut self.known.identities);
        let (ints, floats) = (
            std::mem::take(&mut self.known.ints),
            std::mem::take(&mut self.known.floats),
        );
        let walks = std::mem::take(&mut self.known.walks);
        self.known = Known {
            strings,
            objects,
            identities,
            ints,
            floats,
            walks,
            ..Known::default()
        };
        self.effected = true;
    }

    /// Which side of an addition is a string where the other is known to be `true`, `false`,
    /// `undefined` or `null`.
    fn string_with_word(&self, left: NodeId, right: NodeId) -> Option<bool> {
        if self.effected {
            return None;
        }
        let word = |ty: Type| matches!(ty, Type::Bool | Type::Undefined | Type::Null);
        match (self.graph.node(left).ty, self.graph.node(right).ty) {
            (Type::String, other) if word(other) => Some(true),
            (other, Type::String) if word(other) => Some(false),
            _ => None,
        }
    }

    /// Which side of an addition is a string where the other may be an object.
    fn string_with_object(&self, left: NodeId, right: NodeId) -> Option<bool> {
        if self.effected || !self.fb.saw(self.at, Code::SAW_MIXED_VALUE) {
            return None;
        }
        let maybe_object = |ty: Type| matches!(ty, Type::Any | Type::Object);
        match (self.graph.node(left).ty, self.graph.node(right).ty) {
            (Type::String, other) if maybe_object(other) => Some(true),
            (other, Type::String) if maybe_object(other) => Some(false),
            _ => None,
        }
    }

    /// A string joined with an object, its `toString` found by layout and called directly.
    ///
    /// The engine's `+` where the value is no such object.
    fn join_object(&mut self, left: NodeId, right: NodeId, string_left: bool) -> NodeId {
        let value = if string_left { right } else { left };
        let generic = Op::Runtime(RuntimeCall::Binary {
            op: Binary::Add as u8,
            site: self.site(),
        });
        let frame = self.frame.clone();
        // A site that meets objects meets strings too, whose join is the strings' own.
        let is_string = self.add(Op::TypeOfIs(4), vec![value], Repr::Bool, Type::Bool);
        // A string on one side makes the answer one on every way, which the next `+` of a chain
        // reads.
        let answer = self.either(
            is_string,
            Type::String,
            |builder| {
                builder.effect(
                    Op::Runtime(RuntimeCall::JoinStrings { in_place: false }),
                    vec![left, right],
                    Repr::Tagged,
                    Type::String,
                )
            },
            |builder| {
                builder.frame.clone_from(&frame);
                let string = if string_left { left } else { right };
                let method = builder.effect(
                    Op::Runtime(RuntimeCall::PrimitiveMethod),
                    vec![value],
                    Repr::Tagged,
                    Type::Any,
                );
                let undefined = builder.constant(UNDEFINED);
                let none = builder.add(
                    Op::SameBits,
                    vec![method, undefined],
                    Repr::Bool,
                    Type::Bool,
                );
                let inner = builder.frame.clone();
                builder.either(
                    none,
                    Type::String,
                    |builder| {
                        builder.effect(generic, vec![left, right], Repr::Tagged, Type::String)
                    },
                    |builder| {
                        builder.frame.clone_from(&inner);
                        // A plain array's answer is its join already, and a primitive's its string,
                        // with no method to call for either.
                        let joined =
                            builder.add(Op::TypeOfIs(4), vec![method], Repr::Bool, Type::Bool);
                        let called = builder.frame.clone();
                        let primitive = builder.either(
                            joined,
                            Type::Any,
                            |_| method,
                            |builder| {
                                builder.frame.clone_from(&called);
                                builder.effect(
                                    Op::Invoke { argc: 0 },
                                    vec![method, value],
                                    Repr::Tagged,
                                    Type::Any,
                                )
                            },
                        );
                        builder.effect(
                            Op::Runtime(RuntimeCall::ConcatPrimitive { string_left }),
                            vec![string, primitive],
                            Repr::Tagged,
                            Type::String,
                        )
                    },
                )
            },
        );
        self.frame = frame;
        self.known_after_a_call();
        answer
    }

    /// `proxy.name` with the `get` trap called straight.
    ///
    /// The target vouches for the trap's answer ([`RuntimeCall::ProxyVouch`]).
    fn proxy_get(&mut self, object: NodeId, line: crate::bytecode::Cache, code: CodeId) {
        let handler = self.guarded(Op::ProxyHandler, vec![object], Repr::Tagged, Type::Any);
        let target = self.add(Op::ProxyTarget, vec![object], Repr::Tagged, Type::Any);
        self.guard_shape(handler, line.next.raw());
        let trap = self.load_slot(Some(handler), 0, line.slot);
        self.guarded(
            Op::CheckCode { code: code.raw() },
            vec![trap],
            Repr::None,
            Type::Never,
        );
        let key = Engine::word_of_key(line.key);
        let name = self.constant(key.bits());
        let at = self.frame.stack.len();
        for value in [trap, handler, target, name, object] {
            self.push(value);
        }
        let inputs: Vec<NodeId> = self.frame.stack.drain(at..).collect();
        let answer = self.effect(
            Op::CallJs {
                code: code.raw(),
                argc: 3,
            },
            inputs,
            Repr::Tagged,
            Type::Any,
        );
        let vouched = self.effect(
            Op::Runtime(RuntimeCall::ProxyVouch { key: key.bits() }),
            vec![target, answer],
            Repr::Tagged,
            Type::Any,
        );
        self.push(vouched);
    }

    /// The layouts a property site read its name from, and where, most recent first.
    ///
    /// `None` where the site is not one to bet on, or is megamorphic.
    fn field_cases(&self, site: u32) -> Option<Vec<FieldCase>> {
        let line = self.fb.line(site as usize)?;
        // On the arm of a getter's split that is no getter's, the lines beside the getters' are
        // the cases, whichever of them the site met last.
        let beside = self.getter_split && line.learned == Learned::Getter;
        // A line that learned nothing, at a site whose every receiver lacked the name, has its
        // cases beside it too, the layouts found without it. Read by the shared table, two such
        // names at one probe cost a walk of the chain each at every read.
        let absent = line.learned == Learned::Nothing;
        if line.learned != Learned::Slot && !beside && !absent {
            return None;
        }
        let older: Vec<crate::bytecode::Cache> = self.fb.seen_at(site).to_vec();
        if older.len() >= Code::SEEN {
            return None;
        }
        // A site that met a receiver no line describes, a proxy, is read the table's way, but on
        // the arm of its split that is no proxy's.
        if older.iter().any(|held| {
            held.learned == Learned::Elsewhere
                || held.learned == Learned::ProxyTrap && !self.proxy_split
        }) {
            return None;
        }
        let mut cases: Vec<FieldCase> = Vec::with_capacity(older.len() + 1);
        for held in std::iter::once(line).chain(older) {
            // A layout the name was found absent from, while the prototypes are as they were.
            if held.is_absence() {
                if held.generation == self.engine.protos
                    && !cases.iter().any(|case| case.shape == held.shape.raw())
                {
                    cases.push(FieldCase {
                        shape: held.shape.raw(),
                        capacity: rockjumper_jit::layout::Capacity::full(0),
                        slot: 0,
                        holder: FieldCase::ABSENT,
                    });
                }
                continue;
            }
            if held.learned != Learned::Slot || held.shape.is_none() {
                continue;
            }
            if held.holder.is_some() && !self.line_holds(&held, held.shape, false) {
                continue;
            }
            if cases.iter().any(|case| case.shape == held.shape.raw()) {
                continue;
            }
            let (holder, capacity) = if held.holder.is_some() {
                (
                    held.holder.raw(),
                    self.engine.objects.try_get(held.holder)?.capacity(),
                )
            } else {
                (FieldCase::OWN, self.capacity(held.shape.raw()))
            };
            cases.push(FieldCase {
                shape: held.shape.raw(),
                capacity,
                slot: held.slot,
                holder,
            });
        }
        (!cases.is_empty()).then_some(cases)
    }

    /// Whether a line learned on a prototype still says where its name is.
    ///
    /// Past its prototype count, the chain is walked as it stands ([`Builder::guard_chains`]).
    fn line_holds(
        &self,
        line: &crate::bytecode::Cache,
        receiver: crate::heap::shape::ShapeId,
        accessor: bool,
    ) -> bool {
        if line.generation == self.engine.protos {
            return true;
        }
        let Some(held) = self.engine.shapes.try_get(receiver) else {
            return false;
        };
        self.chain_finds(held.proto, line, accessor)
    }

    /// The walk of [`Builder::line_holds`], from `prototype` up.
    fn chain_finds(
        &self,
        mut prototype: crate::heap::object::ObjectId,
        line: &crate::bytecode::Cache,
        accessor: bool,
    ) -> bool {
        let shapes = &self.engine.shapes;
        for _ in 0..=crate::runtime::PROTOTYPE_WALK {
            if prototype.is_none() {
                return false;
            }
            let Some(object) = self.engine.objects.try_get(prototype) else {
                return false;
            };
            if !object.data().names_in_layout() {
                return false;
            }
            if let Some(found) = shapes.lookup(object.shape, line.key) {
                let kind = if accessor {
                    found.attributes.is_accessor()
                } else {
                    found.attributes.is_direct_data()
                };
                return prototype == line.holder && found.slot == line.slot && kind;
            }
            prototype = shapes.get(object.shape).proto;
        }
        false
    }

    /// The case a receiver's one known layout reads a name from.
    ///
    /// For a fresh object of a known class.
    fn case_on_known_layout(
        &self,
        key: Held,
        line: Option<crate::bytecode::Cache>,
    ) -> Option<Vec<FieldCase>> {
        let line = line?;
        if !self.known.plain.contains(&key) {
            return None;
        }
        let layout = *self.known.shapes.get(&key)?;
        let shapes = &self.engine.shapes;
        let id = crate::heap::shape::ShapeId::from_raw(layout);
        let held = shapes.try_get(id)?;
        if let Some(found) = shapes.lookup(id, line.key) {
            return found.attributes.is_direct_data().then(|| {
                vec![FieldCase {
                    shape: layout,
                    capacity: self.capacity(layout),
                    slot: found.slot,
                    holder: FieldCase::OWN,
                }]
            });
        }
        let mut prototype = held.proto;
        for _ in 0..=crate::runtime::PROTOTYPE_WALK {
            if prototype.is_none() {
                return None;
            }
            let object = self.engine.objects.try_get(prototype)?;
            if !object.data().names_in_layout() {
                return None;
            }
            if let Some(found) = shapes.lookup(object.shape, line.key) {
                if !found.attributes.is_direct_data() || !object.watched() {
                    return None;
                }
                return Some(vec![FieldCase {
                    shape: layout,
                    capacity: object.capacity(),
                    slot: found.slot,
                    holder: prototype.raw(),
                }]);
            }
            prototype = shapes.get(object.shape).proto;
        }
        None
    }

    /// The layouts a store site wrote its name under, as writable slots or additions.
    fn store_cases(&self, site: u32) -> Option<Vec<StoreCase>> {
        let line = self.fb.line(site as usize)?;
        let older: Vec<crate::bytecode::Cache> = self.fb.seen_at(site).to_vec();
        if older.len() >= Code::SEEN {
            return None;
        }
        let mut cases: Vec<StoreCase> = Vec::with_capacity(older.len() + 1);
        for held in std::iter::once(line).chain(older) {
            let case = match held.learned {
                Learned::Slot
                    if held.shape.is_some() && held.holder.is_none() && held.writable() =>
                {
                    StoreCase {
                        shape: held.shape.raw(),
                        capacity: self.capacity(held.shape.raw()),
                        slot: held.slot,
                        to: StoreCase::STAY,
                    }
                }
                // An addition learned under prototypes that may have moved since, checked again as
                // they stand and guarded by the generation it was checked under.
                Learned::AddProp
                    if held.shape.is_some()
                        && held.next.is_some()
                        && self.engine.addition_holds(held.shape, held.key) =>
                {
                    StoreCase {
                        shape: held.shape.raw(),
                        capacity: self.capacity(held.shape.raw()),
                        slot: held.slot,
                        to: held.next.raw(),
                    }
                }
                _ => return None,
            };
            if !cases.iter().any(|known| known.shape == case.shape) {
                cases.push(case);
            }
        }
        (!cases.is_empty()).then_some(cases)
    }

    /// A store as the receiver's one layout answers it, a writable field or an addition.
    ///
    /// `None` for an accessor, a read-only name, or a watched object's layout ([`Engine::watch`]).
    fn store_by_layout(&self, shape: u32, key: PropertyKey) -> Option<StoreCase> {
        let shapes = &self.engine.shapes;
        let layout = crate::heap::shape::ShapeId::from_raw(shape);
        let held = shapes.try_get(layout)?;
        if held.unique() {
            return None;
        }
        let capacity = held.capacity;
        if let Some(location) = shapes.lookup(layout, key) {
            let writable =
                location.attributes.is_direct_data() && location.attributes.is_writable();
            return writable.then_some(StoreCase {
                shape,
                capacity,
                slot: location.slot,
                to: StoreCase::STAY,
            });
        }
        if !self.engine.addition_holds(layout, key) {
            return None;
        }
        let to = shapes.transition(layout, key, crate::heap::shape::Attributes::DEFAULT)?;
        Some(StoreCase {
            shape,
            capacity,
            slot: shapes.get(to).location.slot,
            to: to.raw(),
        })
    }

    /// The layout every plain array starts with, `u32::MAX` before there is one.
    fn plain_array_layout(&self) -> u32 {
        self.engine
            .shapes
            .array_root_of(self.engine.realm.array_prototype)
            .map_or(u32::MAX, crate::heap::shape::ShapeId::raw)
    }

    /// The layout of an empty `{}` of the realm, whose missing elements are `undefined` while no
    /// standard prototype has one. An object of it has `Object.prototype` above it and nothing
    /// else.
    fn plain_object_layout(&self) -> u32 {
        use crate::heap::object::capacity;
        self.engine
            .shapes
            .root_of(
                self.engine.realm.object_prototype,
                capacity::plain(capacity::ORDINARY.slots()),
            )
            .map_or(u32::MAX, crate::heap::shape::ShapeId::raw)
    }

    /// `object[key]` of a dense run's element, behind the checks that make it one.
    fn get_elem(&mut self) -> Result<(), Refusal> {
        let key = self.pop();
        let object = self.pop();
        // An element of a read-only `arguments` not made, the caller's word, checked inside the
        // count. A site that lost that bet reads the object, made then.
        let object = if self.unmade(object) {
            if !self.failed(Failed::BOUNDS) && !self.failed(Failed::INT32) {
                let index = self.to_int32(key);
                self.guarded(
                    Op::CheckBounds,
                    vec![index, self.frame.special[ARGC]],
                    Repr::None,
                    Type::Never,
                );
                let element =
                    if let Some(args) = self.inline.as_ref().map(|inline| inline.args.clone()) {
                        self.argument_at(index, &args, 0)
                    } else {
                        let words =
                            self.add(Op::ArgumentsAddress, Vec::new(), Repr::Address, Type::Any);
                        self.add(
                            Op::LoadElement { doubles: false },
                            vec![words, index],
                            Repr::Tagged,
                            Type::Any,
                        )
                    };
                self.push(element);
                return Ok(());
            }
            self.arguments()
        } else {
            object
        };
        if self.keyed_getter(object, key)? {
            return Ok(());
        }
        // A proxy read by the one name or symbol the site served, its trap called straight as a
        // named read's is.
        if let Some((line, code)) = self
            .fb
            .keyed_line(self.at)
            .and_then(|site| self.proxy_trap_case(site as u32))
            && self.guard_key(key, line.key)
        {
            self.proxy_get(object, line, code);
            return Ok(());
        }
        if let Some(value) = self.keyed_read(object, key) {
            self.push(value);
            return Ok(());
        }
        // A run with holes, or read past its end, answered with the element or `undefined`.
        let array_shape = self
            .engine
            .shapes
            .array_root_of(self.engine.realm.array_prototype);
        if let Some(shape) = array_shape
            && !self.effected
            && (self.fb.saw(self.at, Code::SAW_HOLE) || self.failed(Failed::BOUNDS))
            && !self.fb.saw(self.at, Code::SAW_TYPED | Code::SAW_EXOTIC)
            && !self.failed(Failed::SHAPE)
            && !self.failed(Failed::INT32)
            && matches!(
                self.graph.node(key).ty,
                Type::Int32 | Type::Number | Type::Any
            )
        {
            // Past the run is `undefined` here, so a read that lost its bounds bet takes this path
            // rather than the engine's.
            self.guard_object(object);
            let classes = self.guard_read_kind(object, self.classes_of(object));
            self.assume_no_elements();
            self.guarded(
                Op::CheckHoleFill { shape: shape.raw() },
                vec![object],
                Repr::None,
                Type::Never,
            );
            // The check compared the layout, a store to the same array after it asks it no more.
            self.known.exact(self.held(object), shape.raw());
            let index = self.to_int32(key);
            let (run, length) = self.run_of(object);
            let doubles = classes & kind::DOUBLE_CLASS != 0;
            let value = self.guarded(
                Op::LoadElementHoley { doubles },
                vec![run, index, length],
                Repr::Tagged,
                Type::Any,
            );
            self.push(value);
            return Ok(());
        }
        if let Some(kind) = self.typed_kind(object, key) {
            let value = self.typed_value(object, key, kind);
            self.push(value);
            return Ok(());
        }
        // A view of one kind or a dense run, each in place behind a test.
        if let Some(kind) = self.view_or_run(key) {
            self.guard_object(object);
            let array = self.guarded(Op::IsArray, vec![object], Repr::Bool, Type::Bool);
            let value = self.two_ways(
                array,
                |builder| builder.dense_element(object, key),
                |builder| builder.typed_value(object, key, kind),
            );
            self.push(value);
            return Ok(());
        }
        // A string's unit, `s[i]` built as `s.charAt(i)`.
        if !self.effected
            && self.fb.saw(self.at, Code::SAW_STRING)
            && !self
                .fb
                .saw(self.at, Code::SAW_TYPED | Code::SAW_EXOTIC | Code::SAW_HOLE)
            && !self.failed(Failed::SHAPE)
            && !self.failed(Failed::BOUNDS)
            && !self.failed(Failed::INT32)
            && matches!(
                self.graph.node(key).ty,
                Type::Int32 | Type::Number | Type::Any
            )
        {
            self.guard_string(object);
            let index = self.to_int32(key);
            let units = self.add(Op::StringUnits, vec![object], Repr::Address, Type::Any);
            let length = self.add(Op::StringUnitCount, vec![object], Repr::Int32, Type::Int32);
            let operands = vec![object, index, units, length];
            let unit = self.guarded(
                Op::CharCodeAt { in_bounds: true },
                operands,
                Repr::Int32,
                Type::Int32,
            );
            let value = self.guarded(Op::UnitString, vec![unit], Repr::Tagged, Type::String);
            self.push(value);
            return Ok(());
        }
        // Not where the interpreter has seen the site read a view or anything but a run's element.
        let bets = !self.effected
            && !self.fb.saw(self.at, Code::SAW_TYPED | Code::SAW_EXOTIC)
            && !self.failed(Failed::SHAPE)
            && !self.failed(Failed::BOUNDS)
            && !self.failed(Failed::HOLE)
            && !self.failed(Failed::INT32)
            && matches!(
                self.graph.node(key).ty,
                Type::Int32 | Type::Number | Type::Any
            );
        let value = if bets {
            self.note_guess();
            self.dense_element(object, key)
        } else {
            // Anything else, a name for a key answered out of the shared table where it has the
            // answer, and the engine's read, which writes it there, where it has not.
            if rockjumper_jit::backend::counting_keyed() {
                let census = RuntimeCall::KeyedCensus {
                    code: self.id.raw(),
                    at: self.at,
                };
                self.add(
                    Op::Runtime(census),
                    vec![object, key],
                    Repr::Tagged,
                    Type::Any,
                );
            }
            let read = Op::LoadKeyed {
                table: self.table,
                code: self.id.raw(),
                at: self.at,
                receiver: false,
                holes: self.plain_array_layout(),
                plain: self.plain_object_layout(),
            };
            self.effect(read, vec![object, key], Repr::Tagged, Type::Any)
        };
        self.push(value);
        Ok(())
    }

    /// An element of a dense run, typed by the kinds the site met.
    fn dense_element(&mut self, object: NodeId, key: NodeId) -> NodeId {
        self.guard_object(object);
        let classes = self.guard_read_kind(object, self.classes_of(object));
        let index = self.to_int32(key);
        let (run, length) = self.run_of(object);
        self.check_bounds(index, length);
        let doubles = classes & kind::DOUBLE_CLASS != 0;
        let holey = classes & kind::HOLEY_CLASS != 0;
        if doubles && classes & kind::VALUE_CLASS == 0 {
            // A number out of a run that may hold doubles' own bits, as the double it is, a load.
            let hole = if holey { Hole::Leaves } else { Hole::Never };
            let op = Op::LoadDoubleElement {
                tagged: classes & (kind::SMI_CLASS | kind::NUMBER_CLASS) != 0,
                hole,
            };
            if holey {
                self.guarded(op, vec![run, index], Repr::Float64, Type::Number)
            } else {
                self.add(op, vec![run, index], Repr::Float64, Type::Number)
            }
        } else {
            let value = self.add(
                Op::LoadElement { doubles },
                vec![run, index],
                Repr::Tagged,
                Self::element_type(classes),
            );
            if holey {
                self.guarded(Op::CheckNotHole, vec![value], Repr::None, Type::Never);
            }
            value
        }
    }

    /// An element of a view of `kind`, a `Uint32` read as a word first.
    fn typed_value(&mut self, object: NodeId, key: NodeId, kind: u8) -> NodeId {
        let (base, index) = self.typed_element(object, key, kind, false);
        match kind {
            0..=5 => {
                let value = self.add(
                    Op::LoadTyped { kind },
                    vec![base, index],
                    Repr::Int32,
                    Type::Int32,
                );
                self.tag_int32(value)
            }
            6 => {
                let word = self.add(
                    Op::LoadTyped { kind: 5 },
                    vec![base, index],
                    Repr::Int32,
                    Type::Int32,
                );
                let value = self.add(Op::Uint32ToFloat64, vec![word], Repr::Float64, Type::Number);
                self.tag_float64(value)
            }
            _ => {
                let value = self.add(
                    Op::LoadTyped { kind },
                    vec![base, index],
                    Repr::Float64,
                    Type::Number,
                );
                self.tag_float64(value)
            }
        }
    }

    /// Two ways inside one instruction, joined in a phi.
    ///
    /// The cache is cleared after, since constants a way made are no one else's.
    fn two_ways(
        &mut self,
        condition: NodeId,
        then: impl FnOnce(&mut Self) -> NodeId,
        otherwise: impl FnOnce(&mut Self) -> NodeId,
    ) -> NodeId {
        let (then_to, else_to, join) = (
            self.graph.block(self.at),
            self.graph.block(self.at),
            self.graph.block(self.at),
        );
        let from = self.current.expect("an instruction in a block");
        self.graph.at_mut(then_to).predecessors.push(from);
        self.graph.at_mut(else_to).predecessors.push(from);
        self.end(End::Branch {
            condition,
            then_to,
            else_to,
        });
        let finish = |builder: &mut Self, value: NodeId| {
            let value = if builder.graph.node(value).repr == Repr::Float64 {
                builder.tag_float64(value)
            } else {
                value
            };
            let from = builder.current.expect("a way ends in a block");
            builder.graph.at_mut(join).predecessors.push(from);
            builder.end(End::Goto(join));
            value
        };
        // Each way starts from what was known on the way in, and only what both know holds after, a
        // fact the first way made names a node the second does not have.
        let known = self.known.clone();
        self.current = Some(then_to);
        self.constants.clear();
        let first = then(self);
        let first = finish(self, first);
        let first_known = std::mem::replace(&mut self.known, known);
        self.current = Some(else_to);
        self.constants.clear();
        let second = otherwise(self);
        let second = finish(self, second);
        let values = vec![first, second];
        self.current = Some(join);
        self.constants.clear();
        self.known = first_known.meet(&self.known);
        let ty = values
            .iter()
            .map(|&value| self.graph.node(value).ty)
            .fold(Type::Never, Type::meet);
        let phi = self.graph.add(Op::Phi, values, Repr::Tagged, ty, self.at);
        self.graph.at_mut(join).phis.push(phi);
        phi
    }

    /// The view kind of a site that read views of one kind and dense runs.
    fn view_or_run(&self, key: NodeId) -> Option<u8> {
        let kind = self.fb.kind_at(self.at)?;
        let bets = !self.effected
            && kind <= 8
            && self.fb.saw(self.at, Code::SAW_TYPED)
            && self.fb.dense_kind_at(self.at) != 0
            && !self.fb.saw(self.at, Code::SAW_EXOTIC)
            && !self.failed(Failed::SHAPE)
            && !self.failed(Failed::BOUNDS)
            && !self.failed(Failed::HOLE)
            && !self.failed(Failed::INT32)
            && matches!(
                self.graph.node(key).ty,
                Type::Int32 | Type::Number | Type::Any
            );
        bets.then_some(kind)
    }

    /// `object[key]` of a constant symbol whose prototypes hold a getter, read as a named read.
    fn keyed_getter(&mut self, object: NodeId, key: NodeId) -> Result<bool, Refusal> {
        let (Op::Constant(held), Op::Constant(name)) =
            (&self.graph.node(object).op, &self.graph.node(key).op)
        else {
            return Ok(false);
        };
        let (held, name) = (Value::from_bits(*held), Value::from_bits(*name));
        if !held.is_object()
            || !name.is_symbol()
            || self.effected
            || !self.last_micro
            || self.failed(Failed::SHAPE)
        {
            return Ok(false);
        }
        let key = PropertyKey::Symbol(crate::heap::object::SymbolId::from_raw(name.as_handle()));
        let ordinary = |engine: super::view::View<'_>, id: crate::heap::object::ObjectId| {
            matches!(
                *engine.objects.get(id).data(),
                crate::heap::object::ObjectData::Ordinary { .. }
                    | crate::heap::object::ObjectData::Function { .. }
            )
        };
        let receiver = crate::heap::object::ObjectId::from_raw(held.as_handle());
        if !ordinary(self.engine, receiver) {
            return Ok(false);
        }
        let shape = self.engine.objects.get(receiver).shape;
        if self.engine.shapes.lookup(shape, key).is_some() {
            return Ok(false);
        }
        let mut holder = self.engine.shapes.get(shape).proto;
        for _ in 0..crate::runtime::PROTOTYPE_WALK {
            if holder.is_none() || !ordinary(self.engine, holder) {
                return Ok(false);
            }
            let held = self.engine.objects.get(holder);
            if let Some(location) = self.engine.shapes.lookup(held.shape, key) {
                // A data property is the shared table's to answer. Only a getter is written out.
                let getter = self.engine.slot(held, location.slot);
                if !location.attributes.is_accessor() || !getter.is_object() {
                    return Ok(false);
                }
                let Some(code) = self.plain_body(getter.as_handle()) else {
                    return Ok(false);
                };
                self.getters(
                    object,
                    &[GetterCase {
                        shape: shape.raw(),
                        function: getter.as_handle(),
                        code,
                        own: None,
                    }],
                    special::INLINED,
                )?;
                return Ok(true);
            }
            holder = self.engine.shapes.get(held.shape).proto;
        }
        Ok(false)
    }

    /// The typed array kind a site has only met, where it may bet on one.
    ///
    /// A constant view says its kind itself, so the site need not have run.
    fn typed_kind(&self, object: NodeId, key: NodeId) -> Option<u8> {
        let constant = self
            .constant_view(object)
            .map(|(_, [_, packed], _)| (packed >> 32) as u8);
        let kind = constant.or_else(|| self.fb.kind_at(self.at))?;
        // Not where the site has met a dense run as well, the keyed read takes either in place
        // ([`Op::LoadKeyed`]).
        let bets = !self.effected
            && kind <= 8
            && (constant.is_some() || self.fb.saw(self.at, Code::SAW_TYPED))
            && self.fb.dense_kind_at(self.at) == 0
            && !self.fb.saw(self.at, Code::SAW_EXOTIC)
            && !self.failed(Failed::SHAPE)
            && !self.failed(Failed::BOUNDS)
            && !self.failed(Failed::INT32)
            && matches!(
                self.graph.node(key).ty,
                Type::Int32 | Type::Number | Type::Any
            );
        bets.then_some(kind)
    }

    /// A constant typed array's elements and count, held as constants against the validity byte.
    fn constant_window(
        &mut self,
        object: NodeId,
        kind: Option<u8>,
        write: bool,
    ) -> Option<(u64, u32, u32)> {
        let (index, [base, packed], handle) = self.constant_view(object)?;
        let held = (packed >> 32) as u8;
        let immutable = packed >> 40 & 1 != 0;
        if held == rockjumper_jit::layout::WINDOW_NONE
            || kind.is_some_and(|kind| kind != held)
            || (write && immutable)
        {
            return None;
        }
        if !self.depend(Dependency::Window {
            index,
            window: [base, packed],
        }) {
            return None;
        }
        Some((base, packed as u32, handle))
    }

    /// The window of a constant object as the engine says it now.
    fn constant_view(&self, object: NodeId) -> Option<(u32, [u64; 2], u32)> {
        let Op::Constant(bits) = self.graph.node(object).op else {
            return None;
        };
        let value = Value::from_bits(bits);
        if !value.is_object() {
            return None;
        }
        let crate::heap::object::ObjectData::Internal(index) = *self
            .engine
            .objects
            .try_get(crate::heap::object::ObjectId::from_raw(value.as_handle()))?
            .data()
        else {
            return None;
        };
        Some((index, self.engine.jit.window(index)?, value.as_handle()))
    }

    /// The checks that make `view`'s bytes from `offset` an element of `kind`.
    fn raw_element(
        &mut self,
        view: NodeId,
        offset: NodeId,
        kind: u8,
        write: bool,
    ) -> (NodeId, NodeId) {
        let raw = rockjumper_jit::layout::WINDOW_RAW;
        let (base, length) =
            if let Some((base, length, owner)) = self.constant_window(view, Some(raw), write) {
                (
                    self.add(
                        Op::AddressConstant {
                            address: base,
                            owner,
                        },
                        Vec::new(),
                        Repr::Address,
                        Type::Any,
                    ),
                    self.add(
                        Op::Int32Constant(length as i32),
                        Vec::new(),
                        Repr::Int32,
                        Type::Int32,
                    ),
                )
            } else {
                self.guard_object(view);
                let window = self.add(Op::ViewWindow, vec![view], Repr::Address, Type::Any);
                self.guarded(
                    Op::CheckTypedView {
                        kind: Some(raw),
                        write,
                    },
                    vec![view, window],
                    Repr::None,
                    Type::Never,
                );
                (
                    self.add(Op::ViewBase, vec![view, window], Repr::Address, Type::Any),
                    self.add(Op::ViewLength, vec![view, window], Repr::Int32, Type::Int32),
                )
            };
        let at = self.to_int32(offset);
        // The first byte inside, which also refuses a negative offset compared unsigned, and the
        // last one.
        self.guarded(Op::CheckBounds, vec![at, length], Repr::None, Type::Never);
        let rest = match kind {
            0..=2 => 0,
            3 | 4 => 1,
            5..=7 => 3,
            _ => 7,
        };
        if rest > 0 {
            let rest = self.add(
                Op::Int32Constant(rest),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
            );
            let last = self.add(
                Op::Int32AddWrapped,
                vec![at, rest],
                Repr::Int32,
                Type::Int32,
            );
            self.guarded(Op::CheckBounds, vec![last, length], Repr::None, Type::Never);
        }
        (base, at)
    }

    /// The byte order of a `DataView` access.
    fn byte_order(
        &mut self,
        kind: u8,
        little: Option<NodeId>,
    ) -> (rockjumper_jit::opt::graph::ByteOrder, Option<NodeId>) {
        use rockjumper_jit::opt::graph::ByteOrder;
        let Some(little) = little.filter(|_| kind > 2) else {
            return (ByteOrder::Big, None);
        };
        match self.graph.node(little).op {
            Op::Constant(bits) if bits == TRUE => (ByteOrder::Little, None),
            Op::Constant(bits) if bits == FALSE || bits == UNDEFINED => (ByteOrder::Big, None),
            _ => {
                let truth = self.truthy(little);
                (ByteOrder::Given, Some(truth))
            }
        }
    }

    /// The checks that make `object[key]` an element of a typed array of this kind.
    fn typed_element(
        &mut self,
        object: NodeId,
        key: NodeId,
        kind: u8,
        write: bool,
    ) -> (NodeId, NodeId) {
        if let Some((base, length, owner)) = self.constant_window(object, Some(kind), write) {
            let index = self.to_int32(key);
            let base = self.add(
                Op::AddressConstant {
                    address: base,
                    owner,
                },
                Vec::new(),
                Repr::Address,
                Type::Any,
            );
            let length = self.add(
                Op::Int32Constant(length as i32),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
            );
            self.guarded(
                Op::CheckBounds,
                vec![index, length],
                Repr::None,
                Type::Never,
            );
            return (base, index);
        }
        // A view checked already keeps its base and length, only the index is asked again.
        let held = self.held(object);
        if let Some(view) = self.known.views.get(&held).copied()
            && view.kind == kind
            && (view.write || !write)
        {
            let index = self.to_int32(key);
            self.guarded(
                Op::CheckBounds,
                vec![index, view.length],
                Repr::None,
                Type::Never,
            );
            return (view.base, index);
        }
        self.guard_object(object);
        let window = self.add(Op::ViewWindow, vec![object], Repr::Address, Type::Any);
        self.guarded(
            Op::CheckTypedView {
                kind: Some(kind),
                write,
            },
            vec![object, window],
            Repr::None,
            Type::Never,
        );
        let index = self.to_int32(key);
        let base = self.add(Op::ViewBase, vec![object, window], Repr::Address, Type::Any);
        let length = self.add(
            Op::ViewLength,
            vec![object, window],
            Repr::Int32,
            Type::Int32,
        );
        self.guarded(
            Op::CheckBounds,
            vec![index, length],
            Repr::None,
            Type::Never,
        );
        self.known.views.insert(
            held,
            View {
                kind,
                write,
                base,
                length,
            },
        );
        (base, index)
    }

    /// `object[key] = value` over a present element of a dense run, behind its checks.
    ///
    /// A hole is filled in place too where the array is plain ([`Op::CheckHoleFill`]).
    fn set_elem(&mut self, object: NodeId, key: NodeId, value: NodeId) {
        // `Uint8Clamped` rounds to even, which no store here does.
        if let Some(kind) = self.typed_kind(object, key).filter(|&kind| kind != 2) {
            // The value first, a check on it may leave, and nothing may once the store is made.
            let stored = if kind <= 6 {
                self.truncated(value, None)
            } else {
                self.to_float64(value)
            };
            let (base, index) = self.typed_element(object, key, kind, true);
            self.add(
                Op::StoreTyped { kind },
                vec![base, index, stored],
                Repr::None,
                Type::Never,
            );
            self.effected = true;
            return;
        }
        if self.keyed_write(object, key, value) {
            return;
        }
        let fills = self.fb.saw(self.at, Code::SAW_HOLE);
        let array_shape = self
            .engine
            .shapes
            .array_root_of(self.engine.realm.array_prototype);
        // A site that appends writes in the run or one past it, the array growing as needed.
        if let Some(shape) = array_shape
            && self.fb.saw(self.at, Code::SAW_APPEND)
            && !self.effected
            && !self.fb.saw(self.at, Code::SAW_TYPED | Code::SAW_EXOTIC)
            && !self.failed(Failed::SHAPE)
            && !self.failed(Failed::INT32)
            && matches!(
                self.graph.node(key).ty,
                Type::Int32 | Type::Number | Type::Any
            )
        {
            self.guard_object(object);
            let index = self.to_int32(key);
            let numbers = self.graph.node(value).ty.may_be_double();
            let doubles = self.appends_doubles();
            self.assume_no_elements();
            self.guarded(
                Op::StoreElementAppend {
                    shape: shape.raw(),
                    numbers,
                    doubles,
                },
                vec![object, index, value],
                Repr::None,
                Type::Never,
            );
            self.runs_moved();
            self.kinds_widened(Some(value));
            self.effected = true;
            return;
        }
        let bets = !self.effected
            && !self.fb.saw(self.at, Code::SAW_TYPED | Code::SAW_EXOTIC)
            && !self.failed(Failed::SHAPE)
            && !self.failed(Failed::BOUNDS)
            && !self.failed(Failed::HOLE)
            && !self.failed(Failed::INT32)
            && matches!(
                self.graph.node(key).ty,
                Type::Int32 | Type::Number | Type::Any
            );
        // The layout a hole is filled in, the receiver's own or the plain array's.
        let seen = self.classes_of(object);
        let fill_shape = if bets && (fills || seen & kind::HOLEY_CLASS != 0) {
            self.fill_layout(object)
                .or_else(|| array_shape.map(crate::heap::arena::Id::raw))
        } else {
            None
        };
        let bets = bets && (!fills || fill_shape.is_some());
        if !bets {
            // A name for a key written as the shared table says, and the engine's write, which
            // writes an addition into the table, where it says nothing.
            let write = Op::StoreKeyed {
                table: self.table,
                code: self.id.raw(),
                at: self.at,
                holes: self.plain_array_layout(),
            };
            self.effect(write, vec![object, key, value], Repr::None, Type::Never);
            return;
        }
        self.note_guess();
        self.guard_object(object);
        self.guarded(Op::CheckArray, vec![object], Repr::None, Type::Never);
        // Exactly the classes the site met where each takes the value, else every readable class.
        let classes = if self.admit(seen, value) == Admit::None {
            seen
        } else {
            Self::readable(seen)
        };
        self.guard_kind_to_write(object, classes, seen & classes);
        let index = self.to_int32(key);
        let (run, length) = self.run_of(object);
        self.check_bounds(index, length);
        match fill_shape {
            Some(shape) => {
                self.assume_no_elements();
                self.guarded(
                    Op::CheckHoleFill { shape },
                    vec![object],
                    Repr::None,
                    Type::Never,
                );
                self.known.exact(self.held(object), shape);
            }
            // A packed run has no hole to fill.
            None if classes & kind::HOLEY_CLASS != 0 => {
                let doubles = classes & kind::DOUBLE_CLASS != 0;
                if doubles && classes & kind::VALUE_CLASS == 0 {
                    // A run of numbers' hole asked of its word, no box made of what is there.
                    let op = Op::LoadDoubleElement {
                        tagged: classes & (kind::SMI_CLASS | kind::NUMBER_CLASS) != 0,
                        hole: Hole::Leaves,
                    };
                    self.guarded(op, vec![run, index], Repr::Float64, Type::Number);
                } else {
                    let held = self.add(
                        Op::LoadElement { doubles },
                        vec![run, index],
                        Repr::Tagged,
                        Type::Any,
                    );
                    self.guarded(Op::CheckNotHole, vec![held], Repr::None, Type::Never);
                }
            }
            None => {}
        }
        // A value every possible kind takes widens nothing. A number into a possible smi run widens
        // it once first ([`Op::WidenToNumbers`]), where the site has met runs of numbers.
        let key = self.held(object);
        let known = self.known.kinds.get(&key).copied().unwrap_or(classes);
        // Where double runs hold raw bits, only a site that met double runs widens up front.
        let up_front = if self.graph.raw_doubles {
            seen & kind::DOUBLE_CLASS != 0
        } else {
            seen & kind::NUMBER_CLASS != 0
        };
        let admit = match self.admit(known, value) {
            Admit::Number | Admit::Double if up_front => {
                let raw = self.graph.raw_doubles;
                self.add(
                    Op::WidenToNumbers { raw },
                    vec![object],
                    Repr::None,
                    Type::Never,
                );
                self.kinds_widened(Some(value));
                if raw {
                    self.numbers_made_doubles();
                }
                let now = if raw {
                    known & !(kind::SMI_CLASS | kind::NUMBER_CLASS) | kind::DOUBLE_CLASS
                } else {
                    known & !kind::SMI_CLASS | kind::NUMBER_CLASS
                };
                self.known.kinds.insert(key, now);
                Admit::None
            }
            admit => admit,
        };
        // A number into a run that holds nothing but numbers writes no cell that holds an object,
        // so a read of an object out of another run stays where it is.
        let numbers = self.graph.node(value).ty.is_number() && known & kind::VALUE_CLASS == 0;
        // A run that may be a double one of doubles' own bits, or may become one by the widening up
        // front, is written as its words are.
        let now = self.known.kinds.get(&key).copied().unwrap_or(known);
        let doubles = (known | now) & kind::DOUBLE_CLASS != 0;
        if doubles
            && admit == Admit::None
            && numbers
            && now & (kind::SMI_CLASS | kind::NUMBER_CLASS | kind::VALUE_CLASS) == 0
        {
            // A number into a run that is a double one, its double, never boxed.
            let number = self.to_float64(value);
            self.add(
                Op::StoreDoubleElement,
                vec![run, index, number],
                Repr::None,
                Type::Never,
            );
            self.effected = true;
            return;
        }
        self.add(
            Op::StoreElement {
                admit,
                numbers,
                doubles,
            },
            vec![object, run, index, value],
            Repr::None,
            Type::Never,
        );
        if admit != Admit::None {
            self.kinds_widened(Some(value));
        }
        self.effected = true;
    }

    /// The layout of an array whose holes are filled in place.
    ///
    /// Its prototypes hold no index.
    fn fill_layout(&mut self, object: NodeId) -> Option<u32> {
        // The receiver's one layout where it is known, made here or checked, else the one the site
        // has filled holes of, checked here.
        let key = self.held(object);
        let known = self
            .known
            .possible(key)
            .and_then(|layouts| match layouts[..] {
                [layout] => Some(layout),
                _ => None,
            });
        let layout = known.or_else(|| self.fb.fill_layout_at(self.at))?;
        let array_prototype = self.engine.realm.array_prototype;
        let mut prototype = self
            .engine
            .shapes
            .try_get(crate::heap::shape::ShapeId::from_raw(layout))?
            .proto;
        let mut chain = Vec::new();
        while prototype != array_prototype {
            if prototype.is_none() || chain.len() >= crate::runtime::PROTOTYPE_WALK {
                return None;
            }
            let held = self.engine.objects.try_get(prototype)?;
            if !held.watched()
                || !held.elements.is_empty()
                || !self.engine.ordinary_indexed(prototype)
            {
                return None;
            }
            chain.push(prototype);
            prototype = self.engine.shapes.get(held.shape).proto;
        }
        self.validity_byte()?;
        for prototype in chain {
            self.depend_layout(prototype.raw());
        }
        if known.is_none() {
            self.guard_shape(object, layout);
        }
        Some(layout)
    }

    /// `object.name = value`, the learned own slot, and anything else the engine's way.
    fn set_prop(&mut self, site: u32, keep: bool) {
        let value = self.pop();
        let object = self.pop();
        self.store_property(object, value, site, false);
        if keep {
            self.push(value);
        }
    }

    /// `object.name = value` through the site's line, the value left to the caller.
    ///
    /// `keyed` is a computed access's site, whose line the engine must not be handed to write by,
    /// since the key it names may change. Answers whether anything was written, which `keyed`
    /// alone can leave undone.
    fn store_property(&mut self, object: NodeId, value: NodeId, site: u32, keyed: bool) -> bool {
        let line = self.fb.line(site as usize);
        // A computed key's site bets whatever an earlier compile lost at it, which may be an
        // array's store the site never made, and gives up as any site does by `given_up`.
        let failed = !keyed && self.failed(Failed::SHAPE);
        // After an earlier micro ran a program, the write goes through the table rather than deopt.
        if self.effected {
            if keyed {
                return false;
            }
            self.named_store(object, value, site, line);
            return true;
        }
        if let Some(line) = line
            && line.has_key()
            && self.holds_already(object, line.key, value)
        {
            return true;
        }
        // A receiver of known layout is written as its layout says.
        let key = self.held(object);
        if let Some(line) = line
            && line.learned != Learned::Nothing
            && let Some(&shape) = self.known.shapes.get(&key)
            && let Some(case) = self.store_by_layout(shape, line.key)
        {
            let value = self.fitted(self.case_owner(case), value);
            if case.adds() {
                self.guard_chains(&[case.shape]);
                self.guard_plain(object);
                self.add_field(case.slot, case.to, case.capacity, vec![object, value]);
                self.known.exact(key, case.to);
            } else {
                self.guarded(
                    Op::StoreField {
                        slot: case.slot,
                        capacity: case.capacity,
                    },
                    vec![object, value],
                    Repr::None,
                    Type::Never,
                );
            }
            self.known.fields.retain(|&(_, slot), _| slot != case.slot);
            self.known.fields.insert((key, case.slot), value);
            self.effected = true;
            return true;
        }
        let cases = if self.generic
            || feedback::given_up(self.engine, self.id, Site::instruction(self.at))
        {
            None
        } else {
            self.store_cases(site)
        };
        let open = cases
            .as_ref()
            .is_some_and(|cases| self.open_layouts(cases.iter().map(|case| case.shape)));
        let polymorphic =
            cases.filter(|cases| cases.len() <= POLYMORPHIC_MOST || !(keyed || open || failed));
        // A megamorphic or open-set site writes through the shared table.
        let megamorphic = open || self.fb.seen_at(site).len() >= Code::SEEN;
        match line {
            // A write under more than one layout, to a slot the object has or adding the name, one
            // node and a compare per layout, behind the prototypes' generation where any case adds.
            Some(_) if polymorphic.as_ref().is_some_and(|cases| cases.len() > 1) => {
                let cases = polymorphic.expect("just asked");
                // Where a dispatch left several layouts, only theirs, behind one guard and a store.
                let (cases, covered) = self.known_cases(key, cases, |case| case.shape);
                if cases
                    .iter()
                    .all(|case| !case.adds() && case.slot == cases[0].slot)
                    && Self::one_place(cases.iter().map(|case| (case.slot, case.capacity)))
                {
                    if !covered {
                        self.guard_layouts(object, cases.iter().map(|case| case.shape).collect());
                    }
                    let (slot, capacity) = (cases[0].slot, cases[0].capacity);
                    let owners: Vec<_> = cases
                        .iter()
                        .map(|&case| (case.shape, self.case_owner(case)))
                        .collect();
                    let value = self.fitted_all(object, owners, value);
                    self.guarded(
                        Op::StoreField { slot, capacity },
                        vec![object, value],
                        Repr::None,
                        Type::Never,
                    );
                    self.known.fields.retain(|&(_, held), _| held != slot);
                    self.known.fields.insert((key, slot), value);
                    self.effected = true;
                    return true;
                }
                self.guard_object(object);
                self.guard_chains(
                    &cases
                        .iter()
                        .filter(|case| case.adds())
                        .map(|case| case.shape)
                        .collect::<Vec<_>>(),
                );
                for case in &cases {
                    self.known.fields.retain(|&(_, slot), _| slot != case.slot);
                }
                // Past the store the object has the layout its case leads to.
                let after = cases
                    .iter()
                    .map(|case| if case.adds() { case.to } else { case.shape })
                    .collect();
                let owners: Vec<_> = cases
                    .iter()
                    .map(|&case| (case.shape, self.case_owner(case)))
                    .collect();
                let stored = self.fitted_all(object, owners, value);
                let cases = cases.into_boxed_slice();
                self.guarded(
                    Op::StorePolymorphic { cases },
                    vec![object, stored],
                    Repr::None,
                    Type::Never,
                );
                self.known.one_of(key, after);
                self.effected = true;
            }
            Some(line)
                if !megamorphic
                    && !failed
                    && line.learned == Learned::Slot
                    && line.shape.is_some()
                    && line.holder.is_none()
                    && line.writable() =>
            {
                self.guard_shape(object, line.shape.raw());
                let capacity = self.capacity(line.shape.raw());
                let stored = self.fitted(self.slot_owner(line.shape.raw(), line.slot), value);
                self.guarded(
                    Op::StoreField {
                        slot: line.slot,
                        capacity,
                    },
                    vec![object, stored],
                    Repr::None,
                    Type::Never,
                );
                // Any object may be this one, what was known of the slot is known of this one only.
                self.known.fields.retain(|&(_, slot), _| slot != line.slot);
                self.known.fields.insert((key, line.slot), value);
                self.effected = true;
            }
            // A setter up the chain, called on the receiver with the value.
            Some(line)
                if !keyed
                    && !megamorphic
                    && !failed
                    && line.learned == Learned::Getter
                    && line.next.is_some()
                    && line.holder.is_some()
                    && self.line_holds(&line, line.next, true)
                    && self.engine.is_callable(
                        self.engine
                            .slot(self.engine.objects.get(line.holder), line.slot + 1),
                    ) =>
            {
                let layouts = self.setter_layouts(site, line);
                if let [layout] = layouts[..] {
                    self.guard_shape(object, layout);
                } else {
                    self.guard_layouts(object, layouts.clone());
                }
                self.guard_chains(&layouts);
                let setter = self.load_slot(None, line.holder.raw(), line.slot + 1);
                if !self.fast_host_setter(line, setter, object, value)
                    && self
                        .spec_host_accessor(line.holder, line.slot + 1, setter, object, Some(value))
                        .is_none()
                {
                    self.effect(
                        Op::Invoke { argc: 1 },
                        vec![setter, object, value],
                        Repr::Tagged,
                        Type::Any,
                    );
                }
            }
            // A property added from the layout the site learned the addition from.
            Some(line)
                if !megamorphic
                    && !failed
                    && line.learned == Learned::AddProp
                    && line.shape.is_some()
                    && line.next.is_some()
                    && (line.generation == self.engine.protos
                        || self.engine.addition_holds(line.shape, line.key)) =>
            {
                self.guard_shape(object, line.shape.raw());
                self.guard_chains(&[line.shape.raw()]);
                self.guard_plain(object);
                // The layout the addition leads to owns the field it adds.
                let stored = self.fitted(Some(line.next), value);
                self.add_field(
                    line.slot,
                    line.next.raw(),
                    self.capacity(line.next.raw()),
                    vec![object, stored],
                );
                self.effected = true;
                self.known.fields.retain(|&(_, slot), _| slot != line.slot);
                self.known.fields.insert((key, line.slot), value);
                self.known.exact(key, line.next.raw());
            }
            // `array.length = n` at a site that has written an array's, a plain array shortened or
            // told the length it has, where the code is, and the engine's write for anything else.
            Some(line)
                if !keyed
                    && line.learned == Learned::ArrayLength
                    && line.key == self.engine.length_key()
                    && self.engine.realm.array_shape.is_some() =>
            {
                let write = Op::StoreArrayLength {
                    array: self.engine.realm.array_shape.raw(),
                    code: self.id.raw(),
                    cache: site,
                };
                self.effect(write, vec![object, value], Repr::None, Type::Never);
            }
            // Anything else, the shared table probed where the code is and the engine's write where
            // it has no answer. A site that has never run leaves first.
            _ if keyed => return false,
            _ => {
                self.leave_if_never_ran(site, line);
                self.named_store(object, value, site, line);
            }
        }
        true
    }

    /// A named write that never runs the instruction again, through the table or `set_named`.
    fn named_store(
        &mut self,
        object: NodeId,
        value: NodeId,
        site: u32,
        line: Option<crate::bytecode::Cache>,
    ) {
        let key = line
            .map_or(PropertyKey::Index(u32::MAX), |line| line.key)
            .word();
        // What stores learned is kept apart from what reads did.
        let probe = (Engine::probe_of_name(key) as u32)
            .wrapping_add(rockjumper_jit::layout::KNOWN_STORE_SALT);
        let write = Op::StoreMegamorphic {
            table: self.table,
            key,
            probe,
            code: self.id.raw(),
            cache: site,
        };
        self.effect(write, vec![object, value], Repr::None, Type::Never);
    }

    /// A field defined by the learned transition, a definition asks no prototype.
    fn define_prop(&mut self, index: u32, object: NodeId, value: NodeId) {
        let line = self.fb.line(index as usize);
        if self.define_polymorphic(index, object, value) {
            return;
        }
        match line {
            Some(line)
                if !self.failed(Failed::SHAPE)
                    && line.learned == Learned::Definition
                    && line.shape.is_some()
                    && line.next.is_some() =>
            {
                self.guard_shape(object, line.shape.raw());
                self.guard_plain(object);
                let value = self.fitted(Some(line.next), value);
                self.add_field(
                    line.slot,
                    line.next.raw(),
                    self.capacity(line.next.raw()),
                    vec![object, value],
                );
                self.effected = true;
                let key = self.held(object);
                self.known.fields.retain(|&(_, slot), _| slot != line.slot);
                self.known.fields.insert((key, line.slot), value);
                self.known.exact(key, line.next.raw());
            }
            _ => {
                let call = RuntimeCall::DefineProp {
                    code: self.id.raw(),
                    index,
                };
                self.effect(
                    Op::Runtime(call),
                    vec![object, value],
                    Repr::None,
                    Type::Never,
                );
            }
        }
    }

    /// A field defined on objects of several layouts, one compare per layout.
    fn define_polymorphic(&mut self, index: u32, object: NodeId, value: NodeId) -> bool {
        let Some(line) = self.fb.line(index as usize) else {
            return false;
        };
        let older = self.fb.seen_at(index);
        if older.is_empty() || older.len() >= Code::SEEN || self.failed(Failed::SHAPE) {
            return false;
        }
        let mut cases: Vec<StoreCase> = Vec::with_capacity(older.len() + 1);
        for held in std::iter::once(line).chain(older) {
            if held.learned != Learned::Definition
                || held.shape.is_none()
                || held.next.is_none()
                || held.key != line.key
            {
                return false;
            }
            if !cases.iter().any(|known| known.shape == held.shape.raw()) {
                cases.push(StoreCase {
                    shape: held.shape.raw(),
                    capacity: self.capacity(held.shape.raw()),
                    slot: held.slot,
                    to: held.next.raw(),
                });
            }
        }
        if cases.len() < 2 {
            return false;
        }
        self.guard_object(object);
        let owners: Vec<_> = cases
            .iter()
            .map(|&case| (case.shape, self.case_owner(case)))
            .collect();
        let stored = self.fitted_all(object, owners, value);
        let key = self.held(object);
        for case in &cases {
            self.known.fields.retain(|&(_, slot), _| slot != case.slot);
        }
        let after = cases.iter().map(|case| case.to).collect();
        self.guarded(
            Op::StorePolymorphic {
                cases: cases.into_boxed_slice(),
            },
            vec![object, stored],
            Repr::None,
            Type::Never,
        );
        self.known.one_of(key, after);
        self.effected = true;
        true
    }

    /// The activation's `arguments` object, made once from the caller's words.
    ///
    /// Where ways that made it and ways that did not meet, the hole is asked about.
    fn arguments(&mut self) -> NodeId {
        let at = self
            .uses
            .arguments
            .expect("a body that mentions `arguments`");
        let current = self.frame.special[at];
        if self.graph.node(current).ty == Type::Object {
            return current;
        }
        let made = if self.graph.node(current).op == Op::Constant(EMPTY_BITS) {
            self.make_arguments()
        } else {
            let empty = self.constant(EMPTY_BITS);
            let none = self.add(Op::SameBits, vec![current, empty], Repr::Bool, Type::Bool);
            let (then_to, join) = (self.graph.block(self.at), self.graph.block(self.at));
            let from = self.current.expect("`arguments` in a block");
            self.graph.at_mut(then_to).predecessors.push(from);
            self.graph.at_mut(join).predecessors.push(from);
            let known = self.known.clone();
            self.end(End::Branch {
                condition: none,
                then_to,
                else_to: join,
            });
            self.current = Some(then_to);
            self.known = known;
            let fresh = self.make_arguments();
            let made_from = self.current.expect("the block that made it");
            self.graph.at_mut(join).predecessors.push(made_from);
            let after = self.known.clone();
            self.end(End::Goto(join));
            self.current = Some(join);
            self.known = after;
            let phi = self.graph.add(
                Op::Phi,
                vec![current, fresh],
                Repr::Tagged,
                Type::Object,
                self.at,
            );
            self.graph.at_mut(join).phis.push(phi);
            phi
        };
        self.frame.special[at] = made;
        made
    }

    /// `f.apply(t, array)` and `Reflect.apply(f, t, array)` as a call of `f` with the elements.
    fn apply_array(&mut self, argc: u32, inputs: &[NodeId]) -> Option<NodeId> {
        use rockjumper_jit::opt::graph::ApplyKind;
        let realm = &self.engine.realm;
        // Where `f` is among the operands, after the function called and its receiver.
        let (apply, kind, target) = match argc {
            2 => (realm.function_apply, ApplyKind::Apply, 1),
            3 => (realm.reflect_apply, ApplyKind::Reflect, 2),
            _ => return None,
        };
        if apply.is_none()
            || self.effected
            || self.failed(Failed::SHAPE)
            || self.sole_callee() != Some(apply.raw())
        {
            return None;
        }
        let shape = self
            .engine
            .shapes
            .array_root_of(self.engine.realm.array_prototype)?;
        let expected = self.constant(Value::object(apply.raw()).bits());
        let same = self.add(
            Op::StrictEqual { content: false },
            vec![inputs[0], expected],
            Repr::Bool,
            Type::Bool,
        );
        self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
        let call = RuntimeCall::ApplyArray {
            shape: shape.raw(),
            kind,
        };
        Some(self.effect(
            Op::Runtime(call),
            vec![inputs[target], inputs[target + 1], inputs[target + 2]],
            Repr::Tagged,
            Type::Any,
        ))
    }

    /// `f.bind(t, …)` of a closure of a plain layout the body made ([`RuntimeCall::Bind`]).
    ///
    /// A call of it is the target's ([`Builder::unbind_call`]), and where nothing else reads it the
    /// hand-backs alone make it (`rockjumper_jit::opt::bound`).
    fn bind_closure(&mut self, argc: u32, inputs: &[NodeId]) -> Option<NodeId> {
        let bind = self.engine.realm.function_bind;
        let count = argc.saturating_sub(1);
        if bind.is_none()
            || count > rockjumper_jit::opt::graph::BOUND_MOST
            || self.failed(Failed::SHAPE)
        {
            return None;
        }
        let Op::NewClosure { shape, .. } = self.graph.node(*inputs.get(1)?).op else {
            return None;
        };
        let plain = [ClosureLayout::Plain, ClosureLayout::Constructor]
            .map(|layout| self.engine.realm.closure_shapes[layout as usize].raw());
        if !plain.contains(&shape) {
            return None;
        }
        let expected = self.constant(Value::object(bind.raw()).bits());
        if inputs[0] != expected {
            let same = self.add(
                Op::StrictEqual { content: false },
                vec![inputs[0], expected],
                Repr::Bool,
                Type::Bool,
            );
            self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
        }
        let this = match inputs.get(2) {
            Some(&this) => this,
            None => self.constant(UNDEFINED),
        };
        let mut made = vec![inputs[1], this];
        made.extend_from_slice(inputs.get(3..).unwrap_or_default());
        Some(self.effect(
            Op::Runtime(RuntimeCall::Bind { count }),
            made,
            Repr::Tagged,
            Type::Object,
        ))
    }

    /// A call of a bound function the body made ([`Builder::bind_closure`]), written out as the
    /// call of its target on its `this` with its arguments first. Answers the call's arguments.
    fn unbind_call(&mut self, argc: u32) -> u32 {
        let at = self.frame.stack.len() - argc as usize - 2;
        let held = self.graph.node(self.frame.stack[at]);
        let Op::Runtime(RuntimeCall::Bind { count }) = held.op else {
            return argc;
        };
        let made = held.inputs.clone();
        self.frame.stack[at] = made[0];
        self.frame.stack[at + 1] = made[1];
        for (offset, &argument) in made[2..].iter().enumerate() {
            self.frame.stack.insert(at + 2 + offset, argument);
        }
        argc + count
    }

    /// `Array.prototype.slice.call(arguments, k)` of an `arguments` never made, the arguments from
    /// `k` on as a rest parameter's array is made ([`arguments_read_only`]).
    ///
    /// The callee is checked to be `slice`, any other is called with the object made on the way
    /// back.
    fn arguments_slice(&mut self, argc: u32, inputs: &[NodeId]) -> Option<NodeId> {
        let from = self.sliced_from(argc, inputs)?;
        let slice = self.constant(Value::object(self.engine.realm.array_slice.raw()).bits());
        if inputs[0] != slice {
            let same = self.add(
                Op::StrictEqual { content: false },
                vec![inputs[0], slice],
                Repr::Bool,
                Type::Bool,
            );
            self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
        }
        Some(self.rest_array(from))
    }

    /// Whether the `arguments` read here is handed to `slice.call` from a constant index, which
    /// for a read-only one is past the mapped parameters ([`arguments_read_only`]).
    fn sliced_past_parameters(&self) -> bool {
        let at = self.at as usize;
        let micros_at = |at: usize| self.code.instrs.get(at).map(|&instr| decode(instr));
        matches!(micros_at(at + 1).as_deref(), Some(&[Micro::Int(_)]))
            && matches!(
                micros_at(at + 2).as_deref(),
                Some(&[Micro::Call { argc: 2 }])
            )
    }

    /// Where a call with `inputs` of `slice` on a read-only `arguments` starts, a constant index.
    ///
    /// The site's feedback names no callee but `slice` and the `call` it was called by, another
    /// would be inlined with the object unmade.
    fn sliced_from(&self, argc: u32, inputs: &[NodeId]) -> Option<u32> {
        let (slice, call) = (
            self.engine.realm.array_slice,
            self.engine.realm.function_call,
        );
        if argc > 1
            || slice.is_none()
            || !self.unmade(*inputs.get(1)?)
            || self
                .fb
                .callees_at(self.at)
                .iter()
                .any(|&callee| callee != slice.raw() && callee != call.raw())
        {
            return None;
        }
        match inputs.get(2).map(|&first| &self.graph.node(first).op) {
            None => Some(0),
            Some(&Op::Int32Constant(from)) => u32::try_from(from).ok(),
            Some(&Op::Constant(bits)) => u32::try_from(Value::from_bits(bits).as_int()?).ok(),
            Some(_) => None,
        }
    }

    /// `Object.create(p)` of a constant prototype, made in place.
    ///
    /// `p` is a watched prototype or `null`, and a second argument only where it is `undefined`.
    fn object_create(&mut self, argc: u32, inputs: &[NodeId]) -> Option<NodeId> {
        let create = self.engine.realm.object_create;
        if !(1..=2).contains(&argc)
            || create.is_none()
            || self.effected
            || self.failed(Failed::SHAPE)
            || self.sole_callee() != Some(create.raw())
        {
            return None;
        }
        if argc == 2 && !matches!(self.graph.node(inputs[3]).op, Op::Constant(UNDEFINED)) {
            return None;
        }
        let expected = self.constant(Value::object(create.raw()).bits());
        let Op::Constant(bits) = self.graph.node(inputs[2]).op else {
            // A prototype the build does not know, the object the built-in makes, without its call.
            self.guard_callee_is(inputs[0], expected);
            return Some(self.effect(
                Op::Runtime(RuntimeCall::ObjectCreate),
                vec![inputs[2]],
                Repr::Tagged,
                Type::Object,
            ));
        };
        let value = Value::from_bits(bits);
        let proto = if value.is_null() {
            crate::heap::object::ObjectId::NONE
        } else {
            let proto = value.as_object()?;
            let held = self.engine.objects.try_get(proto)?;
            if !held.prototype() || !held.watched() {
                return None;
            }
            proto
        };
        let shape = self
            .engine
            .shapes
            .root_of(proto, crate::heap::object::capacity::ORDINARY)?;
        self.guard_callee_is(inputs[0], expected);
        Some(self.new_object(shape.raw()))
    }

    /// The call's callee checked to be the constant `expected`, unless it is.
    fn guard_callee_is(&mut self, callee: NodeId, expected: NodeId) {
        let same = self.add(
            Op::StrictEqual { content: false },
            vec![callee, expected],
            Repr::Bool,
            Type::Bool,
        );
        self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
    }

    /// `Object.getPrototypeOf(o)` or `Reflect.getPrototypeOf(o)` of an object whose layouts are
    /// known, the prototype each layout has, a constant where they share one.
    ///
    /// A layout keeps its prototype for life, `setPrototypeOf` moves the object to another
    /// (`Shapes::with_proto`), so the check the object passed already answers. A proxy's layout
    /// has no prototype, which is left to the call. A host's exotic object, which may answer
    /// otherwise, is never among a site's layouts, since no site learns one (`learn_site`).
    fn prototype_of_known(&mut self, argc: u32, inputs: &[NodeId]) -> Option<NodeId> {
        let callee = self.sole_callee()?;
        if argc == 0
            || self.effected
            || self.failed(Failed::SHAPE)
            || !self
                .engine
                .realm
                .get_prototype_of
                .iter()
                .any(|known| known.is_some() && known.raw() == callee)
        {
            return None;
        }
        let object = inputs[2];
        let layouts = self.known.possible(self.held(object))?;
        if layouts.len() > POLYMORPHIC_MOST {
            return None;
        }
        let mut cases: Vec<(u32, crate::heap::object::ObjectId)> =
            Vec::with_capacity(layouts.len());
        for &layout in &layouts {
            let proto = self
                .engine
                .shapes
                .try_get(crate::heap::shape::ShapeId::from_raw(layout))?
                .proto;
            if proto.is_none() {
                return None;
            }
            cases.push((layout, proto));
        }
        let expected = self.constant(Value::object(callee).bits());
        let same = self.add(
            Op::StrictEqual { content: false },
            vec![inputs[0], expected],
            Repr::Bool,
            Type::Bool,
        );
        self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
        if cases.iter().all(|&(_, proto)| proto == cases[0].1) {
            return Some(self.constant(Value::object(cases[0].1.raw()).bits()));
        }
        self.guard_object(object);
        let layout = self.add(Op::LoadShape, vec![object], Repr::Int32, Type::Int32);
        Some(self.prototype_by_layout(layout, &cases))
    }

    /// The prototype of the case whose layout `layout` is, the last case without a test, since
    /// the object is known to have one of them ([`Builder::prototype_of_known`]).
    fn prototype_by_layout(
        &mut self,
        layout: NodeId,
        cases: &[(u32, crate::heap::object::ObjectId)],
    ) -> NodeId {
        let Some((&(first, proto), rest)) = cases.split_first() else {
            return self.constant(UNDEFINED);
        };
        if rest.is_empty() {
            return self.constant(Value::object(proto.raw()).bits());
        }
        let is = self.add(Op::ShapeIs(first), vec![layout], Repr::Bool, Type::Bool);
        self.either(
            is,
            Type::Any,
            |builder| builder.constant(Value::object(proto.raw()).bits()),
            |builder| builder.prototype_by_layout(layout, rest),
        )
    }

    /// `f.apply(t, arguments)` as a call of `f` with the caller's words.
    ///
    /// Only where the words are the object's elements and nothing made the object. A body whose
    /// parameters are mapped has the instruction only where the program writes none of them,
    /// which keeps the words its elements too (`compile::fuse`).
    fn forward_apply(&mut self, reflect: bool) -> Option<NodeId> {
        if self.inline.is_some() {
            return None;
        }
        let (callee, this) = self.applied_to_arguments(reflect)?;
        let words = self.add(Op::ArgumentsAddress, Vec::new(), Repr::Address, Type::Any);
        let argc = self.frame.special[ARGC];
        Some(self.effect(
            Op::Runtime(RuntimeCall::ApplyArguments {
                from: 0,
                leading: 0,
            }),
            vec![callee, this, words, argc],
            Repr::Tagged,
            Type::Any,
        ))
    }

    /// `f.apply(t, arguments)` in an inlined callee, a call with the caller's argument nodes.
    fn apply_in_place(&mut self, reflect: bool) -> Option<u32> {
        let args = self.inline.as_ref()?.args.clone();
        let (callee, this) = self.applied_to_arguments(reflect)?;
        self.push(callee);
        self.push(this);
        for &argument in &args {
            self.push(argument);
        }
        self.forwarding.set(true);
        Some(args.len() as u32)
    }

    /// The `f` and `t` of `f.apply(t, arguments)`, taken off the stack.
    ///
    /// Or of `Reflect.apply(f, t, arguments)`, which a program often calls by another name, as
    /// node's primordials do, so its site is bet on unseen and loses the bet once at most.
    fn applied_to_arguments(&mut self, reflect: bool) -> Option<(NodeId, NodeId)> {
        let special = self.uses.arguments?;
        if self.failed(Failed::SHAPE)
            || self.graph.node(self.frame.special[special]).op != Op::Constant(EMPTY_BITS)
        {
            return None;
        }
        let operands = if reflect { 4 } else { 3 };
        let at = self.frame.stack.len() - operands;
        let realm = &self.engine.realm;
        let apply = if reflect {
            realm.reflect_apply
        } else {
            realm.function_apply
        };
        // What `Reflect.apply` is given need be no function, which `typeof` has to tell.
        if apply.is_none()
            || (reflect && self.engine.type_of_names.is_none())
            || (!reflect
                && self.named.get(&self.frame.stack[at]).copied() != Some(realm.keys.apply))
        {
            return None;
        }
        let expected = self.constant(Value::object(apply.raw()).bits());
        let same = self.add(
            Op::StrictEqual { content: false },
            vec![self.frame.stack[at], expected],
            Repr::Bool,
            Type::Bool,
        );
        self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
        // `f.apply`'s receiver is the function, `Reflect.apply`'s first argument is.
        let first = at + operands - 2;
        let (callee, this) = (self.frame.stack[first], self.frame.stack[first + 1]);
        // Anything but a function is the native's to refuse, in its own words.
        if reflect {
            let names = self
                .engine
                .type_of_names
                .expect("asked above")
                .map(crate::heap::arena::Id::raw);
            let kind = self.guarded(
                Op::TypeOfTag { names },
                vec![callee],
                Repr::Tagged,
                Type::String,
            );
            let function_name = self.constant(Value::string(names[7]).bits());
            let is_function = self.add(
                Op::StrictEqual { content: false },
                vec![kind, function_name],
                Repr::Bool,
                Type::Bool,
            );
            self.guarded(Op::CheckTrue, vec![is_function], Repr::None, Type::Never);
        }
        self.frame.stack.truncate(at);
        Some((callee, this))
    }

    /// A rest parameter's array, of the arguments from `from` on.
    fn rest_array(&mut self, from: u32) -> NodeId {
        let plain = self
            .engine
            .shapes
            .array_root_of(self.engine.realm.array_prototype);
        match self.inline.as_ref().map(|inline| inline.args.clone()) {
            // Made as `[a, b, …]` is, which escape analysis takes apart where nothing else sees it.
            Some(args)
                if let Some(shape) = plain.filter(|_| {
                    args.len().saturating_sub(from as usize) as u32 <= LITERAL_ROOM
                }) =>
            {
                let rest: Vec<NodeId> =
                    args.get(from as usize..).map_or_default(<[NodeId]>::to_vec);
                self.new_array_of(shape.raw(), &rest)
            }
            Some(args) => {
                let rest: Vec<NodeId> =
                    args.get(from as usize..).map_or_default(<[NodeId]>::to_vec);
                let make = RuntimeCall::MakeArray {
                    capacity: rest.len() as u32,
                };
                let array = self.effect(Op::Runtime(make), Vec::new(), Repr::Tagged, Type::Object);
                for chunk in rest.chunks(3) {
                    let mut inputs = vec![array];
                    inputs.extend_from_slice(chunk);
                    self.effect(
                        Op::Runtime(RuntimeCall::Append),
                        inputs,
                        Repr::None,
                        Type::Never,
                    );
                }
                array
            }
            // In the body's own frame, made in place from the caller's words (`Op::RestArray`), and
            // by the engine where more were passed than a run generated code makes holds.
            None => {
                let argc = self.frame.special[ARGC];
                let words = self.add(Op::ArgumentsAddress, Vec::new(), Repr::Address, Type::Any);
                if let Some(shape) = plain.filter(|_| !self.failed(Failed::BOUNDS)) {
                    let (shape, slots) = (shape.raw(), self.capacity(shape.raw()).slots());
                    return self.guarded(
                        Op::RestArray { shape, slots, from },
                        vec![words, argc],
                        Repr::Tagged,
                        Type::Object,
                    );
                }
                self.effect(
                    Op::Runtime(RuntimeCall::RestArgs { from }),
                    vec![words, argc],
                    Repr::Tagged,
                    Type::Object,
                )
            }
        }
    }

    /// `...rest` of a forwarded rest parameter onto a list.
    ///
    /// Otherwise the array is made and spread.
    fn spread_forwarded(&mut self, list: NodeId, from: u32) {
        if self.inline.is_none()
            && !self.effected
            && self.code.instrs.get(self.at as usize + 1) == Some(&Instr::CallSpread)
            && self.listed(list).is_some_and(|(leading, appended)| {
                leading.len() + appended.len() <= rockjumper_jit::opt::graph::APPLY_LEADING
            })
            && self.array_iteration_untouched().is_some()
        {
            self.forwarded_tail = Some((list, from));
            return;
        }
        if let Some(args) = self.inline.as_ref().map(|inline| inline.args.clone())
            && !self.effected
            && let Some(root) = self.literal_root(list)
            && self.array_iteration_untouched().is_some()
        {
            let values: Vec<NodeId> = args.get(from as usize..).map_or_default(<[NodeId]>::to_vec);
            for &value in &values {
                self.add(
                    Op::AppendLiteral,
                    vec![list, value],
                    Repr::None,
                    Type::Never,
                );
                self.runs_moved();
                self.kinds_widened(Some(value));
            }
            if !values.is_empty() {
                self.effected = true;
            }
            if let Some(appended) = self.appended.get_mut(&root) {
                appended.extend(values);
            }
            return;
        }
        let rest = self.rest_array(from);
        let shape = self.spread_shape();
        self.effect(
            Op::Runtime(RuntimeCall::AppendSpread { shape }),
            vec![list, rest],
            Repr::None,
            Type::Never,
        );
        if let Some(root) = self.literal_root(list) {
            self.appended.remove(&root);
        }
    }

    /// Whether a node stands for a read-only `arguments` not made ([`arguments_read_only`]).
    fn unmade(&self, node: NodeId) -> bool {
        self.graph.node(node).op == Op::Constant(rockjumper_jit::layout::ARGUMENTS_UNMADE)
    }

    /// Whether a node stands for a rest parameter handed on whole ([`ForwardedRest`]).
    fn forwarded(&self, node: NodeId) -> bool {
        matches!(self.graph.node(node).op, Op::Constant(bits) if rockjumper_jit::layout::rest_forwarded(bits).is_some())
    }

    /// `f(...rest)` of a rest parameter handed on whole ([`ForwardedRest`]).
    fn call_forwarded(&mut self) -> Result<(), Refusal> {
        let from = self.uses.rest.expect("a rest handed on").from;
        self.pop();
        if let Some(args) = self.inline.as_ref().map(|inline| inline.args.clone()) {
            let rest: Vec<NodeId> = args.get(from as usize..).map_or_default(<[NodeId]>::to_vec);
            #[expect(
                clippy::map_err_ignore,
                reason = "an integer that does not fit carries nothing beyond what the message says"
            )]
            let argc = u32::try_from(rest.len())
                .map_err(|_| "a rest of more arguments than a call takes")?;
            for argument in rest {
                self.push(argument);
            }
            return self.call(argc);
        }
        self.call_words(from, Vec::new());
        Ok(())
    }

    /// A call whose last argument is a rest parameter handed on whole ([`ForwardedRest`]).
    ///
    /// The `apply` it is, `Reflect.apply(f, t, rest)` or `f.apply(t, rest)`, calls `f` with the
    /// arguments the rest holds, written out ([`Builder::unwrap_apply`]) or the caller's words. Any
    /// other call is given the rest's array, made here.
    fn call_handing_rest(&mut self, written: u32) -> Result<(), Refusal> {
        let from = self.uses.rest.expect("a rest handed on").from;
        // An engine operation's call never reaches `unwrap_apply`, so it is given the array.
        let operation = self
            .intrinsic_callee(self.frame.stack.len() - written as usize - 2)
            .is_some();
        let Some((base, target_at, only, function)) =
            self.apply_target(written).filter(|_| !operation)
        else {
            let array = self.rest_array(from);
            *self.frame.stack.last_mut().expect("the rest") = array;
            return self.call(written);
        };
        if self.inline.is_some() {
            return self.call(written);
        }
        self.guard_apply(base, target_at, only, function);
        let (target, this) = (self.frame.stack[target_at], self.frame.stack[target_at + 1]);
        self.frame.stack.truncate(base);
        self.frame.stack.extend([target, this]);
        self.call_words(from, Vec::new());
        Ok(())
    }

    /// `f(a, …, ...rest)` of the caller's words from `from` on.
    fn call_words(&mut self, from: u32, leading: Vec<NodeId>) {
        let this = self.pop();
        let callee = self.pop();
        let words = self.add(Op::ArgumentsAddress, Vec::new(), Repr::Address, Type::Any);
        let argc = self.frame.special[ARGC];
        let call = RuntimeCall::ApplyArguments {
            from,
            leading: leading.len() as u32,
        };
        let mut inputs = vec![callee, this, words, argc];
        inputs.extend(leading);
        let answer = self.effect(Op::Runtime(call), inputs, Repr::Tagged, Type::Any);
        self.push(answer);
    }

    /// The generator a call of this body makes ([`RuntimeCall::NewGenerator`]).
    fn new_generator(&mut self) -> NodeId {
        let callee = self.frame.special[CALLEE];
        let this = if let Some(at) = self.uses.this {
            self.frame.special[at]
        } else {
            let receiver = self.add(Op::Receiver, Vec::new(), Repr::Tagged, Type::Any);
            if self.code.flags.contains(crate::bytecode::CodeFlags::STRICT) {
                receiver
            } else {
                let global = self.engine.realm.global_this.as_handle();
                self.add(
                    Op::CoerceThis { global },
                    vec![receiver],
                    Repr::Tagged,
                    Type::Object,
                )
            }
        };
        let words = self.add(Op::ArgumentsAddress, Vec::new(), Repr::Address, Type::Any);
        let argc = self.frame.special[ARGC];
        if let Some(made) = self.make_generator(callee, this, words, argc) {
            return made;
        }
        let call = RuntimeCall::NewGenerator {
            code: self.id.raw(),
        };
        self.effect(
            Op::Runtime(call),
            vec![callee, this, words, argc],
            Repr::Tagged,
            Type::Object,
        )
    }

    /// The generator made in place ([`Op::MakeGenerator`]) where possible, else the engine's.
    ///
    /// Nothing leaves before the generator exists, since a hand-back would have none.
    fn make_generator(
        &mut self,
        callee: NodeId,
        this: NodeId,
        words: NodeId,
        argc: NodeId,
    ) -> Option<NodeId> {
        use rockjumper_jit::layout as contract;
        let function = self.requested?;
        let crate::heap::object::ObjectData::Function { state, .. } =
            *self.engine.objects.try_get(function)?.data()
        else {
            return None;
        };
        let realm = self.engine.functions.get(state).realm;
        let (function_shape, slot, prototype) = self.engine.prototype_of_constructor(function)?;
        let capacity = crate::heap::object::capacity::ORDINARY;
        let shape = self.engine.shapes.root_of(prototype, capacity)?.raw();
        let fixed =
            contract::GENERATOR_WINDOW as u32 / 8 + 2 + self.code.locals + self.code.stop_stack();
        let (slow, join) = (self.graph.block(self.at), self.graph.block(self.at));
        let known = self.known.clone();
        // The callee is a function, the one being called, so its layout is there to read.
        let layout = self.add(Op::LoadShape, vec![callee], Repr::Int32, Type::Int32);
        let fits = self.add(
            Op::ShapeIs(function_shape.raw()),
            vec![layout],
            Repr::Bool,
            Type::Bool,
        );
        self.branch_or_slow(fits, slow);
        let key = self.held(callee);
        self.known.exact(key, function_shape.raw());
        let held = self.load_slot(Some(callee), 0, slot);
        let expected = self.constant(Value::object(prototype.raw()).bits());
        let same = self.add(Op::SameBits, vec![held, expected], Repr::Bool, Type::Bool);
        self.branch_or_slow(same, slow);
        let most = self.add(
            Op::Int32Constant(contract::GENERATOR_ARGUMENTS_MOST as i32 + 1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
        );
        let few = self.add(Op::Int32LessThan, vec![argc, most], Repr::Bool, Type::Bool);
        self.branch_or_slow(few, slow);
        let scope = self.add(Op::ClosureScope, vec![callee], Repr::Tagged, Type::Any);
        let asynchronous = self.code.flags.contains(crate::bytecode::CodeFlags::ASYNC);
        let op = Op::MakeGenerator {
            shape,
            capacity: capacity.slots(),
            code: self.id.raw(),
            pc: self.code.entry,
            realm,
            words: fixed,
            asynchronous,
        };
        let made = self.effect(
            op,
            vec![callee, this, words, argc, scope],
            Repr::Tagged,
            Type::Object,
        );
        let fast = self.current.expect("the generator's block");
        self.graph.at_mut(join).predecessors.push(fast);
        self.end(End::Goto(join));
        self.current = Some(slow);
        let made_known = std::mem::replace(&mut self.known, known);
        let call = RuntimeCall::NewGenerator {
            code: self.id.raw(),
        };
        let asked = self.effect(
            Op::Runtime(call),
            vec![callee, this, words, argc],
            Repr::Tagged,
            Type::Object,
        );
        let from = self.current.expect("the engine's block");
        self.graph.at_mut(join).predecessors.push(from);
        self.end(End::Goto(join));
        self.current = Some(join);
        // What both ways know, each made an effect, which takes back what it may have changed.
        self.known = made_known.meet(&self.known);
        let phi = self.graph.add(
            Op::Phi,
            vec![made, asked],
            Repr::Tagged,
            Type::Object,
            self.at,
        );
        self.graph.at_mut(join).phis.push(phi);
        Some(phi)
    }

    /// `PerformPromiseThen` made here for a realm promise, else the stub's.
    fn perform_then(
        &mut self,
        shape: u32,
        then_read: bool,
        promise: NodeId,
        on_ok: NodeId,
        on_err: NodeId,
        stub: RuntimeCall,
    ) -> NodeId {
        let plain = self.add(
            Op::PlainPromise { shape, then_read },
            vec![promise],
            Repr::Bool,
            Type::Bool,
        );
        self.either(
            plain,
            Type::Object,
            |builder| {
                let derived = builder.from_window(
                    Op::NewPromise {
                        shape,
                        fulfilled: false,
                    },
                    Vec::new(),
                );
                builder.effect(
                    Op::Runtime(RuntimeCall::PerformThen),
                    vec![promise, on_ok, on_err, derived],
                    Repr::Tagged,
                    Type::Any,
                );
                derived
            },
            |builder| {
                let inputs = if then_read {
                    vec![promise, on_err]
                } else {
                    vec![promise, on_ok, on_err]
                };
                builder.effect(
                    Op::Runtime(stub),
                    inputs,
                    Repr::Tagged,
                    if then_read { Type::Any } else { Type::Object },
                )
            },
        )
    }

    /// One value made two ways in blocks of their own, met in a phi.
    fn either(
        &mut self,
        condition: NodeId,
        ty: Type,
        fast: impl FnOnce(&mut Self) -> NodeId,
        slow: impl FnOnce(&mut Self) -> NodeId,
    ) -> NodeId {
        let (otherwise, join) = (self.graph.block(self.at), self.graph.block(self.at));
        let known = self.known.clone();
        self.branch_or_slow(condition, otherwise);
        let made = fast(self);
        let from = self.current.expect("the fast way's block");
        self.graph.at_mut(join).predecessors.push(from);
        self.end(End::Goto(join));
        self.current = Some(otherwise);
        let fast_known = std::mem::replace(&mut self.known, known);
        let asked = slow(self);
        let from = self.current.expect("the slow way's block");
        self.graph.at_mut(join).predecessors.push(from);
        self.end(End::Goto(join));
        self.current = Some(join);
        // What both ways know, not what was known on the way in, a slow way that runs a program may
        // change a field the body read before.
        self.known = fast_known.meet(&self.known);
        let phi = self
            .graph
            .add(Op::Phi, vec![made, asked], Repr::Tagged, ty, self.at);
        self.graph.at_mut(join).phis.push(phi);
        phi
    }

    /// On where `condition` holds, to `slow` where it does not.
    fn branch_or_slow(&mut self, condition: NodeId, slow: BlockId) {
        let on = self.graph.block(self.at);
        let from = self.current.expect("a branch in a block");
        self.graph.at_mut(on).predecessors.push(from);
        self.graph.at_mut(slow).predecessors.push(from);
        self.end(End::Branch {
            condition,
            then_to: on,
            else_to: slow,
        });
        self.current = Some(on);
    }

    /// `arguments.length` before the object exists is the caller's count.
    ///
    /// The next read of `length` is then not built.
    fn arguments_length(&mut self) -> Option<NodeId> {
        let at = self.uses.arguments?;
        let following = self.at + 1;
        let made = !self.arguments_read_only
            && self.graph.node(self.frame.special[at]).op != Op::Constant(EMPTY_BITS);
        if made || !self.last_micro || following >= self.block_end {
            return None;
        }
        let next = self.code.instrs.get(following as usize).copied()?;
        let [Micro::GetProp { site }] = decode(next)[..] else {
            return None;
        };
        if self.fb.line(site as usize)?.key != self.engine.length_key() {
            return None;
        }
        self.answered = Some(following);
        let count = self.frame.special[ARGC];
        Some(self.tag_int32(count))
    }

    /// `arguments[i]` read as the caller's word before the object exists.
    ///
    /// An index past the count leaves.
    fn arguments_element(&mut self) -> Option<NodeId> {
        let at = self.uses.arguments?;
        let (index_at, read_at) = (self.at + 1, self.at + 2);
        let made = !self.arguments_read_only
            && self.graph.node(self.frame.special[at]).op != Op::Constant(EMPTY_BITS);
        if made || !self.last_micro || read_at >= self.block_end {
            return None;
        }
        let [Micro::GetElem] = decode(*self.code.instrs.get(read_at as usize)?)[..] else {
            return None;
        };
        // In an inlined callee, at a constant index, the argument node the caller passed there, one
        // past them is the prototype's to answer.
        if let Some(inline) = self.inline.as_ref() {
            let [Micro::Int(index)] = decode(*self.code.instrs.get(index_at as usize)?)[..] else {
                return None;
            };
            let passed = inline.args.get(usize::try_from(index).ok()?).copied()?;
            self.answered = Some(read_at);
            return Some(passed);
        }
        if self.failed(Failed::BOUNDS) || self.failed(Failed::INT32) {
            return None;
        }
        let mapped = i32::try_from(self.code.mapped_params.len()).ok()?;
        let local = |builder: &mut Self, slot: u32| {
            let value = builder.frame.locals[slot as usize];
            // A loop's counter is a phi of no known type yet, so an integer is bet on, and a lost
            // bet builds the site the long way after.
            matches!(
                builder.graph.node(value).ty,
                Type::Int32 | Type::Number | Type::Any
            )
            .then(|| builder.to_int32(value))
        };
        let index = match decode(*self.code.instrs.get(index_at as usize)?)[..] {
            [Micro::Int(value)] if value >= mapped => self.add(
                Op::Int32Constant(value),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
            ),
            [
                Micro::Local {
                    slot,
                    checked: false,
                },
            ] => local(self, slot)?,
            // `arguments[i + 1]`, a step past a leading parameter.
            [
                Micro::Local {
                    slot,
                    checked: false,
                },
                Micro::Constant(at),
                Micro::Binary(Binary::Add),
            ] => {
                let Some(&Constant::Number(step)) = self.code.constants.get(at as usize) else {
                    return None;
                };
                let step = Value::number(step).as_int()?;
                let local = local(self, slot)?;
                let step = self.add(
                    Op::Int32Constant(step),
                    Vec::new(),
                    Repr::Int32,
                    Type::Int32,
                );
                self.guarded(Op::Int32Add, vec![local, step], Repr::Int32, Type::Int32)
            }
            _ => return None,
        };
        let count = self.frame.special[ARGC];
        if mapped == 0 {
            self.guarded(Op::CheckBounds, vec![index, count], Repr::None, Type::Never);
        } else {
            // Inside the count, which may be below `mapped`, so among the words the caller laid
            // out, and past the mapped parameters, whose words a write to one leaves behind.
            let count = self.to_int32(count);
            self.guarded(Op::CheckBounds, vec![index, count], Repr::None, Type::Never);
            let last_mapped = self.add(
                Op::Int32Constant(mapped - 1),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
            );
            let past = self.add(
                Op::Int32LessThan,
                vec![last_mapped, index],
                Repr::Bool,
                Type::Bool,
            );
            self.guarded(Op::CheckTrue, vec![past], Repr::None, Type::Never);
        }
        let words = self.add(Op::ArgumentsAddress, Vec::new(), Repr::Address, Type::Any);
        self.answered = Some(read_at);
        // An activation's own words, which are values, no run's.
        Some(self.add(
            Op::LoadElement { doubles: false },
            vec![words, index],
            Repr::Tagged,
            Type::Any,
        ))
    }

    /// The argument an index picks in an inlined callee, one of the caller's nodes.
    fn argument_at(&mut self, index: NodeId, args: &[NodeId], from: i32) -> NodeId {
        match *args {
            [] => self.constant(UNDEFINED),
            [only] => only,
            [first, ref rest @ ..] => {
                let at = self.add(
                    Op::Int32Constant(from),
                    Vec::new(),
                    Repr::Int32,
                    Type::Int32,
                );
                let here = self.add(Op::Int32Equal, vec![index, at], Repr::Bool, Type::Bool);
                let rest = rest.to_vec();
                self.two_ways(
                    here,
                    |_| first,
                    |builder| builder.argument_at(index, &rest, from + 1),
                )
            }
        }
    }

    /// Whether a read-only `arguments` stays unmade here.
    fn arguments_stay_unmade(&self) -> bool {
        self.inline
            .as_ref()
            .is_none_or(|inline| inline.args.len() <= ARGUMENTS_CHOSEN)
    }

    /// The `arguments` object made of the function, the innermost scope and the caller's words.
    ///
    /// In an inlined callee, of its argument nodes.
    fn make_arguments(&mut self) -> NodeId {
        let callee = self.frame.special[CALLEE];
        let plain = self
            .engine
            .shapes
            .array_root_of(self.engine.realm.array_prototype);
        if let Some(args) = self.inline.as_ref().map(|inline| inline.args.clone()) {
            // A read-only `arguments` is made in place or not at all, and kept out of hand-back
            // frames.
            if self.arguments_read_only
                && let Some(shape) = plain
            {
                return self.new_array_of(shape.raw(), &args);
            }
            let flags = self.code.flags;
            let mapped = !flags.contains(crate::bytecode::CodeFlags::STRICT)
                && flags.contains(crate::bytecode::CodeFlags::SIMPLE_PARAMS);
            let shape = if mapped {
                self.engine.realm.arguments_shape
            } else {
                self.engine.realm.arguments_shape_strict
            };
            let call = RuntimeCall::ArgumentsOf {
                code: self.id.raw(),
                shape: shape.raw(),
            };
            let inputs: Vec<NodeId> = std::iter::once(callee).chain(args).collect();
            return self.effect(Op::Runtime(call), inputs, Repr::Tagged, Type::Object);
        }
        let scope = if self.uses.scopes > 0 || !self.frame.pushed.is_empty() {
            self.scope_at(0)
        } else {
            self.constant(
                rockjumper_jit::layout::TAG_SCOPE
                    | u64::from(crate::heap::scope::ScopeId::NONE.raw()),
            )
        };
        let words = self.add(Op::ArgumentsAddress, Vec::new(), Repr::Address, Type::Any);
        let argc = self.frame.special[ARGC];
        let call = RuntimeCall::Arguments {
            code: self.id.raw(),
        };
        self.effect(
            Op::Runtime(call),
            vec![callee, scope, words, argc],
            Repr::Tagged,
            Type::Object,
        )
    }

    /// A private member's line where the site may bet on it.
    fn private_line(&self, site: u32, learned: Learned) -> Option<(crate::bytecode::Cache, u64)> {
        let line = self.fb.line(site as usize)?;
        let PropertyKey::Private(symbol) = line.key else {
            return None;
        };
        (!self.failed(Failed::SHAPE) && line.learned == learned && line.shape.is_some())
            .then(|| (line, Value::symbol(symbol.raw()).bits()))
    }

    /// The name on the stack is this private name, or the body leaves.
    fn guard_private_name(&mut self, name: NodeId, symbol: u64) {
        let expected = self.constant(symbol);
        let same = self.add(
            Op::StrictEqual { content: false },
            vec![name, expected],
            Repr::Bool,
            Type::Bool,
        );
        self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
    }

    /// The own slots a private site found its name in, by layout.
    fn private_cases(&self, site: u32, store: bool) -> Option<(Vec<FieldCase>, u64)> {
        if feedback::given_up(self.engine, self.id, Site::instruction(self.at)) {
            return None;
        }
        // The line and the layouts the site moved on from, whether or not a bet on the line lost,
        // so a getter used by several subclasses keeps all of them.
        let line = self.fb.line(site as usize);
        let older: Vec<crate::bytecode::Cache> = self.fb.seen_at(site).to_vec();
        if older.len() >= Code::SEEN {
            return None;
        }
        let symbol = line
            .iter()
            .chain(older.iter())
            .find_map(|held| match held.key {
                PropertyKey::Private(symbol) => Some(symbol),
                _ => None,
            })?;
        let mut cases: Vec<FieldCase> = Vec::with_capacity(older.len() + 1);
        for held in line.into_iter().chain(older) {
            // Another evaluation's name, which the check in front never lets through.
            if held.key != PropertyKey::Private(symbol)
                || held.learned != Learned::Slot
                || held.shape.is_none()
                || held.holder.is_some()
            {
                continue;
            }
            if store && !held.writable() {
                return None;
            }
            if !cases.iter().any(|case| case.shape == held.shape.raw()) {
                cases.push(FieldCase {
                    shape: held.shape.raw(),
                    capacity: self.capacity(held.shape.raw()),
                    slot: held.slot,
                    holder: FieldCase::OWN,
                });
            }
        }
        (!cases.is_empty()).then_some((cases, Value::symbol(symbol.raw()).bits()))
    }

    /// The layouts a `#x in` site found its name in and those it missed it in, with the name.
    ///
    /// None where the site gave up, met an object no line describes, or learned a private method
    /// or accessor, which is no slot.
    fn private_in_cases(&self, site: u32) -> Option<(Layouts, Layouts, u64)> {
        if feedback::given_up(self.engine, self.id, Site::instruction(self.at)) {
            return None;
        }
        let line = self.fb.line(site as usize);
        let older: Vec<crate::bytecode::Cache> = self.fb.seen_at(site).to_vec();
        if older.len() >= Code::SEEN
            || line.is_some_and(|held| !matches!(held.learned, Learned::Nothing | Learned::Slot))
            || older.iter().any(|held| held.learned == Learned::Elsewhere)
        {
            return None;
        }
        let symbol = line
            .iter()
            .chain(older.iter())
            .find_map(|held| match held.key {
                PropertyKey::Private(symbol) => Some(symbol),
                _ => None,
            })?;
        let mut found = Layouts::new();
        let mut missing = Layouts::new();
        for held in line.into_iter().chain(older) {
            // Another evaluation's name, which the check in front never lets through.
            if held.key != PropertyKey::Private(symbol) || held.shape.is_none() {
                continue;
            }
            let shape = held.shape.raw();
            if held.learned == Learned::Slot && held.holder.is_none() {
                if !found.contains(&shape) {
                    found.push(shape);
                }
            } else if held.is_absence() {
                if !missing.contains(&shape) {
                    missing.push(shape);
                }
            } else {
                return None;
            }
        }
        // A layout learned both ways is not trusted either way.
        if found.iter().any(|shape| missing.contains(shape)) {
            return None;
        }
        (!found.is_empty() || !missing.is_empty()).then_some((
            found,
            missing,
            Value::symbol(symbol.raw()).bits(),
        ))
    }

    /// `#name in object`, answered by the layouts the site learned, the engine's way otherwise.
    ///
    /// A primitive leaves at the object check, where the interpreter throws the `TypeError`.
    fn has_private(&mut self, site: u32) {
        let name = self.pop();
        let object = self.pop();
        let answer = match self.private_in_cases(site) {
            Some((found, missing, symbol)) if missing.is_empty() || found.is_empty() => {
                self.guard_private_name(name, symbol);
                let has = missing.is_empty();
                let layouts = if has { found } else { missing };
                if let [shape] = layouts[..] {
                    self.guard_shape(object, shape);
                } else {
                    self.guard_layouts(object, layouts);
                }
                self.constant(if has { Value::TRUE } else { Value::FALSE }.bits())
            }
            // One layout with the name among others without it, a compare of the layout word.
            Some((found, missing, symbol)) if found.len() == 1 => {
                self.guard_private_name(name, symbol);
                let shape = found[0];
                let all: Layouts = found.into_iter().chain(missing).collect();
                self.guard_layouts(object, all);
                let layout = self.add(Op::LoadShape, vec![object], Repr::Int32, Type::Int32);
                let is = self.add(Op::ShapeIs(shape), vec![layout], Repr::Bool, Type::Bool);
                self.tag_bool(is)
            }
            _ => self.effect(
                Op::Runtime(RuntimeCall::HasPrivate),
                vec![object, name],
                Repr::Tagged,
                Type::Bool,
            ),
        };
        self.push(answer);
    }

    /// `object.#name`, the learned slot, and anything else the engine's way.
    fn get_private(&mut self, site: u32) {
        let name = self.pop();
        let object = self.pop();
        // As a named read is, narrowed to the layouts known of the object. A base class's field is
        // in one place under each subclass's layout, so the layouts are checked once and each
        // further read only loads.
        let value = if let Some((cases, symbol)) = self.private_cases(site, false) {
            self.guard_private_name(name, symbol);
            let (cases, covered) = self.known_cases(self.held(object), cases, |case| case.shape);
            self.read_cases(object, cases, covered)
        } else {
            let call = RuntimeCall::GetPrivate {
                code: self.id.raw(),
                cache: site,
            };
            self.effect(
                Op::Runtime(call),
                vec![object, name],
                Repr::Tagged,
                Type::Any,
            )
        };
        self.push(value);
    }

    /// `object.#name = value`, the slot, where the site learned a writable one of the layout.
    fn set_private(&mut self, site: u32) {
        let value = self.pop();
        let name = self.pop();
        let object = self.pop();
        match self.private_cases(site, true) {
            Some((cases, symbol)) if cases.len() == 1 => {
                let case = cases[0];
                self.guard_private_name(name, symbol);
                self.guard_shape(object, case.shape);
                let stored = self.fitted(self.slot_owner(case.shape, case.slot), value);
                self.guarded(
                    Op::StoreField {
                        slot: case.slot,
                        capacity: case.capacity,
                    },
                    vec![object, stored],
                    Repr::None,
                    Type::Never,
                );
                self.known.fields.retain(|&(_, slot), _| slot != case.slot);
                let key = self.held(object);
                self.known.fields.insert((key, case.slot), value);
                self.effected = true;
                self.push(value);
            }
            Some((cases, symbol)) => {
                self.guard_private_name(name, symbol);
                self.guard_object(object);
                for case in &cases {
                    self.known.fields.retain(|&(_, slot), _| slot != case.slot);
                }
                let cases: Box<[StoreCase]> = cases
                    .iter()
                    .map(|case| StoreCase {
                        shape: case.shape,
                        capacity: case.capacity,
                        slot: case.slot,
                        to: StoreCase::STAY,
                    })
                    .collect();
                let owners: Vec<_> = cases
                    .iter()
                    .map(|&case| (case.shape, self.case_owner(case)))
                    .collect();
                let stored = self.fitted_all(object, owners, value);
                self.guarded(
                    Op::StorePolymorphic { cases },
                    vec![object, stored],
                    Repr::None,
                    Type::Never,
                );
                self.effected = true;
                self.push(value);
            }
            _ => {
                let call = RuntimeCall::SetPrivate {
                    code: self.id.raw(),
                    cache: site,
                };
                let answer = self.effect(
                    Op::Runtime(call),
                    vec![object, name, value],
                    Repr::Tagged,
                    Type::Any,
                );
                self.push(answer);
            }
        }
    }

    /// A private field put on a new instance by the learned transition.
    fn define_private(&mut self, site: u32) {
        let value = self.pop();
        let name = self.pop();
        let object = self.pop();
        if self.define_private_polymorphic(site, object, name, value) {
            self.push(object);
            return;
        }
        match self.private_line(site, Learned::Definition) {
            Some((line, symbol)) if line.next.is_some() => {
                self.guard_private_name(name, symbol);
                self.guard_shape(object, line.shape.raw());
                self.guard_plain(object);
                let value = self.fitted(Some(line.next), value);
                self.add_field(
                    line.slot,
                    line.next.raw(),
                    self.capacity(line.next.raw()),
                    vec![object, value],
                );
                self.effected = true;
                self.known.fields.retain(|&(_, slot), _| slot != line.slot);
                let key = self.held(object);
                self.known.fields.insert((key, line.slot), value);
                self.known.exact(key, line.next.raw());
            }
            _ => {
                let call = RuntimeCall::DefinePrivate {
                    code: self.id.raw(),
                    cache: site,
                };
                self.effect(
                    Op::Runtime(call),
                    vec![object, name, value],
                    Repr::None,
                    Type::Never,
                );
            }
        }
        self.push(object);
    }

    /// A private field put on instances of several layouts, one compare per layout, as a base
    /// class's initializer puts its fields on each subclass's instances.
    ///
    /// The layouts are the line's and those the site moved on from, kept after a bet on the line
    /// lost, as [`Self::private_cases`] keeps a getter's, until the site gave up.
    fn define_private_polymorphic(
        &mut self,
        site: u32,
        object: NodeId,
        name: NodeId,
        value: NodeId,
    ) -> bool {
        if feedback::given_up(self.engine, self.id, Site::instruction(self.at)) {
            return false;
        }
        let Some(line) = self.fb.line(site as usize) else {
            return false;
        };
        let PropertyKey::Private(symbol) = line.key else {
            return false;
        };
        let older = self.fb.seen_at(site);
        if older.is_empty() || older.len() >= Code::SEEN {
            return false;
        }
        let mut cases: Vec<StoreCase> = Vec::with_capacity(older.len() + 1);
        for held in std::iter::once(line).chain(older) {
            if held.learned != Learned::Definition
                || held.shape.is_none()
                || held.next.is_none()
                || held.key != line.key
            {
                return false;
            }
            if !cases.iter().any(|known| known.shape == held.shape.raw()) {
                cases.push(StoreCase {
                    shape: held.shape.raw(),
                    capacity: self.capacity(held.shape.raw()),
                    slot: held.slot,
                    to: held.next.raw(),
                });
            }
        }
        if cases.len() < 2 {
            return false;
        }
        self.guard_private_name(name, Value::symbol(symbol.raw()).bits());
        self.guard_object(object);
        let owners: Vec<_> = cases
            .iter()
            .map(|&case| (case.shape, self.case_owner(case)))
            .collect();
        let stored = self.fitted_all(object, owners, value);
        let key = self.held(object);
        for case in &cases {
            self.known.fields.retain(|&(_, slot), _| slot != case.slot);
        }
        let after = cases.iter().map(|case| case.to).collect();
        self.guarded(
            Op::StorePolymorphic {
                cases: cases.into_boxed_slice(),
            },
            vec![object, stored],
            Repr::None,
            Type::Never,
        );
        self.known.one_of(key, after);
        self.effected = true;
        true
    }

    /// A binding that may be in its dead zone, checked.
    ///
    /// Where the site met the dead zone, the body throws the `ReferenceError` itself.
    fn initialized(&mut self, value: NodeId) -> NodeId {
        if self.failed(Failed::HOLE) || self.effected {
            let call = Op::Runtime(RuntimeCall::Initialized { site: self.site() });
            return self.effect(call, vec![value], Repr::Tagged, Type::Any);
        }
        self.guarded(Op::CheckNotHole, vec![value], Repr::None, Type::Never);
        value
    }

    /// The callees this call may be inlined as, the bodies the site called.
    ///
    /// Each small and plain, and the call the last thing its instruction does.
    fn inline_targets(&self, written: u32, argc: u32) -> Inlining {
        let fed = self.fed_targets(written, argc);
        if !matches!(fed, Inlining::None) {
            return fed;
        }
        // Where what the site called writes nothing out, a function read from the hinted closure's
        // scope is, as the body it had at the build, checked, until a check of it has failed.
        let callee = self.frame.stack[self.frame.stack.len() - argc as usize - 2];
        if let Some(&function) = self.peeked.get(&callee)
            && !self.failed(Failed::CLOSURE)
            && !self.failed(Failed::SHAPE)
            && let Some(body) = self.plain_body(function)
            && self.fits(body, argc)
        {
            return Inlining::One(body);
        }
        fed
    }

    /// What the site's feedback, and what the build knows of its callee, write out.
    fn fed_targets(&self, written: u32, argc: u32) -> Inlining {
        let chain = self.inline.as_ref().map_or(0, |inline| inline.chain.len());
        // Past the usual depth only where the plan chose the site, a callee as hot as a loop's body.
        let planned = self
            .plan_node
            .is_some_and(|node| self.plan.chosen_at(node, self.at));
        if (chain >= inline_depth_small() && !planned) || self.effected || self.no_inline() {
            return Inlining::None;
        }
        // A spread call reaches here only as the call of its list's elements, and
        // `f.apply(t, arguments)` as the call of an inlined body's arguments.
        let calls_next = written == 0
            && matches!(decode(self.code.instrs[self.at as usize]).last(), Some(&Micro::IteratorNext { target }) if self.paired_step(target));
        if !matches!(decode(self.code.instrs[self.at as usize]).last(), Some(Micro::Call { argc: last }) if *last == written)
            && !matches!(
                decode(self.code.instrs[self.at as usize]).last(),
                Some(Micro::CallSpread | Micro::CallArguments | Micro::ReflectArguments)
            )
            && !calls_next
        {
            return Inlining::None;
        }
        // A closure made in this graph is of the body it was made of.
        let callee = self.frame.stack[self.frame.stack.len() - argc as usize - 2];
        // Or carried into a loop from where it was made, checked by body.
        if let Some(body) = self.made_body(self.carried_from(callee)) {
            return if self.fits(body, argc) {
                Inlining::One(body)
            } else {
                Inlining::None
            };
        }
        // A constant callee is the function called. A site that never ran leaves instead
        // ([`Inlining::Leave`]).
        if let Op::Constant(bits) = self.graph.node(callee).op
            && Value::from_bits(bits).is_object()
            && let Some(body) = self.plain_body(Value::from_bits(bits).as_handle())
        {
            if self.code.call_count(self.at) == Some(0) {
                let can_leave = self.graph.tier != rockjumper_jit::CompilationTier::Fast
                    && !self.generic
                    && !self.failed(Failed::COLD);
                return if can_leave {
                    Inlining::Leave
                } else {
                    Inlining::None
                };
            }
            return if self.fits(body, argc) {
                Inlining::One(body)
            } else {
                Inlining::None
            };
        }
        // Every function the site has called. Closures of one body are one callee, a site that
        // makes a fresh closure each time is still one body.
        let seen = self.fb.callees_at(self.at);
        // A `for…of` step whose `next` died calls the body that closure ran.
        if calls_next
            && seen.is_empty()
            && let Some(body) = self.fb.dead_callee_body(self.at).map(CodeId::from_raw)
            && self
                .fb
                .call_count(self.at)
                .is_some_and(|count| count >= Code::CALL_SURE)
        {
            return if self.fits(body, argc) {
                Inlining::One(body)
            } else {
                Inlining::None
            };
        }
        // A function declaration nothing writes is inlined at a site with no record, in a body
        // built at a loop entry.
        if seen.is_empty()
            && self.graph.tier == rockjumper_jit::CompilationTier::Peak
            && (self.osr.is_some()
                || (self.inline.is_none() && self.engine.jit.follows_an_entry(self.id)))
            && self.fb.call_count(self.at).is_none()
            && let Some(body) = self.fixed_body(callee)
        {
            return if self.fits(body, argc) {
                Inlining::One(body)
            } else {
                Inlining::None
            };
        }
        let sure = self.fb.called_by(self.at).is_some() || self.engine.jit.forced();
        if seen.is_empty() || (seen.len() == 1 && !sure) {
            return Inlining::None;
        }
        let mut bodies: Vec<Option<CodeId>> = Vec::new();
        for &id in &seen {
            let body = self.plain_body(id);
            if !bodies.contains(&body) {
                bodies.push(body);
            }
        }
        // A site whose guard failed is inlined behind compares and an ordinary call.
        let lost = self.failed(Failed::SHAPE);
        match bodies.as_slice() {
            [Some(code)] if lost => {
                if self.fits(*code, argc) && !self.settles(*code) {
                    Inlining::Many {
                        targets: vec![*code],
                        every: false,
                    }
                } else {
                    Inlining::None
                }
            }
            [Some(code)] if self.fits(*code, argc) => Inlining::One(*code),
            [_] => Inlining::None,
            // Several bodies inlined behind callee tests.
            many => {
                // An async callee's answer is a promise only its own call makes
                // ([`Builder::inline_call`]).
                let fitting: Vec<CodeId> = many
                    .iter()
                    .flatten()
                    .copied()
                    .filter(|&code| self.fits(code, argc) && !self.settles(code))
                    .collect();
                let every = fitting.len() == many.len() && self.fb.callees_complete(self.at);
                if fitting.is_empty() {
                    Inlining::None
                } else {
                    Inlining::Many {
                        targets: fitting,
                        every,
                    }
                }
            }
        }
    }

    /// A call the plan wrote out and the build left a call (`plan::missed`), with why.
    fn note_missed(&self, root: u32, targets: &Inlining, argc: u32) {
        let callee = self.frame.stack[self.frame.stack.len() - argc as usize - 2];
        let seen = self.fb.callees_at(self.at);
        let known = match self.graph.node(callee).op {
            Op::Constant(bits) if Value::from_bits(bits).is_object() => {
                Some(Value::from_bits(bits).as_handle())
            }
            _ => None,
        };
        let Some(function) = known.or_else(|| seen.first().copied()) else {
            return;
        };
        let Some(node) = self.plan_node else { return };
        match self.plain_body(function) {
            None => {
                // Planned only where the plan could read it, a body the plan chose is one it names.
                if self.plan.chosen_at(node, self.at) {
                    super::plan::missed(root, "callee unreadable on the builder's thread");
                }
            }
            Some(body) if self.plan.decides(node, self.at, body) == Some(true) => {
                let why = match targets {
                    Inlining::Leave => "the site has never run",
                    _ if self.effected => "after an effect of the instruction",
                    _ if known.is_none() && self.fb.called_by(self.at).is_none() => {
                        "the site's callee not sure"
                    }
                    _ => "refused by the build",
                };
                super::plan::missed(root, why);
            }
            Some(_) => {}
        }
    }

    /// One call site's decision, for `ROCKJUMPER_JIT_TRACE_INLINE`.
    fn trace_inline(&self, targets: &Inlining, argc: u32) {
        let callee = self.frame.stack[self.frame.stack.len() - argc as usize - 2];
        let known = match self.graph.node(callee).op {
            Op::Constant(bits) if Value::from_bits(bits).is_object() => self
                .plain_body(Value::from_bits(bits).as_handle())
                .map(CodeId::raw),
            _ => None,
        };
        let root = self
            .inline
            .as_ref()
            .map_or(self.id, |inline| inline.chain[0]);
        let depth = self.inline.as_ref().map_or(0, |inline| inline.chain.len());
        let budget = self.inline_budget.get();
        let name = |code: u32| {
            self.engine
                .codes
                .try_get(CodeId::from_raw(code))
                .map_or_else(String::new, |body| {
                    let mut units = Vec::new();
                    self.engine.strings.append_units(body.name, &mut units);
                    String::from_utf16_lossy(&units)
                })
        };
        super::plan::trace(format!(
            "[inline] #{} {:?} in #{} `{}` pc {} depth {depth}: {targets:?} constant {:?} `{}` seen {:?} count {:?} cold {} budget {}/{} effected {}",
            root.raw(),
            self.graph.tier,
            self.id.raw(),
            name(self.id.raw()),
            self.at,
            known,
            known.map_or_else(String::new, name),
            self.fb.callees_at(self.at),
            self.code.call_count(self.at),
            self.failed(Failed::COLD),
            budget.general,
            budget.small,
            self.effected,
        ));
    }

    /// The body a function is a closure of, where inlinable ([`plan::plain_body`]).
    ///
    /// [`plan::plain_body`]: super::plan::plain_body
    fn plain_body(&self, function: u32) -> Option<CodeId> {
        super::plan::plain_body(self.engine, function)
    }

    /// The one `typeof` name this site answered, where a tag tells it ([`Op::TypeOfIs`]).
    fn one_type_of_answer(&self) -> Option<u8> {
        let answers = self.fb.type_of_answers(self.at);
        let which = answers.trailing_zeros() as u8;
        (answers.is_power_of_two() && matches!(which, 0 | 2..=6)).then_some(which)
    }

    /// The body a read of an unwritten function declaration holds (`Code::fixed_reads`).
    fn fixed_body(&self, callee: NodeId) -> Option<CodeId> {
        let &scope = self.fixed_functions.get(&callee)?;
        let Op::ScopeVar { index } = self.graph.node(callee).op else {
            return None;
        };
        let known = self.bet_scope(scope, 0)?;
        let value = *self.engine.scopes.get(known).values.get(index as usize)?;
        if !value.is_object() {
            return None;
        }
        self.plain_body(value.as_handle())
    }

    /// The value a loop phi stands for while every built edge brings the same one.
    ///
    /// Braun et al.'s trivial phis, through nested loops too.
    fn carried_from(&self, node: NodeId) -> NodeId {
        if self.graph.node(node).op != Op::Phi {
            return node;
        }
        // Only a twin's, through the phis of an ordinary body's nested loops this would inline
        // callees that cost more than they save.
        if !self
            .code
            .flags
            .contains(crate::bytecode::CodeFlags::PRIVILEGED)
        {
            return self.carried_along(node);
        }
        let mut phis: smallvec::SmallVec<[NodeId; 8]> = smallvec::SmallVec::new();
        phis.push(node);
        let mut value = None;
        let mut next = 0;
        while let Some(&phi) = phis.get(next) {
            next += 1;
            for &input in &self.graph.node(phi).inputs {
                if self.graph.node(input).op == Op::Phi {
                    if !phis.contains(&input) {
                        if phis.len() == 16 {
                            return node;
                        }
                        phis.push(input);
                    }
                } else if value.is_some_and(|value| value != input) {
                    return node;
                } else {
                    value = Some(input);
                }
            }
        }
        value.unwrap_or(node)
    }

    /// [`Builder::carried_from`] one phi at a time, a phi that reads only itself and one value.
    fn carried_along(&self, node: NodeId) -> NodeId {
        let mut at = node;
        for _ in 0..8 {
            let held = self.graph.node(at);
            if held.op != Op::Phi {
                return at;
            }
            let mut from = None;
            for &input in &held.inputs {
                if input == at || Some(input) == from {
                    continue;
                }
                if from.is_some() {
                    return at;
                }
                from = Some(input);
            }
            match from {
                Some(from) => at = from,
                None => return at,
            }
        }
        at
    }

    /// The body of `sort`'s twin, where the realm has made its twins.
    fn sort_twin(&self) -> Option<CodeId> {
        let twin = *self.engine.realm.twins.get(13)?;
        self.engine.code_of_function(Value::object(twin.raw()))
    }

    /// The body a closure made in this graph is of.
    fn made_body(&self, callee: NodeId) -> Option<CodeId> {
        match self.graph.node(callee).op {
            Op::NewClosure { code, .. } => Some(CodeId::from_raw(code)),
            Op::Runtime(RuntimeCall::Closure { code, index }) => {
                match self
                    .engine
                    .codes
                    .get(CodeId::from_raw(code))
                    .constants
                    .get(index as usize)
                {
                    Some(Constant::Function(body)) => Some(*body),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Whether a body may be inlined at a call passing `argc` arguments, within the budget.
    fn fits(&self, code: CodeId, argc: u32) -> bool {
        self.fits_as(code, argc, false)
    }

    /// The same, or for a `new` where `constructing`, which a class constructor may be.
    fn fits_as(&self, code: CodeId, argc: u32, constructing: bool) -> bool {
        if self.graph.tier == rockjumper_jit::CompilationTier::Fast {
            use rockjumper_jit::CompilationTier as Tier;
            if self.no_inline() {
                return false;
            }
            let Some(body) = self.engine.codes.try_get(code) else {
                return false;
            };
            // `sort`'s twin inlined is the native call it replaces and no level of its own, its
            // comparator is the caller's callee.
            let sort = self.sort_twin();
            let depth = self.inline.as_ref().map_or(0, |inline| {
                inline.chain[1..]
                    .iter()
                    .filter(|&&held| Some(held) != sort)
                    .count()
            });
            let inside = code == self.id
                || self
                    .inline
                    .as_ref()
                    .is_some_and(|inline| inline.chain.contains(&code));
            let root = self
                .inline
                .as_ref()
                .map_or(self.id, |inline| inline.chain[0]);
            let (most, _, deepest) = rockjumper_jit::fast_inline();
            return depth < deepest && !inside
                && body.instrs.len() <= most.min(self.inline_budget.get().general)
                && body.locals as usize <= Tier::FAST_INLINE_LOCALS
                && super::plan::inlinable(self.engine, root, code, constructing)
                && self.arguments_fit(code, argc)
                // A long-running callee keeps its own entry and promotion budget, its loop must not
                // disappear inside a caller whose only tier polls are outside that loop.
                && self.engine.analysis(code).is_ok_and(|analysis| !analysis.shape.headers.iter().any(|&header| header));
        }
        let body = self.engine.codes.get(code);
        let budget = self.inline_budget.get();
        // Two general callees deep, small callees not counted.
        let sort = self.sort_twin();
        let general = self.inline.as_ref().map_or(0, |inline| {
            inline.chain[1..]
                .iter()
                .filter(|&&code| Some(code) != sort && !Self::small(self.engine.codes.get(code)))
                .count()
                + 1
        });
        let forwarded = self.forwarding.take() && body.instrs.len() <= 3 * inline_small();
        let room = match self
            .plan_node
            .and_then(|node| self.plan.decides(node, self.at, code))
        {
            Some(planned) => planned,
            None if Self::small(body) || forwarded => body.instrs.len() <= budget.small,
            None => {
                general < inline_depth() && body.instrs.len() <= inline_most().min(budget.general)
            }
        };
        // A body is not inlined inside itself, nor a large one below itself.
        let root = self
            .inline
            .as_ref()
            .map_or(self.id, |inline| inline.chain[0]);
        let inside = code == self.id
            || (!Self::small(body)
                && self
                    .inline
                    .as_ref()
                    .is_some_and(|inline| inline.chain.contains(&code)));
        let fits = room
            && !inside
            && super::plan::inlinable(self.engine, root, code, constructing)
            && self.arguments_fit(code, argc);
        self.forwarded_small.set(fits && forwarded);
        fits
    }

    /// Whether a callee's `arguments` can be made of the `argc` nodes this site passes.
    fn arguments_fit(&self, code: CodeId, argc: u32) -> bool {
        argc as usize <= ARGUMENTS_MOST
            || self
                .engine
                .analysis(code)
                .is_ok_and(|analysis| analysis.uses.arguments.is_none())
    }

    /// Whether a function closes over nothing a compiled body would keep alive.
    fn one_closure(&self, id: CodeId) -> bool {
        self.engine.feedback(id).one_closure()
            && !self
                .graph
                .nodes
                .iter()
                .any(|node| matches!(node.op, Op::NewClosure { code, .. } if code == id.raw()))
    }

    /// Whether a fixed binding may be relied on ([`Dependency::FixedFunctions`]).
    fn trusts_fixed_functions(&mut self) -> bool {
        !self
            .engine
            .watches
            .lexical_may_be_written(crate::heap::watch::Watches::FIXED_FUNCTIONS)
            && self.depend(Dependency::FixedFunctions)
    }

    /// An unassigned function declaration read in a known scope, as its closure.
    fn fixed_function(&mut self, scope: NodeId, depth: u32, index: u32) -> Option<Value> {
        if !self.fixed_read(depth, index) {
            return None;
        }
        let known = self.known_scope(scope)?;
        let value = *self.engine.scopes.get(known).values.get(index as usize)?;
        (value.is_object() && self.trusts_fixed_functions()).then_some(value)
    }

    /// A parameter nothing writes read in a known scope, as what its call passed.
    ///
    /// The scope is a closure's held as a constant, so the value is that closure's for good
    /// (`Code::settled_reads`). A debugger's write takes the body out as it does a fixed one's.
    fn settled_parameter(&mut self, scope: NodeId, depth: u32, index: u32) -> Option<Value> {
        let depth = u16::try_from(depth).ok()?;
        self.code
            .settled_reads
            .binary_search(&(self.at, depth, index))
            .ok()?;
        let known = self.known_scope(scope)?;
        let value = *self.engine.scopes.get(known).values.get(index as usize)?;
        (!value.is_empty() && self.trusts_fixed_functions()).then_some(value)
    }

    /// Whether the instruction reads a binding that only ever holds one body.
    fn fixed_read(&self, depth: u32, index: u32) -> bool {
        let Ok(depth) = u16::try_from(depth) else {
            return false;
        };
        self.code
            .fixed_reads
            .binary_search(&(self.at, depth, index))
            .is_ok()
    }

    fn holds_nothing(&self, function: u32) -> bool {
        let Some(object) = self
            .engine
            .objects
            .try_get(crate::heap::object::ObjectId::from_raw(function))
        else {
            return false;
        };
        let crate::heap::object::ObjectData::Function { scope, .. } = *object.data() else {
            return false;
        };
        scope.is_none() || scope == self.engine.realm.global_scope
    }

    /// Whether a function closes over nothing a run would let go of.
    fn lives_with_program(&self, function: u32) -> bool {
        let Some(object) = self
            .engine
            .objects
            .try_get(crate::heap::object::ObjectId::from_raw(function))
        else {
            return false;
        };
        let crate::heap::object::ObjectData::Function { mut scope, .. } = *object.data() else {
            return false;
        };
        while scope.is_some() && scope != self.engine.realm.global_scope {
            let held = self.engine.scopes.get(scope);
            if held.variable_environment() {
                return false;
            }
            scope = held.parent;
        }
        true
    }

    /// A call left a call, through its body's entry where known ([`Op::CallJs`]).
    fn call_left(&mut self, inputs: Vec<NodeId>, argc: u32, body: Option<CodeId>) -> NodeId {
        let op = match (&self.graph.node(inputs[0]).op, body) {
            (_, Some(body)) => Op::CallJs {
                code: body.raw(),
                argc,
            },
            (&Op::Constant(bits), None) => {
                match self.engine.code_of_function(Value::from_bits(bits)) {
                    Some(code) => Op::CallJs {
                        code: code.raw(),
                        argc,
                    },
                    None => Op::Invoke { argc },
                }
            }
            _ => Op::Invoke { argc },
        };
        self.effect(op, inputs, Repr::Tagged, Type::Any)
    }

    /// The body a site only ever called, where its callee is no constant.
    ///
    /// The call is that body's entry behind a callee body check.
    fn one_body_called(&self, callee: NodeId) -> Option<CodeId> {
        if self.effected
            || matches!(self.graph.node(callee).op, Op::Constant(_))
            || self.failed(Failed::SHAPE)
        {
            return None;
        }
        match self.fb.callees_at(self.at).as_slice() {
            [function] if self.fb.called_by(self.at) == Some(*function) => {
                self.engine.code_of_function(Value::object(*function))
            }
            _ => None,
        }
    }

    /// Whether a callee is small enough to inline outside the general budget.
    fn small(body: &Code) -> bool {
        body.instrs.len() <= inline_small()
    }

    /// The call written out in place, its returns joined where the caller carries on.
    fn inline_call(&mut self, argc: u32, id: CodeId) -> Result<(), Refusal> {
        let at = self.frame.stack.len() - argc as usize - 2;
        let callee = self.frame.stack[at];
        // A site that only called one closure checks the callee by identity first, then by body,
        // only for a function closing over the top level, since the code keeps it alive.
        let constant = match self.graph.node(callee).op {
            Op::Constant(bits) => Some(Value::from_bits(bits)),
            _ => None,
        };
        match self.fb.callees_at(self.at).as_slice() {
            // A callee held as a constant, a method or a global function, is the function, its body
            // this one, nothing left to check.
            _ if constant.is_some_and(|held| self.engine.code_of_function(held) == Some(id)) => {}
            // A closure made in this graph is of the body it was made of, nothing to check, and a
            // closure nothing else holds is made not at all.
            _ if self.made_body(callee) == Some(id) => {}
            // A function declaration nothing writes ([`Code::fixed_reads`]), every closure the
            // binding holds is of the one body the site called.
            _ if self.fixed_functions.contains_key(&callee) && self.trusts_fixed_functions() => {}
            // A function whose scopes live as long as the program is the callee from then on, so
            // its fixed bindings are constants ([`Builder::fixed_var`]).
            [function]
                if self.fb.called_by(self.at) == Some(*function)
                    && self.one_closure(id)
                    && !self.failed(Failed::SHAPE)
                    && !self.holds_nothing(*function)
                    && self.lives_with_program(*function) =>
            {
                let wanted = self.constant(Value::object(*function).bits());
                self.guarded(
                    Op::CheckClosure { call: true },
                    vec![callee, wanted],
                    Repr::None,
                    Type::Never,
                );
                self.frame.stack[at] = wanted;
            }
            [function]
                if self.fb.called_by(self.at) == Some(*function)
                    && self.one_closure(id)
                    && self.holds_nothing(*function) =>
            {
                let wanted = self.constant(Value::object(*function).bits());
                self.guarded(
                    Op::CheckCallee { code: id.raw() },
                    vec![callee, wanted],
                    Repr::None,
                    Type::Never,
                );
            }
            _ => {
                self.guarded(
                    Op::CheckCode { code: id.raw() },
                    vec![callee],
                    Repr::None,
                    Type::Never,
                );
            }
        }
        let settles = self.settles(id);
        let (join, returns) = self.inline_into(
            argc,
            id,
            None,
            None,
            if settles {
                special::SETTLES
            } else {
                special::INLINED
            },
        )?;
        self.after_inline(at, join, &returns);
        if settles && !returns.is_empty() {
            let answer = self.pop();
            let awaited = matches!(
                self.code.instrs.get(self.at as usize + 1),
                Some(Instr::Await)
            );
            let promise = self.async_answer(answer, awaited);
            self.push(promise);
        }
        Ok(())
    }

    /// Whether a callee is an async function that never awaits.
    fn settles(&self, code: CodeId) -> bool {
        self.engine
            .codes
            .get(code)
            .flags
            .contains(crate::bytecode::CodeFlags::ASYNC)
    }

    /// The promise an inlined async function answers.
    ///
    /// Where the next `await` takes the answer and no promise is needed, none is made.
    fn async_answer(&mut self, value: NodeId, awaited: bool) -> NodeId {
        let shape = self.engine.realm.promise_shape;
        if shape.is_none() {
            return self.effect(
                Op::Runtime(RuntimeCall::AsyncReturn),
                vec![value],
                Repr::Tagged,
                Type::Object,
            );
        }
        let constructor = Value::object(self.engine.realm.promise_constructor.raw()).bits();
        let key = self.engine.realm.keys.then.word();
        let probe = Engine::probe_of_name(key) as u32;
        let receiver = self.constant(constructor);
        let resolve = Op::PlainResolve {
            constructor,
            shape: shape.raw(),
            table: self.table,
            key,
            probe,
        };
        let plain = self.add(resolve, vec![receiver, value], Repr::Bool, Type::Bool);
        let fast = |builder: &mut Self| {
            if awaited {
                value
            } else {
                builder.from_window(
                    Op::NewPromise {
                        shape: shape.raw(),
                        fulfilled: true,
                    },
                    vec![value],
                )
            }
        };
        let ty = if awaited { Type::Any } else { Type::Object };
        let answer = self.either(plain, ty, fast, |builder| {
            builder.effect(
                Op::Runtime(RuntimeCall::AsyncReturn),
                vec![value],
                Repr::Tagged,
                Type::Object,
            )
        });
        if awaited {
            self.awaited_answer = Some(answer);
        }
        answer
    }

    /// The call inlined once per body the site called, each behind a callee body compare.
    ///
    /// A miss leaves where every body was inlined, else it is a call.
    fn inline_polymorphic(
        &mut self,
        argc: u32,
        targets: &[CodeId],
        every: bool,
    ) -> Result<(), Refusal> {
        let at = self.frame.stack.len() - argc as usize - 2;
        let callee = self.frame.stack[at];
        let body = self.add(Op::CodeOf, vec![callee], Repr::Int32, Type::Int32);
        let join = self.graph.block(self.at);
        let (frame, known, effected) = (self.frame.clone(), self.known.clone(), self.effected);
        let mut returns: Returns = Vec::new();
        let mut every = every && !self.failed(Failed::COLD);
        for &id in targets {
            // The budget each written out spends may leave none for the next.
            if !self.fits(id, argc) {
                every = false;
                continue;
            }
            let wanted = self.add(
                Op::Int32Constant(id.raw() as i32),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
            );
            let matches = self.add(Op::Int32Equal, vec![body, wanted], Repr::Bool, Type::Bool);
            let (then_to, else_to) = (self.graph.block(self.at), self.graph.block(self.at));
            let from = self.current.expect("a call from a block");
            self.graph.at_mut(then_to).predecessors.push(from);
            self.graph.at_mut(else_to).predecessors.push(from);
            self.end(End::Branch {
                condition: matches,
                then_to,
                else_to,
            });
            self.current = Some(then_to);
            self.known = known.clone();
            let (_, answered) = self.inline_into(argc, id, Some(join), None, special::INLINED)?;
            returns.extend(answered);
            self.current = Some(else_to);
            self.frame = frame.clone();
            self.known = known.clone();
        }
        // What follows a hand-back is never reached, so no call is built behind it.
        let answer = if every {
            self.guarded(Op::SoftDeopt, Vec::new(), Repr::None, Type::Never);
            self.frame.stack.truncate(at);
            self.constant(UNDEFINED)
        } else {
            let inputs: Vec<NodeId> = self.frame.stack.drain(at..).collect();
            // The callee none of the arms is, entered directly where a lazy binding was inlined.
            let armed = std::mem::replace(&mut self.effected, effected);
            let answer = match self.direct_wasm(&inputs, argc) {
                Some(answer) => answer,
                None => self.call_left(inputs, argc, None),
            };
            self.effected |= armed;
            answer
        };
        let from = self.current.expect("the ordinary call's block");
        self.graph.at_mut(join).predecessors.push(from);
        returns.push((from, answer, self.known.clone()));
        self.end(End::Goto(join));
        self.frame = frame;
        self.after_inline(at, join, &returns);
        Ok(())
    }

    /// A method call split on the receiver's layout, each arm's method an inlined constant.
    ///
    /// Answers whether it split.
    fn split_by_layout(&mut self, argc: u32) -> Result<bool, Refusal> {
        // How deep each arm's method is written out is what any callee's is ([`Self::fits`]).
        if self.effected || self.no_inline() || self.failed(Failed::SHAPE) {
            return Ok(false);
        }
        if !matches!(decode(self.code.instrs[self.at as usize]).last(), Some(Micro::Call { argc: last }) if *last == argc)
        {
            return Ok(false);
        }
        let at = self.frame.stack.len() - argc as usize - 2;
        let (callee, receiver) = (self.frame.stack[at], self.frame.stack[at + 1]);
        let Op::LoadPolymorphic { cases } = &self.graph.node(callee).op else {
            return Ok(false);
        };
        if self.graph.node(callee).inputs.first() != Some(&receiver)
            || !self.known.layouts.contains_key(&self.held(receiver))
        {
            return Ok(false);
        }
        let cases = cases.clone();
        if cases.len() < 2
            || cases
                .iter()
                .any(|case| case.holder == FieldCase::OWN || case.holder == FieldCase::ABSENT)
        {
            return Ok(false);
        }
        // Each arm's method, held as a constant, and the body it is a closure of.
        let mut arms: Vec<(u32, Value, Option<CodeId>)> = Vec::with_capacity(cases.len());
        for case in &cases {
            let Some(method) = self.constant_slot(
                crate::heap::object::ObjectId::from_raw(case.holder),
                case.slot,
            ) else {
                return Ok(false);
            };
            if !method.is_object() {
                return Ok(false);
            }
            let body = self
                .plain_body(method.as_handle())
                .filter(|&code| self.fits(code, argc));
            arms.push((case.shape, method, body));
        }
        // The arm the site calls most goes first.
        if let Some(site) = self.fb.call_site(self.at)
            && site.sure >= site.count / 4
        {
            arms.sort_by_key(|&(_, method, _)| method.as_handle() != site.function);
        }
        // Where nothing since the read can change a layout, the last arm needs no check.
        let exhaustive = self.graph.nodes[callee.0 as usize + 1..]
            .iter()
            .all(|node| {
                let effects = rockjumper_jit::opt::effects::Effects::of(&node.op);
                !effects.reshapes && !effects.calls
            });
        let layout = self.add(Op::LoadShape, vec![receiver], Repr::Int32, Type::Int32);
        let join = self.graph.block(self.at);
        let (frame, known, effected) = (self.frame.clone(), self.known.clone(), self.effected);
        let key = self.held(receiver);
        let mut returns: Returns = Vec::new();
        let last = arms.len() - 1;
        for (arm, &(shape, method, body)) in arms.iter().enumerate() {
            // Each arm begins where the call does, nothing done yet in its instruction.
            self.frame = frame.clone();
            self.known = known.clone();
            self.effected = effected;
            let is = self.add(Op::ShapeIs(shape), vec![layout], Repr::Bool, Type::Bool);
            let otherwise = if arm < last {
                let (then_to, else_to) = (self.graph.block(self.at), self.graph.block(self.at));
                let from = self.current.expect("a call from a block");
                self.graph.at_mut(then_to).predecessors.push(from);
                self.graph.at_mut(else_to).predecessors.push(from);
                self.end(End::Branch {
                    condition: is,
                    then_to,
                    else_to,
                });
                self.current = Some(then_to);
                Some(else_to)
            } else {
                if !exhaustive {
                    self.guarded(Op::CheckTrue, vec![is], Repr::None, Type::Never);
                }
                None
            };
            self.known.exact(key, shape);
            let method = self.constant(method.bits());
            self.frame.stack[at] = method;
            if let Some(code) = body {
                let (_, answered) =
                    self.inline_into(argc, code, Some(join), None, special::INLINED)?;
                returns.extend(answered);
            } else {
                let inputs: Vec<NodeId> = self.frame.stack[at..].to_vec();
                let answer = self.effect(Op::Invoke { argc }, inputs, Repr::Tagged, Type::Any);
                let from = self.current.expect("the call's block");
                self.graph.at_mut(join).predecessors.push(from);
                returns.push((from, answer, self.known.clone()));
                self.end(End::Goto(join));
            }
            if let Some(else_to) = otherwise {
                self.current = Some(else_to);
            }
        }
        self.frame = frame;
        self.after_inline(at, join, &returns);
        Ok(true)
    }

    /// One callee's body built into this graph, its returns going to `join`.
    fn inline_into(
        &mut self,
        argc: u32,
        id: CodeId,
        join: Option<BlockId>,
        new_target: Option<NodeId>,
        marker: u32,
    ) -> Result<(BlockId, Returns), Refusal> {
        let body = self.engine.codes.get(id);
        let settles = marker == special::SETTLES;
        if self.settles(id) != settles {
            return Err(self.inline_refused(
                id,
                "an async callee written out where its call makes no promise",
            ));
        }
        let analysis = self
            .engine
            .analysis(id)
            .map_err(|why| self.inline_refused(id, &why))?;
        let uses = analysis.uses;
        // Its `arguments` is made of the argument nodes ([`Builder::make_arguments`]), not mapped
        // onto the parameters' slots, and not of more than a runtime call takes.
        if uses.arguments.is_some()
            && (!body.mapped_params.is_empty() || argc as usize > ARGUMENTS_MOST)
        {
            return Err(self.inline_refused(id, "a callee whose `arguments` is mapped or too long"));
        }
        let at = self.frame.stack.len() - argc as usize - 2;
        let (callee, receiver) = (self.frame.stack[at], self.frame.stack[at + 1]);
        let args: Vec<NodeId> = self.frame.stack[at + 2..].to_vec();
        // Asked of the caller's reads, while the dependency still goes into the caller's graph.
        let fixed_scope = self
            .fixed_functions
            .get(&callee)
            .copied()
            .filter(|_| self.trusts_fixed_functions());
        // The caller as it stands at the call, its operands still on its stack, and where it
        // carries on once the callee has returned.
        let scopes = (!self.frame.pushed.is_empty()).then(|| {
            self.add(
                Op::Int32Constant(self.frame.pushed.len() as i32),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
            )
        });
        let mut outer = self.frame_words(&self.frame, scopes);
        let resume = self.add(
            Op::Int32Constant(self.at as i32 + 1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
        );
        outer.push((marker, resume));
        // An async callee's throw is its promise's rejection, so its throwing nodes carry frames.
        let catching = settles
            || catches(self.code, self.at).is_some()
            || self.inline.as_ref().is_some_and(|inline| inline.catching);
        let mut chain = self
            .inline
            .as_ref()
            .map_or_else(|| vec![self.id], |inline| inline.chain.clone());
        chain.push(id);
        // Into the callee's first block, knowing what the caller knew.
        let known = self.known.clone();
        let entry = self.graph.block(body.entry);
        let join = join.unwrap_or_else(|| self.graph.block(self.at));
        let from = self.current.expect("a call from a block");
        self.graph.at_mut(entry).predecessors.push(from);
        self.end(End::Goto(entry));
        let graph = std::mem::take(&mut self.graph);
        // A callee the plan chose was paid for when it was chosen, and a twin is not paid for.
        let planned = self
            .plan_node
            .and_then(|node| self.plan.child(node, self.at, id));
        // Small callees are free, also in a Fast graph.
        if planned.is_none() && !body.flags.contains(crate::bytecode::CodeFlags::PRIVILEGED) {
            let mut budget = self.inline_budget.get();
            if Self::small(body) || self.forwarded_small.take() {
                budget.small = budget.small.saturating_sub(body.instrs.len());
            } else {
                budget.general = budget.general.saturating_sub(body.instrs.len());
            }
            self.inline_budget.set(budget);
        }
        let mut inner = Builder::new(
            self.engine,
            id,
            body,
            &analysis.shape,
            &analysis.liveness,
            uses,
            None,
        );
        inner.root = self.root;
        inner.inline_budget = std::rc::Rc::clone(&self.inline_budget);
        inner.plan = std::rc::Rc::clone(&self.plan);
        inner.plan_node = planned;
        inner.twin_classes = self
            .twin_to_come
            .take()
            .filter(|_| body.flags.contains(crate::bytecode::CodeFlags::PRIVILEGED));
        inner.graph = graph;
        inner.graph.body = id.raw();
        inner.graph.handles |= !body.handlers.is_empty();
        let outside = inner.graph.enter(self.id.raw(), self.at, receiver, callee);
        inner.table = self.table;
        inner.closure = match inner.graph.node(callee).op {
            Op::Constant(bits) if Value::from_bits(bits).is_object() => Some(
                crate::heap::object::ObjectId::from_raw(Value::from_bits(bits).as_handle()),
            ),
            _ => None,
        };
        // Not a constant, the closure the site called alone or one a read here found is a hint.
        inner.hint = self
            .fb
            .called_by(self.at)
            .or_else(|| self.peeked.get(&callee).copied())
            .filter(|_| inner.closure.is_none())
            .filter(|&function| self.engine.code_of_function(Value::object(function)) == Some(id))
            .map(|function| (callee, crate::heap::object::ObjectId::from_raw(function)));
        inner.asked = self.asked;
        inner.known = known;
        inner.current = Some(entry);
        // A callee deeper down throws to the same handler where nothing of its own catches first.
        let inherited = self
            .inline
            .as_ref()
            .and_then(|inline| inline.throws_to)
            .filter(|_| catches(self.code, self.at).is_none());
        let throws_to = inherited.filter(|_| !settles).or_else(|| {
            caught_at(self.code, self.at).copied().filter(|handler| {
                !settles
                    && self.inline.is_none()
                    && self.plan.caught
                    && self.shape.depth_at(handler.catch) == Some(handler.stack_depth + 1)
                    && self.frame.pushed.len() as u32 == handler.scope_depth
                    && self.frame.stack.len() >= handler.stack_depth as usize
            })
        });
        inner.inline = Some(Inline {
            outer,
            args,
            catching,
            throws_to,
            throws: Vec::new(),
            join,
            returns: Vec::new(),
            chain,
            new_target,
        });
        // One body, one set of facts, what an inlined callee holds as a constant is held by the
        // body it is inlined into, one validity byte, its checks numbered with the caller's.
        inner.validity = self.validity;
        inner.offered = self.offered;
        inner.generic = self.generic;
        inner.checks = std::mem::take(&mut self.checks);
        inner.check_blocks = std::mem::take(&mut self.check_blocks);
        inner.enter_inline(callee, receiver, argc, fixed_scope);
        let built = inner.walk();
        // The callee's own calls check where they are. Its last one's check is the caller's to lay
        // down after the instruction.
        self.ran |= inner.ran;
        self.validity = inner.validity;
        self.checks = std::mem::take(&mut inner.checks);
        self.check_blocks = std::mem::take(&mut inner.check_blocks);
        self.graph = std::mem::take(&mut inner.graph);
        self.graph.body = self.id.raw();
        self.graph.leave(outside);
        if let Some(deeper) = inner.refused_inline {
            self.refused_inline = Some(deeper);
        }
        if let Err(why) = built {
            return Err(self.inline_refused(id, &why));
        }
        // Each throw the callee caught in place goes to the caller's handler, with the caller's
        // frame as it stood at the call, its stack as the `try` found it, the error on it.
        let (throws, handler) = inner
            .inline
            .as_mut()
            .map_or_default(|inline| (std::mem::take(&mut inline.throws), inline.throws_to));
        if let Some(inline) = self.inline.as_mut()
            && inline.throws_to.is_some()
            && handler.is_some()
        {
            inline.throws.extend(throws);
        } else if let Some(handler) = handler {
            for landing in throws {
                self.current = Some(landing);
                let error = self.add(
                    Op::Runtime(RuntimeCall::TakeError),
                    Vec::new(),
                    Repr::Tagged,
                    Type::Any,
                );
                let mut frame = self.frame.clone();
                frame.stack.truncate(handler.stack_depth as usize);
                frame.stack.push(error);
                // As in `catch_in_place`, heard on the way into the `catch`.
                self.poll_catch(handler.catch, &frame);
                self.edge(handler.catch, frame);
                let target = self.block_at(handler.catch);
                // As in `catch_in_place`, the `catch` checks what the throwing call may change.
                self.check_blocks.insert(target);
                self.end(End::Goto(target));
            }
            self.current = None;
        }
        // Each return with what the callee's code knew there, the caller's facts less what the
        // callee did to them.
        let returns = inner.inline.take().map_or_default(|inline| inline.returns);
        Ok((
            join,
            returns
                .into_iter()
                .map(|(from, value)| (from, value, inner.ends.remove(&from).unwrap_or_default()))
                .collect(),
        ))
    }

    /// Back in the caller, with the callee's answer where its operands were.
    fn after_inline(&mut self, at: usize, join: BlockId, returns: &[(BlockId, NodeId, Known)]) {
        self.frame.stack.truncate(at);
        // What every way back knew, a getter that wrote nothing leaves the caller knowing all it
        // knew before the call.
        let mut knowns = returns.iter().map(|(_, _, known)| known);
        self.known = knowns
            .next()
            .map_or_default(|first| knowns.fold(first.clone(), |known, other| known.meet(other)));
        self.constants.clear();
        self.effected = true;
        match returns {
            // A callee that never returns leaves the join with no way in, closed so that the graph
            // has no open block, and never reached.
            [] => {
                self.current = Some(join);
                let undefined = self.constant(UNDEFINED);
                self.end(End::Return(undefined));
                self.current = None;
            }
            [(_, value, _)] => {
                self.current = Some(join);
                self.push(*value);
            }
            many => {
                self.current = Some(join);
                let inputs: Vec<NodeId> = many.iter().map(|&(_, value, _)| value).collect();
                // What every return answers, the answer is, a callee whose returns are all numbers
                // answers a number.
                let ty = inputs
                    .iter()
                    .map(|&input| self.graph.node(input).ty)
                    .fold(Type::Never, Type::meet);
                let phi = self.graph.add(Op::Phi, inputs, Repr::Tagged, ty, self.at);
                self.graph.at_mut(join).phis.push(phi);
                self.push(phi);
            }
        }
    }

    /// Why an inlined callee could not be built, so the engine leaves it a call.
    fn inline_refused(&mut self, id: CodeId, why: &str) -> Refusal {
        self.refused_inline.get_or_insert(id);
        format!("a callee written out in place (#{}): {why}", id.raw())
    }

    /// The callee's frame, from what the caller passed.
    fn enter_inline(
        &mut self,
        callee: NodeId,
        receiver: NodeId,
        argc: u32,
        fixed_scope: Option<NodeId>,
    ) {
        let args = self
            .inline
            .as_ref()
            .map_or_default(|inline| inline.args.clone());
        let new_target = self.inline.as_ref().and_then(|inline| inline.new_target);
        let undefined = self.constant(UNDEFINED);
        let parameters = self.code.param_count.min(self.code.locals) as usize;
        let locals: Vec<NodeId> = (0..self.code.locals as usize)
            .map(|slot| {
                if slot < parameters {
                    args.get(slot).copied().unwrap_or(undefined)
                } else {
                    undefined
                }
            })
            .collect();
        let count = self.add(
            Op::Int32Constant(argc as i32),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
        );
        let mut special = vec![callee, new_target.unwrap_or(undefined), count];
        if self.uses.this.is_some() {
            let strict = self.code.flags.contains(crate::bytecode::CodeFlags::STRICT);
            let global = self.engine.realm.global_this.as_handle();
            // A receiver known to be an object is its own `this` in either mode.
            let this = if strict || self.is_object(receiver) {
                receiver
            } else {
                let this = self.add(
                    Op::CoerceThis { global },
                    vec![receiver],
                    Repr::Tagged,
                    Type::Object,
                );
                self.known.objects.insert(Held::Node(this));
                this
            };
            special.push(this);
        }
        if self.uses.scopes > 0 {
            // A closure made in this graph closed over the scope it was made with.
            let scope = match self.graph.node(callee).op {
                Op::NewClosure { .. } | Op::Runtime(RuntimeCall::Closure { .. }) => {
                    self.graph.node(callee).inputs[0]
                }
                _ => match fixed_scope {
                    Some(scope) => scope,
                    None => self.scope_step(Walk::Closure, callee, Op::ClosureScope, Repr::Tagged),
                },
            };
            special.push(scope);
        }
        // An async callee's, which never awaits, no generator, as on its ordinary entry.
        if self.uses.generator.is_some() {
            special.push(undefined);
        }
        // No `arguments` object until the body first asks for it, as on the root's ordinary entry.
        if self.uses.arguments.is_some() {
            special.push(self.constant(EMPTY_BITS));
        }
        self.frame = Frame {
            locals,
            stack: Vec::new(),
            special,
            pushed: Vec::new(),
        };
        self.before.clone_from(&self.frame);
        let frame = self.frame.clone();
        let first = self.block_at(self.code.entry);
        self.poll_entry(first, &frame);
        self.edge(self.code.entry, frame);
        self.end(End::Goto(first));
    }

    /// While a profile is taken, a doorbell look on the way into a function.
    fn poll_entry(&mut self, first: BlockId, frame: &Frame) {
        if self.engine.jit.profiling()
            || (self.graph.tier == rockjumper_jit::CompilationTier::Fast
                && self.engine.config.fast_tier
                && self.inline.is_none())
            || self.entered_at_loop(false)
        {
            self.poll_at(self.graph.at(first).at, frame, false);
        }
    }

    /// A Peak body built with a loop entry, counting the calls it is entered by.
    ///
    /// The calls it counts ask once for a body without the entry ([`Engine::jit_tier_poll`]).
    fn entered_at_loop(&self, back_edge: bool) -> bool {
        !back_edge
            && self.graph.tier == rockjumper_jit::CompilationTier::Peak
            && self.inline.is_none()
            && self.engine.config.fast_tier
            && self
                .osr
                .is_some_and(|osr| self.entry_cost || loops_around(self.code, osr.header) >= 2)
    }

    /// The call count added after all, where the loop entry cost the body a constant.
    fn count_calls_where_the_entry_cost(&mut self) {
        let Some((block, first, frame)) = self.uncounted_entry.take() else {
            return;
        };
        self.entry_cost = self.entry_cost_a_constant();
        if !self.entered_at_loop(false) {
            return;
        }
        let current = self.current.replace(block);
        self.poll_at(first, &frame, false);
        self.current = current;
    }

    /// Whether the loop entry cost the body a number it held as a constant.
    fn entry_cost_a_constant(&self) -> bool {
        let Some(osr) = self.osr else { return false };
        let Some(&Some(header)) = self.blocks.get(osr.header as usize) else {
            return false;
        };
        let held = self.graph.at(header);
        let Some(way) = held
            .predecessors
            .iter()
            .position(|from| self.graph.entries.iter().any(|&(_, root)| root == *from))
        else {
            return false;
        };
        held.phis.iter().any(|&phi| {
            let inputs = &self.graph.node(phi).inputs;
            let Some(&entered) = inputs.get(way) else {
                return false;
            };
            // What every other way brings, the phi itself round the loop, where the loop writes
            // nothing to the local.
            let mut others = inputs
                .iter()
                .enumerate()
                .filter(|&(at, &value)| at != way && value != phi)
                .map(|(_, &value)| value);
            let Some(one) = others.next() else {
                return false;
            };
            let number = match self.graph.node(one).op {
                Op::Int32Constant(_) | Op::Float64Constant(_) => true,
                Op::Constant(bits) => Value::from_bits(bits).is_number(),
                _ => false,
            };
            number && one != entered && others.all(|value| value == one)
        })
    }

    /// The cases a read or write needs for what is known of the object.
    fn known_cases<C>(
        &self,
        key: Held,
        cases: Vec<C>,
        shape_of: impl Fn(&C) -> u32,
    ) -> (Vec<C>, bool) {
        let Some(possible) = self.known.possible(key) else {
            return (cases, false);
        };
        if !possible
            .iter()
            .all(|&shape| cases.iter().any(|case| shape_of(case) == shape))
        {
            return (cases, false);
        }
        (
            cases
                .into_iter()
                .filter(|case| possible.contains(&shape_of(case)))
                .collect(),
            true,
        )
    }

    /// The receiver checked to have one of these layouts, commonest first.
    fn guard_layouts(&mut self, object: NodeId, layouts: Layouts) {
        self.guard_object(object);
        self.guarded(
            Op::CheckShapes(layouts.iter().copied().collect()),
            vec![object],
            Repr::None,
            Type::Never,
        );
        let key = self.held(object);
        self.known.one_of(key, layouts);
    }

    /// Whether the body may rely on layout `shape` staying stable.
    fn relies_on_stable(&mut self, shape: u32) -> bool {
        self.engine
            .shapes
            .try_get(crate::heap::shape::ShapeId::from_raw(shape))
            .is_some_and(super::super::heap::shape::Shape::stable)
            && self.depend(Dependency::Stable { shape })
    }

    /// Whether `node` is a constant object of the stable layout `shape`.
    fn constant_of_stable(&self, node: NodeId, shape: u32) -> bool {
        let Op::Constant(bits) = self.graph.node(node).op else {
            return false;
        };
        let value = Value::from_bits(bits);
        value.is_object()
            && self
                .engine
                .objects
                .try_get(crate::heap::object::ObjectId::from_raw(value.as_handle()))
                .is_some_and(|held| held.shape.raw() == shape)
            && self
                .engine
                .shapes
                .try_get(crate::heap::shape::ShapeId::from_raw(shape))
                .is_some_and(super::super::heap::shape::Shape::stable)
    }

    /// The receiver is an object with this layout, or the body leaves.
    fn guard_shape(&mut self, object: NodeId, shape: u32) {
        let key = self.held(object);
        if self.known.shapes.get(&key) == Some(&shape) {
            return;
        }
        // A value of a field typed by this layout is of it unless nullish where allowed.
        if let Some(fact) = self.known.fields_of_objects.get(&key).cloned()
            && fact.layout == shape
            && self.rely_on_field(&fact, true)
        {
            if fact.nullable {
                self.guard_not_nullish(object);
            }
            // What no check here proves, the body's dependencies promise, said to the passes that
            // ask for a check before they lift a read through the object.
            self.add(
                Op::KnownLayout { layout: shape },
                vec![object],
                Repr::None,
                Type::Never,
            );
            self.known.exact(key, shape);
            self.known.objects.insert(key);
            return;
        }
        // A constant of a stable layout is of it.
        if self.constant_of_stable(object, shape) && self.depend(Dependency::Stable { shape }) {
            self.add(
                Op::KnownLayout { layout: shape },
                vec![object],
                Repr::None,
                Type::Never,
            );
            self.known.exact(key, shape);
            self.known.objects.insert(key);
            return;
        }
        self.guard_object(object);
        let held = self.add(Op::LoadShape, vec![object], Repr::Int32, Type::Int32);
        let same = self.add(Op::ShapeIs(shape), vec![held], Repr::Bool, Type::Bool);
        self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
        self.known.exact(key, shape);
    }

    /// The side of a strict equality that may be compared by its bits.
    fn identity_side(&self, left: NodeId, right: NodeId) -> Option<NodeId> {
        let known = |value: NodeId| {
            self.is_object(value)
                || matches!(
                    self.graph.node(value).ty,
                    Type::Object | Type::Null | Type::Undefined | Type::Bool
                )
        };
        if known(left) {
            return Some(left);
        }
        if known(right) {
            return Some(right);
        }
        if self.failed(Failed::SHAPE) || self.effected {
            return None;
        }
        let bets = |value: NodeId, bit: u8| {
            !matches!(
                self.graph.node(value).ty,
                Type::Int32 | Type::Number | Type::String
            ) && !self.known.strings.contains(&self.held(value))
                && !self.fb.saw(self.at, bit)
        };
        if bets(left, Code::SAW_LEFT_VALUE) {
            Some(left)
        } else if bets(right, Code::SAW_RIGHT_VALUE) {
            Some(right)
        } else {
            None
        }
    }

    /// Whether a strict equality here compares two values by their bits.
    fn identities(&self, left: NodeId, right: NodeId) -> bool {
        if self.failed(Failed::SHAPE) || self.effected || !self.fb.saw(self.at, Code::SAW_OTHER) {
            return false;
        }
        let fits = |value: NodeId, bit: u8| {
            self.known_identity(value)
                || (!matches!(self.graph.node(value).ty, Type::Int32 | Type::Number)
                    && !self.fb.saw(self.at, bit))
        };
        // Against a literal too, where the other side has only ever been compared by its bits,
        // checked once, and every literal after it a compare, as in a `switch` on a string.
        fits(left, Code::SAW_LEFT_LOOSE) && fits(right, Code::SAW_RIGHT_LOOSE)
    }

    fn known_identity(&self, value: NodeId) -> bool {
        self.canonical(value)
            || self.is_object(value)
            || matches!(
                self.graph.node(value).ty,
                Type::Object | Type::Null | Type::Undefined | Type::Bool
            )
            || self.known.identities.contains(&self.held(value))
    }

    /// The value checked to be one `===` compares by bits.
    fn guard_identity(&mut self, value: NodeId) {
        if self.known_identity(value) || self.read_from_reference_field(value) {
            return;
        }
        self.guarded(Op::CheckIdentity, vec![value], Repr::None, Type::Never);
        let key = self.held(value);
        self.known.identities.insert(key);
    }

    /// The value checked to be an object, a singleton or a symbol.
    fn guard_reference(&mut self, value: NodeId) {
        if self.is_object(value)
            || matches!(
                self.graph.node(value).ty,
                Type::Object | Type::Null | Type::Undefined | Type::Bool
            )
            || self.read_from_reference_field(value)
        {
            return;
        }
        self.guarded(Op::CheckReference, vec![value], Repr::None, Type::Never);
    }

    /// A value read from a field of objects is compared by its bits.
    fn read_from_reference_field(&mut self, value: NodeId) -> bool {
        let key = self.held(value);
        self.known
            .fields_of_objects
            .get(&key)
            .cloned()
            .is_some_and(|fact| self.rely_on_field(&fact, false))
    }

    /// Whether a value is known to be an object.
    fn is_object(&self, value: NodeId) -> bool {
        let key = self.held(value);
        self.graph.node(value).ty == Type::Object
            || self.known.objects.contains(&key)
            || self.known.shapes.contains_key(&key)
            || self.known.layouts.contains_key(&key)
    }

    /// The value checked to be an object, once, an object stays one.
    fn guard_object(&mut self, value: NodeId) {
        if self.is_object(value) {
            return;
        }
        // A value of a field of objects is one, unless it is `null` or `undefined` where the field
        // holds those too.
        let key = self.held(value);
        if let Some(fact) = self.known.fields_of_objects.get(&key).cloned()
            && self.rely_on_field(&fact, false)
        {
            if fact.nullable {
                self.guard_not_nullish(value);
            }
            self.add(
                Op::KnownLayout {
                    layout: rockjumper_jit::layout::NONE_ID,
                },
                vec![value],
                Repr::None,
                Type::Never,
            );
            self.known.objects.insert(key);
            return;
        }
        self.guarded(Op::CheckObject, vec![value], Repr::None, Type::Never);
        let key = self.held(value);
        self.known.objects.insert(key);
    }

    /// The body registered on what a value read from a field of objects is ([`FieldFact`]).
    fn rely_on_field(&mut self, fact: &FieldFact, layout: bool) -> bool {
        if self.validity_byte().is_none() {
            return false;
        }
        for &owner in &fact.owners {
            self.depend_field(owner);
        }
        if layout {
            self.depend(Dependency::Stable { shape: fact.layout });
        }
        true
    }

    /// Whether a value is an array by the field it was read from ([`FieldFact::array`]).
    fn array_by_its_field(&mut self, value: NodeId) -> bool {
        let key = self.held(value);
        let Some(fact) = self.known.fields_of_objects.get(&key).cloned() else {
            return false;
        };
        if !fact.array || !self.rely_on_field(&fact, false) {
            return false;
        }
        if fact.nullable {
            self.guard_not_nullish(value);
        }
        true
    }

    /// Whether a value is `undefined` or `null`, one tag bit where read from a field.
    fn is_nullish(&mut self, value: NodeId) -> NodeId {
        let key = self.held(value);
        let op = match self.known.fields_of_objects.get(&key).cloned() {
            Some(fact) if self.rely_on_field(&fact, false) => Op::IsNullishReference,
            _ => Op::IsNullish,
        };
        self.add(op, vec![value], Repr::Bool, Type::Bool)
    }

    /// The value checked not to be `null` or `undefined`, or the body leaves.
    fn guard_not_nullish(&mut self, value: NodeId) {
        let nullish = self.is_nullish(value);
        let there = self.add(Op::BoolNot, vec![nullish], Repr::Bool, Type::Bool);
        self.guarded(Op::CheckTrue, vec![there], Repr::None, Type::Never);
    }

    /// The array checked to hold a dense run of one of `classes`.
    fn guard_kind(&mut self, array: NodeId, classes: u8) {
        self.guard_kind_for(array, classes, classes, true);
    }

    /// The kind check of a read at a site that met `met` ([`Builder::readable`]).
    fn guard_read_kind(&mut self, array: NodeId, met: u8) -> u8 {
        let classes = Self::readable(met);
        self.guard_kind_for(array, classes, met & classes, self.may_meet_shared());
        classes
    }

    /// Whether a read here lets a literal's shared run through ([`Code::SAW_SHARED`]).
    fn may_meet_shared(&self) -> bool {
        let read = matches!(
            self.code.instrs.get(self.at as usize),
            Some(Instr::GetElem | Instr::GetLocalElem { .. } | Instr::GetLocalElemToLocal { .. })
        );
        !read || self.twin_classes.is_some() || self.fb.saw(self.at, Code::SAW_SHARED)
    }

    /// [`Builder::guard_kind`] of an array about to be written, shared runs leaving.
    fn guard_kind_to_write(&mut self, array: NodeId, classes: u8, least: u8) {
        self.guard_kind_for(array, classes, least, false);
    }

    fn guard_kind_for(&mut self, array: NodeId, classes: u8, least: u8, shared: bool) {
        // A read takes a shared run as it takes the run's kind, but what was known of a read is no
        // proof for a write, which needs the run its own.
        let shared = if shared { kind::SHARED_CLASS } else { 0 };
        let (classes, least) = (classes | shared, least | shared);
        let key = self.held(array);
        let known = self.known.kinds.get(&key).copied();
        if known.is_some_and(|known| known & !classes == 0) {
            return;
        }
        let check = Op::CheckElementsKind {
            mask: kind::mask(classes),
            least: kind::mask(least),
            empty: false,
        };
        self.guarded(check, vec![array], Repr::None, Type::Never);
        // What was known holds as well, the array is of a class both allow.
        self.known
            .kinds
            .insert(key, known.map_or(classes, |known| known & classes));
    }

    /// The element classes an element site bets on ([`Code::dense_kind_at`]).
    fn site_classes(&self) -> u8 {
        if let Some(classes) = self.twin_classes {
            return classes;
        }
        let seen = self.fb.dense_kind_at(self.at);
        if seen == 0 { kind::ANY_CLASS } else { seen }
    }

    /// [`Builder::site_classes`] for a site of `array`'s elements.
    fn classes_of(&self, array: NodeId) -> u8 {
        let classes = self.site_classes();
        // What the receiver's elements make of a run of holes, its classes, and the hole.
        let made = self.twin_classes.is_some()
            && matches!(
                self.graph.node(self.carried_from(array)).op,
                Op::NewArrayOfLength { .. }
            );
        if made {
            classes | kind::HOLEY_CLASS
        } else {
            classes
        }
    }

    /// The classes a read of a site that met `classes` lets through.
    ///
    /// Narrower classes too, so a narrower array is no lost bet. A raw double run only where met.
    fn readable(classes: u8) -> u8 {
        let met = classes
            & (kind::SMI_CLASS | kind::NUMBER_CLASS | kind::DOUBLE_CLASS | kind::VALUE_CLASS);
        let words = kind::SMI_CLASS | kind::NUMBER_CLASS;
        let dense = if met & kind::VALUE_CLASS != 0 {
            words | met & kind::DOUBLE_CLASS | kind::VALUE_CLASS
        } else if crate::heap::object::raw_doubles() {
            if met & kind::NUMBER_CLASS != 0 {
                met | words
            } else {
                met
            }
        } else if met & kind::NUMBER_CLASS != 0 {
            words
        } else {
            met & kind::SMI_CLASS
        };
        dense | classes & kind::HOLEY_CLASS
    }

    /// What an element of a run of one of `classes` is.
    fn element_type(classes: u8) -> Type {
        let dense = classes & !kind::HOLEY_CLASS;
        if dense == kind::SMI_CLASS {
            Type::Int32
        } else if dense != 0 && dense & kind::VALUE_CLASS == 0 {
            Type::Number
        } else {
            Type::Any
        }
    }

    /// How a store of `value` into a run of `classes` may widen its kind.
    fn admit(&self, classes: u8, value: NodeId) -> Admit {
        let dense = classes & !kind::HOLEY_CLASS;
        match self.graph.node(value).ty {
            Type::Int32 => Admit::None,
            _ if dense == kind::VALUE_CLASS => Admit::None,
            Type::Number if dense & kind::SMI_CLASS == 0 => Admit::None,
            Type::Number if self.graph.raw_doubles => Admit::Double,
            Type::Number => Admit::Number,
            _ => Admit::Value,
        }
    }

    /// A store that may widen a kind widens every known class set.
    fn kinds_widened(&mut self, value: Option<NodeId>) {
        let numbers = if self.graph.raw_doubles {
            kind::NUMBER_CLASS | kind::DOUBLE_CLASS
        } else {
            kind::NUMBER_CLASS
        };
        let anything = match value.map(|value| self.graph.node(value).ty) {
            Some(Type::Int32) => return,
            Some(Type::Number) => 0,
            _ => kind::VALUE_CLASS,
        };
        for classes in self.known.kinds.values_mut() {
            if *classes & kind::SMI_CLASS != 0 {
                *classes |= numbers;
            }
            *classes |= anything;
        }
    }

    /// A run of numbers made a double run may be any object known as one.
    fn numbers_made_doubles(&mut self) {
        for classes in self.known.kinds.values_mut() {
            if *classes & (kind::SMI_CLASS | kind::NUMBER_CLASS) != 0 {
                *classes |= kind::DOUBLE_CLASS;
            }
        }
    }

    /// Where an array's dense run is and how long, loaded once ([`Known::runs`]).
    fn run_of(&mut self, array: NodeId) -> (NodeId, NodeId) {
        let key = self.held(array);
        if let Some(&held) = self.known.runs.get(&key) {
            return held;
        }
        let run = self.add(Op::LoadElements, vec![array], Repr::Address, Type::Any);
        let length = self.add(Op::LoadLength, vec![run], Repr::Int32, Type::Int32);
        self.known.runs.insert(key, (run, length));
        (run, length)
    }

    /// `index < length` checked, unless a larger constant index was checked against it.
    fn check_bounds(&mut self, index: NodeId, length: NodeId) {
        let constant = match self.graph.node(index).op {
            Op::Int32Constant(value) if value >= 0 => Some(value),
            _ => None,
        };
        if let Some(value) = constant
            && self
                .known
                .bounded
                .get(&length)
                .is_some_and(|&max| max >= value)
        {
            return;
        }
        let check = self.guarded(
            Op::CheckBounds,
            vec![index, length],
            Repr::None,
            Type::Never,
        );
        if let Some(value) = constant {
            self.known.bounded.insert(length, value);
            let strengthen = !self.failed(Failed::BOUNDS);
            self.block_bounds.push((check, length, value, strengthen));
        }
    }

    /// One check for every constant index a block uses against one length, the largest.
    ///
    /// Where its site has left for a bound already (`Failed::BOUNDS`), the checks stay as they
    /// were.
    fn strengthen_bounds(&mut self) {
        let checks = std::mem::take(&mut self.block_bounds);
        let Some(block) = self.current else { return };
        let mut lengths: Vec<NodeId> = Vec::new();
        for &(_, length, _, _) in &checks {
            if !lengths.contains(&length) {
                lengths.push(length);
            }
        }
        for length in lengths {
            let group: Vec<(NodeId, i32, bool)> = checks
                .iter()
                .filter(|held| held.1 == length)
                .map(|&(check, _, value, strengthen)| (check, value, strengthen))
                .collect();
            let Some(&(first, value, strengthen)) = group.first() else {
                continue;
            };
            let largest = group
                .iter()
                .map(|&(_, value, _)| value)
                .max()
                .unwrap_or(value);
            if group.len() < 2 || !strengthen || largest <= value {
                continue;
            }
            let Some(position) = self
                .graph
                .at(block)
                .nodes
                .iter()
                .position(|&node| node == first)
            else {
                continue;
            };
            let at = self.graph.node(first).at;
            let constant = self.graph.add(
                Op::Int32Constant(largest),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                at,
            );
            self.graph.node_mut(first).inputs[0] = constant;
            let later: Vec<NodeId> = group[1..].iter().map(|&(check, _, _)| check).collect();
            let nodes = &mut self.graph.at_mut(block).nodes;
            nodes.insert(position, constant);
            nodes.retain(|node| !later.contains(node));
            for check in later {
                self.graph.deopt_frame.remove(&check);
            }
        }
    }

    /// A run moved or resized, so every run's place and length is asked again.
    fn runs_moved(&mut self) {
        self.known.runs.clear();
        self.known.bounded.clear();
    }

    /// The object checked to be one that may grow a property in place.
    fn guard_plain(&mut self, object: NodeId) {
        let key = self.held(object);
        if self.known.plain.contains(&key) {
            return;
        }
        self.guarded(Op::CheckPlain, vec![object], Repr::None, Type::Never);
    }

    /// The value checked to be a bigint, a literal one taken as it is.
    fn guard_bigint(&mut self, value: NodeId) {
        if !matches!(self.graph.node(value).op, Op::Constant(bits) if Value::from_bits(bits).is_bigint())
        {
            let bigint = self.add(Op::TypeOfIs(6), vec![value], Repr::Bool, Type::Bool);
            self.guarded(Op::CheckTrue, vec![bigint], Repr::None, Type::Never);
        }
    }

    fn guard_string(&mut self, value: NodeId) {
        let key = self.held(value);
        if self.graph.node(value).ty == Type::String || self.known.strings.contains(&key) {
            return;
        }
        self.guarded(Op::CheckString, vec![value], Repr::None, Type::Never);
        self.known.strings.insert(key);
    }

    /// Notes an element site that bets on a dense run with nothing met at it as guessing.
    ///
    /// So what the guess loses is no loss of the site's, which the interpreter then learns.
    fn note_guess(&mut self) {
        let met = self.twin_classes.is_some()
            || self
                .fb
                .arithmetic_word(self.at)
                .is_some_and(|word| word != 0);
        if !met {
            self.graph
                .guessed
                .insert((self.graph.body, Site::instruction(self.at)));
        }
    }

    /// A property site that never ran leaves, so the interpreter learns it first.
    ///
    /// Answers whether it left.
    fn leave_if_never_ran(&mut self, site: u32, line: Option<crate::bytecode::Cache>) -> bool {
        let never = line.is_some_and(|line| line.learned == Learned::Nothing)
            && self.fb.seen_at(site).is_empty();
        if !never || self.effected || self.generic || self.failed(Failed::COLD) {
            return false;
        }
        self.guarded(Op::SoftDeopt, Vec::new(), Repr::None, Type::Never);
        true
    }

    fn guard_generation(&mut self) {
        if !self.known.generation {
            self.guarded(
                Op::CheckGeneration(self.engine.protos),
                Vec::new(),
                Repr::None,
                Type::Never,
            );
            self.known.generation = true;
        }
    }

    /// A slot's value, read once until something could write it.
    fn load_slot(&mut self, object: Option<NodeId>, holder: u32, slot: u32) -> NodeId {
        let key = match object {
            Some(object) => (self.held(object), slot),
            None => (
                Held::Constant(rockjumper_jit::layout::TAG_OBJECT | u64::from(holder)),
                slot,
            ),
        };
        if let Some(&value) = self.known.fields.get(&key) {
            return value;
        }
        let value = if let Some(object) = object {
            let capacity = self
                .capacity_for(object, slot)
                .expect("a slot is read of an object whose layouts place it alike");
            let (ty, layout) = self.field_holds(object, slot);
            let value = self.guarded(
                Op::LoadField { slot, capacity },
                vec![object],
                Repr::Tagged,
                ty,
            );
            // An object of the field's type has that layout, so reads off it need only a nullish
            // check.
            if let Some(fact) = layout {
                let held = self.held(value);
                self.known.fields_of_objects.insert(held, fact);
            }
            value
        } else {
            let id = crate::heap::object::ObjectId::from_raw(holder);
            if let Some(value) = self.constant_slot(id, slot) {
                self.constant(value.bits())
            } else {
                let capacity = self.engine.objects.get(id).capacity();
                self.guarded(
                    Op::LoadFieldOf {
                        holder,
                        slot,
                        capacity,
                    },
                    Vec::new(),
                    Repr::Tagged,
                    Type::Any,
                )
            }
        };
        self.known.fields.insert(key, value);
        value
    }

    /// Whether the step here is the inline one over an array ([`Builder::array_step`]).
    fn array_step_fits(&self) -> bool {
        self.fb.saw(self.at, Code::SAW_ARRAY_STEP)
            && !self.fb.saw(self.at, Code::SAW_OTHER_STEP)
            && !self.effected
            && !self.failed(Failed::SHAPE)
            && !self.failed(Failed::HOLE)
            && !self.failed(Failed::BOUNDS)
            && !self.failed(Failed::INT32)
            && self.engine.realm.array_iterator_next.is_some()
            && self.engine.realm.array_iterator_shape.is_some()
    }

    /// Whether a value whose truth, `typeof` or `== null` is asked is no `document.all` object.
    ///
    /// While no host made one, nothing is asked.
    fn detectable(&mut self, value: NodeId) -> bool {
        if matches!(
            self.graph.node(value).ty,
            Type::Bool | Type::Int32 | Type::Number | Type::String | Type::Undefined | Type::Null
        ) {
            return true;
        }
        if !self.engine.has_html_dda && self.depend(Dependency::NoHtmlDda) {
            return true;
        }
        if self.failed(Failed::NUMBER) {
            return false;
        }
        self.guarded(Op::CheckDetectable, vec![value], Repr::None, Type::Never);
        true
    }

    /// One step whose element nobody asked for, a hole of an array pattern.
    ///
    /// Over an array the inline step, otherwise the engine's ([`RuntimeCall::IteratorSkip`]).
    fn iterator_skip(&mut self) {
        let depth = self.frame.stack.len();
        let (iterator, next) = (self.frame.stack[depth - 3], self.frame.stack[depth - 2]);
        if self.array_step_fits() {
            return self.array_step(self.at + 1, iterator, next, false);
        }
        let unfinished = self.frame.stack[depth - 1];
        self.frame.stack[depth - 1] = self.constant(TRUE);
        let flag = self.effect(
            Op::Runtime(RuntimeCall::IteratorSkip),
            vec![iterator, next, unfinished],
            Repr::Tagged,
            Type::Any,
        );
        self.frame.stack[depth - 1] = flag;
    }

    /// Whether the `IteratorNext` being built is followed by its paired `IteratorStep`.
    fn paired_step(&self, target: Pc) -> bool {
        paired_at(self.code, self.at as usize, target)
    }

    fn iterator_next(&mut self, target: Pc) -> Result<(), Refusal> {
        let paired = self.paired_step(target);
        let depth = self.frame.stack.len();
        let (iterator, next) = (self.frame.stack[depth - 3], self.frame.stack[depth - 2]);
        if paired && self.calls_own_next() {
            return self.own_next(target, iterator, next);
        }
        // Every way below pushes the element, its continuation has nothing to read.
        if paired {
            self.stepped.push(self.at + 1);
        }
        if self.array_step_fits() {
            self.array_step(target, iterator, next, true);
            return Ok(());
        }
        // The `next` an opening in the code read as a constant ([`Builder::open_by_lines`]), which
        // step it is, known here rather than bet on.
        let known = match self.graph.node(next).op {
            Op::Constant(bits) if Value::from_bits(bits).is_object() => {
                Some(Value::from_bits(bits).as_handle())
            }
            _ => None,
        };
        let realm = &self.engine.realm;
        let is = |intrinsic: crate::heap::object::ObjectId| {
            intrinsic.is_some() && known == Some(intrinsic.raw())
        };
        let (known_generator, (map_next, set_next)) = (
            is(realm.generator_next),
            (realm.map_iterator_next, realm.set_iterator_next),
        );
        let known_table = if is(map_next) {
            Some(false)
        } else if is(set_next) {
            Some(true)
        } else {
            None
        };
        // A map's or a set's step, its `next` the realm's own, checked where re-entered.
        let steps = [
            Code::SAW_ARRAY_STEP,
            Code::SAW_OTHER_STEP,
            Code::SAW_GENERATOR_STEP,
            Code::SAW_MAP_STEP,
            Code::SAW_SET_STEP,
        ];
        let (code, at) = (self.fb, self.at);
        let only = |wanted: u8| {
            code.saw(at, wanted)
                && steps
                    .iter()
                    .all(|&other| other == wanted || !code.saw(at, other))
        };
        let seen_table = if only(Code::SAW_MAP_STEP) && map_next.is_some() {
            Some(false)
        } else if only(Code::SAW_SET_STEP) && set_next.is_some() {
            Some(true)
        } else {
            None
        };
        let table = known_table.or_else(|| seen_table.filter(|_| !self.failed(Failed::SHAPE)));
        if let Some(set) = table
            && known_table.is_none()
        {
            let intrinsic = self
                .constant(Value::object(if set { set_next.raw() } else { map_next.raw() }).bits());
            let same = self.add(
                Op::StrictEqual { content: false },
                vec![next, intrinsic],
                Repr::Bool,
                Type::Bool,
            );
            self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
        }
        // A generator, resumed by a call to its body (`Op::GeneratorResume`), its `next` the
        // realm's own.
        let generator = table.is_none()
            && (known_generator
                || (only(Code::SAW_GENERATOR_STEP) && self.engine.realm.generator_next.is_some()));
        if generator && !known_generator {
            let intrinsic =
                self.constant(Value::object(self.engine.realm.generator_next.raw()).bits());
            let same = self.add(
                Op::StrictEqual { content: false },
                vec![next, intrinsic],
                Repr::Bool,
                Type::Bool,
            );
            self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
        }
        if let Some(set) = table
            && !self.failed(Failed::SHAPE)
            && self.table_next(target, iterator, set).is_some()
        {
            return Ok(());
        }
        let unfinished = self.frame.stack[depth - 1];
        self.frame.stack[depth - 1] = self.constant(TRUE);
        let step = if let Some(set) = table {
            // A map's or a set's step, which runs no program, the entry, or `DONE`
            // ([`RuntimeCall::TableStep`]), or the throw of a receiver of another kind.
            self.effect(
                Op::Runtime(RuntimeCall::TableStep { set }),
                vec![iterator],
                Repr::Tagged,
                Type::Any,
            )
        } else if generator {
            let realm = self.engine.realm_index;
            let answer = self.effect(
                Op::GeneratorResume { realm },
                vec![iterator, next],
                Repr::Tagged,
                Type::Any,
            );
            self.add(
                Op::GeneratorStepped,
                vec![iterator, answer],
                Repr::Tagged,
                Type::Any,
            )
        } else if only(Code::SAW_OTHER_STEP) && !self.failed(Failed::SHAPE) {
            // An iterator of the program's own, its `next` called as any callee. Only a native
            // `next` is the engine's, which makes no `{value, done}`.
            let done_flag = self.constant(TRUE);
            let asked = self.add(
                Op::StrictEqual { content: false },
                vec![unfinished, done_flag],
                Repr::Bool,
                Type::Bool,
            );
            self.either(
                asked,
                Type::Any,
                |builder| builder.constant(rockjumper_jit::abi::DONE),
                |builder| {
                    let body = builder.add(Op::CodeOf, vec![next], Repr::Int32, Type::Int32);
                    let none =
                        builder.add(Op::Int32Constant(-1), Vec::new(), Repr::Int32, Type::Int32);
                    let native =
                        builder.add(Op::Int32Equal, vec![body, none], Repr::Bool, Type::Bool);
                    builder.either(
                        native,
                        Type::Any,
                        |builder| {
                            builder.effect(
                                Op::Runtime(RuntimeCall::IteratorNext),
                                vec![iterator, next, unfinished],
                                Repr::Tagged,
                                Type::Any,
                            )
                        },
                        |builder| {
                            let result = builder.effect(
                                Op::Invoke { argc: 0 },
                                vec![next, iterator],
                                Repr::Tagged,
                                Type::Any,
                            );
                            builder.effect(
                                Op::Runtime(RuntimeCall::IteratorStep),
                                vec![result],
                                Repr::Tagged,
                                Type::Any,
                            )
                        },
                    )
                },
            )
        } else {
            // The flag goes in too, an iterator that has said it is done is not asked again.
            self.effect(
                Op::Runtime(RuntimeCall::IteratorNext),
                vec![iterator, next, unfinished],
                Repr::Tagged,
                Type::Any,
            )
        };
        self.frame.stack[depth - 1] = unfinished;
        let done_bits = self.constant(rockjumper_jit::abi::DONE);
        let done = self.add(
            Op::StrictEqual { content: false },
            vec![step, done_bits],
            Repr::Bool,
            Type::Bool,
        );
        let mut taken = self.frame.clone();
        taken.stack[depth - 1] = self.constant(TRUE);
        self.push(step);
        let fallthrough = self.frame.clone();
        let then_to = self.block_at(target);
        let else_to = self.block_at(self.at + 1);
        self.edge(target, taken);
        self.edge(self.at + 1, fallthrough);
        self.end(End::Branch {
            condition: done,
            then_to,
            else_to,
        });
        Ok(())
    }

    /// Whether a `for…of` step calls a program's own `next` like any call ([`Builder::own_next`]).
    fn calls_own_next(&self) -> bool {
        let steps = [
            Code::SAW_ARRAY_STEP,
            Code::SAW_GENERATOR_STEP,
            Code::SAW_MAP_STEP,
            Code::SAW_SET_STEP,
        ];
        let callees = self.fb.callees_at(self.at);
        // A site whose callees died since names the body they ran instead.
        let bytecode = if callees.is_empty() {
            self.fb.dead_callee_body(self.at).is_some()
        } else {
            callees
                .iter()
                .all(|&function| self.plain_body(function).is_some())
        };
        self.fb.saw(self.at, Code::SAW_OTHER_STEP)
            && steps.iter().all(|&other| !self.fb.saw(self.at, other))
            && !self.failed(Failed::SHAPE)
            && bytecode
    }

    /// A program's own `next`, called as any callee, inlined where the plan has room.
    fn own_next(&mut self, target: Pc, iterator: NodeId, next: NodeId) -> Result<(), Refusal> {
        let depth = self.frame.stack.len();
        let unfinished = self.frame.stack[depth - 1];
        let done_flag = self.constant(TRUE);
        let finished = self.add(
            Op::StrictEqual { content: false },
            vec![unfinished, done_flag],
            Repr::Bool,
            Type::Bool,
        );
        // The way out holds the flag as the constant it was found to be, so the close it reaches
        // sees a loop that ran to its end.
        let mut left = self.frame.clone();
        left.stack[depth - 1] = done_flag;
        let (live, _) = self.split(finished, target, &left);
        self.current = Some(live);
        self.push(next);
        self.push(iterator);
        self.call(0)
    }

    /// `done` and `value` of an iterator result whose layout is known, read as slots.
    ///
    /// Also a join of results the graph made with one layout, which is bet on and checked.
    fn result_fields(&mut self, result: NodeId) -> Option<(NodeId, NodeId)> {
        let key = self.held(result);
        let known = self.known.plain.contains(&key)
            || matches!(self.graph.node(result).op, Op::NewObject { .. });
        let layout = if known {
            *self.known.shapes.get(&key)?
        } else if let Some(layout) = self
            .made_layout(result)
            .filter(|_| !self.failed(Failed::SHAPE))
        {
            layout
        } else {
            return self.joined_fields(result);
        };
        let keys = &self.engine.realm.keys;
        let held = crate::heap::shape::ShapeId::from_raw(layout);
        let (done, value) = (
            self.engine.shapes.lookup(held, keys.done)?,
            self.engine.shapes.lookup(held, keys.value)?,
        );
        if !done.attributes.is_direct_data() || !value.attributes.is_direct_data() {
            return None;
        }
        if !known {
            self.guard_shape(result, layout);
        }
        Some((
            self.load_slot(Some(result), 0, done.slot),
            self.load_slot(Some(result), 0, value.slot),
        ))
    }

    /// `done` and `value` of a join of results whose layouts each way in knew, read on the way in.
    ///
    /// As a `next` answering `{value, done: false}` and `{done: true}` makes them. A name no layout
    /// holds is `undefined` while nothing on the chain holds it either.
    fn joined_fields(&mut self, joined: NodeId) -> Option<(NodeId, NodeId)> {
        use crate::heap::shape::ShapeId;
        if self.graph.node(joined).op != Op::Phi {
            return None;
        }
        let block = BlockId(
            self.graph
                .blocks
                .iter()
                .position(|held| held.phis.contains(&joined))? as u32,
        );
        let inputs = self.graph.node(joined).inputs.clone();
        let predecessors = self.graph.at(block).predecessors.clone();
        // The join itself unread so far, as a write through it would reshape what it joins.
        let read = self.graph.blocks.iter().any(|held| {
            held.nodes
                .iter()
                .chain(&held.phis)
                .any(|&id| self.graph.node(id).inputs.contains(&joined))
        });
        if read || inputs.len() != predecessors.len() {
            return None;
        }
        let keys = [self.engine.realm.keys.done, self.engine.realm.keys.value];
        let mut ways = Vec::with_capacity(inputs.len());
        let mut chains = Vec::new();
        for (&input, &from) in inputs.iter().zip(&predecessors) {
            let layout = self.kept_layout(input, joined)?;
            let capacity = self.capacity_of(input)?;
            let mut slots = [None; 2];
            for (slot, key) in slots.iter_mut().zip(keys) {
                match self.engine.shapes.lookup(ShapeId::from_raw(layout), key) {
                    Some(found) if found.attributes.is_direct_data() => *slot = Some(found.slot),
                    None if self.absent_everywhere(layout, key) => chains.push(layout),
                    _ => return None,
                }
            }
            ways.push((input, from, capacity, slots));
        }
        self.guard_chains(&chains);
        let at = self.at;
        let mut joins = [Vec::new(), Vec::new()];
        for (input, from, capacity, slots) in ways {
            for (join, slot) in joins.iter_mut().zip(slots) {
                let (op, operands) = match slot {
                    Some(slot) => (Op::LoadField { slot, capacity }, vec![input]),
                    None => (Op::Constant(UNDEFINED), Vec::new()),
                };
                let read = self.graph.add(op, operands, Repr::Tagged, Type::Any, at);
                self.graph.at_mut(from).nodes.push(read);
                join.push(read);
            }
        }
        let [done, value] = joins.map(|reads| {
            let phi = self.graph.add(Op::Phi, reads, Repr::Tagged, Type::Any, at);
            self.graph.at_mut(block).phis.push(phi);
            phi
        });
        Some((done, value))
    }

    /// The layout an object was made with, where nothing but its own field writes and `joined`
    /// has read it since, so it has it still.
    fn kept_layout(&self, made: NodeId, joined: NodeId) -> Option<u32> {
        let Op::NewObject { shape, .. } = self.graph.node(made).op else {
            return None;
        };
        let kept = self
            .graph
            .blocks
            .iter()
            .flat_map(|block| &block.nodes)
            .all(|&id| {
                let node = self.graph.node(id);
                !node.inputs.contains(&made)
                    || matches!(node.op, Op::ObjectAddress)
                    || matches!(node.op, Op::StoreField { .. }) && node.inputs[0] == made
            });
        let joins_once = self
            .graph
            .blocks
            .iter()
            .flat_map(|block| &block.phis)
            .all(|&phi| phi == joined || !self.graph.node(phi).inputs.contains(&made));
        (kept && joins_once).then_some(shape)
    }

    /// The layout every object a join of made objects was made with.
    fn made_layout(&self, joined: NodeId) -> Option<u32> {
        let node = self.graph.node(joined);
        if node.op != Op::Phi || node.inputs.len() < 2 {
            return None;
        }
        let mut layouts = node
            .inputs
            .iter()
            .map(|&made| match self.graph.node(made).op {
                Op::NewObject { shape, .. } => Some(shape),
                _ => None,
            });
        let first = layouts.next()??;
        layouts.all(|layout| layout == Some(first)).then_some(first)
    }

    /// A map's or a set's step in place ([`Op::TableNext`]).
    fn table_next(&mut self, target: Pc, iterator: NodeId, set: bool) -> Option<()> {
        let (code, at) = (self.fb, self.at);
        let (keys, values, entries) = (
            code.saw(at, Code::SAW_KEYS),
            code.saw(at, Code::SAW_VALUES),
            code.saw(at, Code::SAW_ENTRIES),
        );
        let kind = match (keys, values, entries) {
            (false, false, true) => IterKind::Entry,
            (true, false, false) if !set => IterKind::Key,
            (false, true, false) => IterKind::Value,
            (true, _, false) if set => IterKind::Value,
            _ => return None,
        };
        let pair = if kind == IterKind::Entry {
            Some(self.array_of_elements(2)?)
        } else {
            None
        };
        let depth = self.frame.stack.len();
        let key = self.guarded(
            Op::TableNext {
                set,
                kind: kind.bits() as u8,
            },
            vec![iterator],
            Repr::Tagged,
            Type::Any,
        );
        self.effected = true;
        let done_bits = self.constant(rockjumper_jit::abi::DONE);
        let done = self.add(
            Op::StrictEqual { content: false },
            vec![key, done_bits],
            Repr::Bool,
            Type::Bool,
        );
        let mut taken = self.frame.clone();
        taken.stack[depth - 1] = self.constant(TRUE);
        let known = self.known.clone();
        let on = self.graph.block(self.at);
        let from = self.current.expect("a step from a block");
        self.graph.at_mut(on).predecessors.push(from);
        let then_to = self.block_at(target);
        self.edge(target, taken);
        self.end(End::Branch {
            condition: done,
            then_to,
            else_to: on,
        });
        self.current = Some(on);
        self.known = known;
        let value = if set || kind == IterKind::Key {
            key
        } else {
            self.add(Op::TableValue, vec![iterator], Repr::Tagged, Type::Any)
        };
        let item = match pair {
            Some(shape) => {
                let pair = self.new_array_of(shape, &[key, value]);
                if self.opened_next() {
                    self.private_lists.insert(pair, vec![key, value]);
                }
                pair
            }
            None => value,
        };
        self.push(item);
        let fallthrough = self.frame.clone();
        let to = self.block_at(self.at + 1);
        self.edge(self.at + 1, fallthrough);
        self.end(End::Goto(to));
        Some(())
    }

    /// Whether the next instruction opens what this one leaves on top.
    fn opened_next(&self) -> bool {
        // Past a `for…of` step's own continuation, whose work the step has done.
        let paired = matches!(self.code.instrs[self.at as usize], Instr::IteratorNext(target) if self.paired_step(target));
        let rest = self
            .code
            .instrs
            .get(self.at as usize + 1 + usize::from(paired)..)
            .unwrap_or_default();
        rest.iter()
            .find(|instr| !matches!(instr, Instr::ClearLocal(_) | Instr::ClearLocals { .. }))
            .is_some_and(|instr| matches!(instr, Instr::GetIterator(_)))
    }

    /// A destructuring step over an array only its iterator holds, at a known index.
    ///
    /// The array and its iterator are then never made (`rockjumper_jit::opt::escape`).
    fn list_step(
        &mut self,
        target: Pc,
        iterator: NodeId,
        values: &[NodeId],
        index: i32,
        push: bool,
    ) {
        let depth = self.frame.stack.len();
        let shape = self.engine.realm.array_iterator_shape.raw();
        let capacity = self.capacity(shape);
        let key = self.held(iterator);
        let element = usize::try_from(index)
            .ok()
            .and_then(|at| values.get(at))
            .copied();
        let mut done = self.frame.clone();
        done.stack[depth - 1] = self.constant(TRUE);
        if element.is_some() {
            let on = self.constant(Value::int(index + 1).bits());
            let on = self.fitted(self.slot_owner(shape, 1), on);
            self.guarded(
                Op::StoreField { slot: 1, capacity },
                vec![iterator, on],
                Repr::None,
                Type::Never,
            );
            self.known.fields.insert((key, 1), on);
        } else {
            let undefined = self.constant(UNDEFINED);
            let undefined = self.fitted(self.slot_owner(shape, 0), undefined);
            self.guarded(
                Op::StoreField { slot: 0, capacity },
                vec![iterator, undefined],
                Repr::None,
                Type::Never,
            );
            self.known.fields.clear();
        }
        if push {
            let pushed = match element {
                Some(element) => element,
                None => self.constant(UNDEFINED),
            };
            self.push(pushed);
        }
        let ended = self.add(
            Op::Int32Constant(i32::from(element.is_none())),
            Vec::new(),
            Repr::Bool,
            Type::Bool,
        );
        let frame = self.frame.clone();
        let (then_to, else_to) = (self.block_at(target), self.block_at(self.at + 1));
        self.edge(target, done);
        self.edge(self.at + 1, frame);
        self.end(End::Branch {
            condition: ended,
            then_to,
            else_to,
        });
    }

    /// `yield*`'s step as `g.next(v)` in the code, for a sync generator ([`Op::GeneratorNext`]).
    ///
    /// `None` leaves the step to the engine.
    fn delegate_next(
        &mut self,
        mode: NodeId,
        sent: NodeId,
        next: NodeId,
        iterator: NodeId,
    ) -> Option<NodeId> {
        let generator = self.fb.saw(self.at, Code::SAW_GENERATOR_STEP)
            && !self.fb.saw(self.at, Code::SAW_OTHER_STEP)
            && !self.code.flags.contains(crate::bytecode::CodeFlags::ASYNC)
            && !self.effected
            && !self.failed(Failed::SHAPE)
            && self.engine.realm.generator_next.is_some()
            && self.delegate_shape().is_some();
        if !generator {
            return None;
        }
        let zero = self.constant(Value::int(0).bits());
        let resumed = self.add(
            Op::StrictEqual { content: false },
            vec![mode, zero],
            Repr::Bool,
            Type::Bool,
        );
        self.guarded(Op::CheckTrue, vec![resumed], Repr::None, Type::Never);
        let intrinsic = self.constant(Value::object(self.engine.realm.generator_next.raw()).bits());
        let same = self.add(
            Op::StrictEqual { content: false },
            vec![next, intrinsic],
            Repr::Bool,
            Type::Bool,
        );
        self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
        let (realm, shape) = (self.engine.realm_index, self.delegate_shape()?);
        let capacity = self.capacity(shape).slots();
        Some(self.effect(
            Op::GeneratorNext {
                realm,
                shape,
                capacity,
            },
            vec![next, iterator, sent],
            Repr::Tagged,
            Type::Object,
        ))
    }

    /// The layout of the `{value, done}` a generator step makes in the code.
    fn delegate_shape(&self) -> Option<u32> {
        let shape = self.engine.realm.iter_result_shape;
        let fits = shape.is_some()
            && self.engine.shapes.get(shape).slot_count
                <= u32::from(self.engine.shapes.get(shape).capacity.slots());
        (fits
            && !self.code.flags.contains(crate::bytecode::CodeFlags::ASYNC)
            && !self.failed(Failed::SHAPE))
        .then(|| shape.raw())
    }

    /// `yield*`'s look into its inner result, as slots of a known layout.
    fn delegate_result(&mut self, target: Pc, shape: u32) {
        let result = self.pop();
        self.guard_shape(result, shape);
        let done = self.load_slot(Some(result), 0, 1);
        let done = self.truthy(done);
        let value = self.load_slot(Some(result), 0, 0);
        let mut taken = self.frame.clone();
        taken.stack.push(value);
        self.push(result);
        let fallthrough = self.frame.clone();
        let then_to = self.block_at(target);
        let else_to = self.block_at(self.at + 1);
        self.edge(target, taken);
        self.edge(self.at + 1, fallthrough);
        self.end(End::Branch {
            condition: done,
            then_to,
            else_to,
        });
    }

    /// A `for await…of` step, the value on, or the jump out with the finished flag set.
    fn iterator_step(&mut self, target: Pc) {
        // A `for…of`'s continuation whose step pushed the element, it falls through with it.
        if self.stepped.contains(&self.at) {
            return;
        }
        let result = self.pop();
        let depth = self.frame.stack.len();
        // A result of known layout has its fields read where written.
        if let Some((done, value)) = self.result_fields(result) {
            let truth = self.add(Op::Truthy, vec![done], Repr::Bool, Type::Bool);
            let mut taken = self.frame.clone();
            taken.stack[depth - 1] = self.constant(TRUE);
            self.push(value);
            let fallthrough = self.frame.clone();
            let then_to = self.block_at(target);
            let else_to = self.block_at(self.at + 1);
            self.edge(target, taken);
            self.edge(self.at + 1, fallthrough);
            self.end(End::Branch {
                condition: truth,
                then_to,
                else_to,
            });
            return;
        }
        let unfinished = self.frame.stack[depth - 1];
        self.frame.stack[depth - 1] = self.constant(TRUE);
        let step = self.effect(
            Op::Runtime(RuntimeCall::IteratorStep),
            vec![result],
            Repr::Tagged,
            Type::Any,
        );
        self.frame.stack[depth - 1] = unfinished;
        let done_bits = self.constant(rockjumper_jit::abi::DONE);
        let done = self.add(
            Op::StrictEqual { content: false },
            vec![step, done_bits],
            Repr::Bool,
            Type::Bool,
        );
        let mut taken = self.frame.clone();
        taken.stack[depth - 1] = self.constant(TRUE);
        self.push(step);
        let fallthrough = self.frame.clone();
        let then_to = self.block_at(target);
        let else_to = self.block_at(self.at + 1);
        self.edge(target, taken);
        self.edge(self.at + 1, fallthrough);
        self.end(End::Branch {
            condition: done,
            then_to,
            else_to,
        });
    }

    /// A `for…of` step over an array in the code.
    ///
    /// The iterator's slots read, the element read and the index written. A hole or any other
    /// iterator is the interpreter's. With `push` false the element is only checked to be there.
    fn array_step(&mut self, target: Pc, iterator: NodeId, next: NodeId, push: bool) {
        use crate::builtins::array::KIND_VALUE;
        let depth = self.frame.stack.len();
        let intrinsic =
            self.constant(Value::object(self.engine.realm.array_iterator_next.raw()).bits());
        let same = self.add(
            Op::StrictEqual { content: false },
            vec![next, intrinsic],
            Repr::Bool,
            Type::Bool,
        );
        self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
        self.guard_shape(iterator, self.engine.realm.array_iterator_shape.raw());
        let array = self.load_slot(Some(iterator), 0, 0);
        let kind = self.load_slot(Some(iterator), 0, 2);
        let values = self.constant(Value::int(KIND_VALUE).bits());
        let is_values = self.add(
            Op::StrictEqual { content: false },
            vec![kind, values],
            Repr::Bool,
            Type::Bool,
        );
        self.guarded(Op::CheckTrue, vec![is_values], Repr::None, Type::Never);
        let raw_index = self.load_slot(Some(iterator), 0, 1);
        if let Some(values) = self.private_lists.get(&array).cloned()
            && let Op::Constant(bits) = self.graph.node(raw_index).op
            && let Some(at) = Value::from_bits(bits).as_int()
        {
            return self.list_step(target, iterator, &values, at, push);
        }
        let index = self.to_int32(raw_index);
        // An iterator already run out holds `undefined` where its array was.
        let undefined = self.constant(UNDEFINED);
        let finished = self.add(
            Op::StrictEqual { content: false },
            vec![array, undefined],
            Repr::Bool,
            Type::Bool,
        );
        let mut done = self.frame.clone();
        done.stack[depth - 1] = self.constant(TRUE);
        let (live, _) = self.split(finished, target, &done);
        self.current = Some(live);
        // The array and its length, whatever it has become since the loop began.
        let length = self.guarded(Op::ArrayLength, vec![array], Repr::Int32, Type::Int32);
        let inside = self.add(
            Op::Int32LessThan,
            vec![index, length],
            Repr::Bool,
            Type::Bool,
        );
        let (then_to, else_to) = (self.graph.block(self.at), self.graph.block(self.at));
        let from = self.current.expect("the step's block");
        self.graph.at_mut(then_to).predecessors.push(from);
        self.graph.at_mut(else_to).predecessors.push(from);
        let known = self.known.clone();
        self.end(End::Branch {
            condition: inside,
            then_to,
            else_to,
        });
        // Run out, the array let go of, as the built-in does, and the loop left.
        self.current = Some(else_to);
        self.known = known.clone();
        let capacity = self.capacity(self.engine.realm.array_iterator_shape.raw());
        let undefined = self.fitted(
            self.slot_owner(self.engine.realm.array_iterator_shape.raw(), 0),
            undefined,
        );
        self.guarded(
            Op::StoreField { slot: 0, capacity },
            vec![iterator, undefined],
            Repr::None,
            Type::Never,
        );
        self.known.fields.clear();
        self.edge(target, done.clone());
        let exit = self.block_at(target);
        self.end(End::Goto(exit));
        // An element of the dense run, and the index on.
        self.current = Some(then_to);
        self.known = known;
        // The element as the classes the step has met say it is ([`Builder::dense_element`]), an
        // int32 of a smi run, never the hole of a packed one.
        let element = self.dense_element(array, index);
        let one = self.add(Op::Int32Constant(1), Vec::new(), Repr::Int32, Type::Int32);
        // Never past the integers, the index is below a length that is one.
        let on = self.guarded(Op::Int32Add, vec![index, one], Repr::Int32, Type::Int32);
        let on = self.tag_int32(on);
        let on = self.fitted(
            self.slot_owner(self.engine.realm.array_iterator_shape.raw(), 1),
            on,
        );
        self.guarded(
            Op::StoreField { slot: 1, capacity },
            vec![iterator, on],
            Repr::None,
            Type::Never,
        );
        let key = self.held(iterator);
        self.known.fields.insert((key, 1), on);
        if push {
            self.push(element);
        }
        let frame = self.frame.clone();
        let carry_on = self.block_at(self.at + 1);
        self.edge(self.at + 1, frame);
        self.end(End::Goto(carry_on));
    }

    /// The two calls a transpiler's `for…of` helper makes of an array, made in place.
    ///
    /// Each is a branch on the callee, the call as it was otherwise. Answers whether it split.
    fn split_array_iteration(&mut self) -> bool {
        let at = self.frame.stack.len() - 2;
        let (callee, receiver) = (self.frame.stack[at], self.frame.stack[at + 1]);
        let (values, next) = (
            self.engine.realm.array_values,
            self.engine.realm.array_iterator_next,
        );
        if self.effected || self.failed(Failed::SHAPE) || values.is_none() || next.is_none() {
            return false;
        }
        let callees = self.fb.callees_at(self.at);
        let bound_next = |builder: &Self, function: u32| {
            use crate::function::FunctionKind;
            let Some(&crate::heap::object::ObjectData::Function { state, .. }) = builder
                .engine
                .objects
                .try_get(crate::heap::object::ObjectId::from_raw(function))
                .map(super::super::heap::object::Object::data)
            else {
                return false;
            };
            matches!(&builder.engine.functions.get(state).kind, FunctionKind::Bound { target, args, .. } if *target == next && args.is_empty())
        };
        let (condition, this) = if self.unwrapped
            && callees.contains(&values.raw())
            && self.array_iterator_layout().is_some()
        {
            let expected = self.constant(Value::object(values.raw()).bits());
            (
                self.add(Op::SameBits, vec![callee, expected], Repr::Bool, Type::Bool),
                None,
            )
        } else if !self.unwrapped
            && self.array_next_fits()
            && (self.fb.saw(self.at, Code::SAW_BOUND_NEXT)
                || callees.iter().any(|&function| bound_next(self, function)))
        {
            let this = self.add(
                Op::BoundThis { target: next.raw() },
                vec![callee],
                Repr::Tagged,
                Type::Any,
            );
            let empty = self.constant(EMPTY_BITS);
            let other = self.add(Op::SameBits, vec![this, empty], Repr::Bool, Type::Bool);
            (
                self.add(Op::BoolNot, vec![other], Repr::Bool, Type::Bool),
                Some(this),
            )
        } else {
            return false;
        };
        let (frame, effected) = (self.frame.clone(), self.effected);
        let answer = self.either(
            condition,
            Type::Any,
            |builder| {
                if let Some(this) = this {
                    builder.array_next_call(this)
                } else {
                    builder.guard_object(receiver);
                    builder.new_array_iterator(receiver)
                }
            },
            |builder| {
                builder.frame.clone_from(&frame);
                builder.effected = effected;
                let inputs: Vec<NodeId> = builder.frame.stack.drain(at..).collect();
                builder.call_left(inputs, 0, None)
            },
        );
        self.frame = frame;
        self.frame.stack.truncate(at);
        self.push(answer);
        // What a call leaves known, the other way having been one.
        let strings = std::mem::take(&mut self.known.strings);
        let objects = std::mem::take(&mut self.known.objects);
        let identities = std::mem::take(&mut self.known.identities);
        let (ints, floats) = (
            std::mem::take(&mut self.known.ints),
            std::mem::take(&mut self.known.floats),
        );
        let walks = std::mem::take(&mut self.known.walks);
        self.known = Known {
            strings,
            objects,
            identities,
            ints,
            floats,
            walks,
            ..Known::default()
        };
        self.effected = true;
        true
    }

    /// Whether a step of an array iterator may be made in the code here.
    fn array_next_fits(&self) -> bool {
        let result = self.engine.realm.iter_result_shape;
        !self.effected
            && self.array_iterator_layout().is_some()
            && result.is_some()
            && self.engine.shapes.get(result).slot_count
                <= u32::from(self.engine.shapes.get(result).capacity.slots())
            && ![Failed::SHAPE, Failed::HOLE, Failed::BOUNDS, Failed::INT32]
                .into_iter()
                .any(|lost| self.failed(lost))
    }

    /// A call of the realm's array iterator `next` in the code, answering `{ value, done }`.
    ///
    /// Every check comes before the iterator is written ([`Builder::array_next_fits`]).
    fn array_next_call(&mut self, iterator: NodeId) -> NodeId {
        use crate::builtins::array::KIND_VALUE;
        let (layout, result) = (
            self.engine.realm.array_iterator_shape,
            self.engine.realm.iter_result_shape,
        );
        let made = self.engine.shapes.get(result).capacity;
        let (layout, result) = (layout.raw(), result.raw());
        self.guard_shape(iterator, layout);
        let array = self.load_slot(Some(iterator), 0, 0);
        let kind = self.load_slot(Some(iterator), 0, 2);
        let values = self.constant(Value::int(KIND_VALUE).bits());
        let is_values = self.add(
            Op::StrictEqual { content: false },
            vec![kind, values],
            Repr::Bool,
            Type::Bool,
        );
        self.guarded(Op::CheckTrue, vec![is_values], Repr::None, Type::Never);
        let raw_index = self.load_slot(Some(iterator), 0, 1);
        let index = self.to_int32(raw_index);
        // One run out already is the engine's, the loop that ran it out has stopped asking.
        let undefined = self.constant(UNDEFINED);
        let finished = self.add(
            Op::StrictEqual { content: false },
            vec![array, undefined],
            Repr::Bool,
            Type::Bool,
        );
        let live = self.add(Op::BoolNot, vec![finished], Repr::Bool, Type::Bool);
        self.guarded(Op::CheckTrue, vec![live], Repr::None, Type::Never);
        let length = self.guarded(Op::ArrayLength, vec![array], Repr::Int32, Type::Int32);
        let inside = self.add(
            Op::Int32LessThan,
            vec![index, length],
            Repr::Bool,
            Type::Bool,
        );
        let capacity = self.capacity(layout);
        let answer = |builder: &mut Self, value: NodeId, done: u64| {
            let value = builder.fitted(builder.slot_owner(result, 0), value);
            let done = builder.constant(done);
            let done = builder.fitted(builder.slot_owner(result, 1), done);
            (value, done)
        };
        let make = |builder: &mut Self, (value, done): (NodeId, NodeId)| {
            let object = builder.add(
                Op::NewObject {
                    shape: result,
                    capacity: made,
                    uninitialized: false,
                    data: 0,
                },
                Vec::new(),
                Repr::Tagged,
                Type::Object,
            );
            for (slot, value) in [(0, value), (1, done)] {
                builder.add(
                    Op::StoreField {
                        slot,
                        capacity: made,
                    },
                    vec![object, value],
                    Repr::None,
                    Type::Never,
                );
            }
            object
        };
        let answer = self.either(
            inside,
            Type::Object,
            |builder| {
                builder.guard_kind(array, kind::ANY_CLASS);
                let (run, filled) = builder.run_of(array);
                builder.check_bounds(index, filled);
                let element = builder.add(
                    Op::LoadElement {
                        doubles: builder.graph.raw_doubles,
                    },
                    vec![run, index],
                    Repr::Tagged,
                    Type::Any,
                );
                builder.guarded(Op::CheckNotHole, vec![element], Repr::None, Type::Never);
                let one = builder.add(Op::Int32Constant(1), Vec::new(), Repr::Int32, Type::Int32);
                // Never past the integers, the index is below a length that is one.
                let on = builder.guarded(Op::Int32Add, vec![index, one], Repr::Int32, Type::Int32);
                let on = builder.tag_int32(on);
                let on = builder.fitted(builder.slot_owner(layout, 1), on);
                let fields = answer(builder, element, FALSE);
                builder.add(
                    Op::StoreField { slot: 1, capacity },
                    vec![iterator, on],
                    Repr::None,
                    Type::Never,
                );
                make(builder, fields)
            },
            |builder| {
                let gone = builder.fitted(builder.slot_owner(layout, 0), undefined);
                let fields = answer(builder, undefined, TRUE);
                builder.add(
                    Op::StoreField { slot: 0, capacity },
                    vec![iterator, gone],
                    Repr::None,
                    Type::Never,
                );
                make(builder, fields)
            },
        );
        // The iterator was written on both ways, and what the builder knew of its fields is gone.
        self.known.fields.clear();
        self.effected = true;
        answer
    }

    /// A `for…of` opening a plain array in place, as `Array.prototype.values` makes it.
    ///
    /// `None` where the site opened anything else or the pieces are not there to check.
    fn array_open(&mut self, iterable: NodeId) -> Option<(NodeId, NodeId)> {
        if !self.fb.saw(self.at, Code::SAW_ARRAY_STEP) || self.fb.saw(self.at, Code::SAW_OTHER_STEP)
        {
            return None;
        }
        let iterator = self.array_iterator_of(iterable)?;
        let next = self.constant(Value::object(self.engine.realm.array_iterator_next.raw()).bits());
        Some((iterator, next))
    }

    /// The iterator over a plain array, made behind [`Builder::guard_array_iteration`].
    fn array_iterator_of(&mut self, iterable: NodeId) -> Option<NodeId> {
        if self.effected || self.failed(Failed::SHAPE) || self.array_iterator_layout().is_none() {
            return None;
        }
        self.guard_array_iteration(iterable)?;
        Some(self.new_array_iterator(iterable))
    }

    /// The layout `make_array_iterator` gives and its record's size, where every slot is in it.
    fn array_iterator_layout(
        &self,
    ) -> Option<(
        crate::heap::shape::ShapeId,
        rockjumper_jit::layout::Capacity,
    )> {
        let (next, layout) = (
            self.engine.realm.array_iterator_next,
            self.engine.realm.array_iterator_shape,
        );
        if next.is_none() || layout.is_none() {
            return None;
        }
        let held = self.engine.shapes.get(layout);
        (held.slot_count <= u32::from(held.capacity.slots())).then_some((layout, held.capacity))
    }

    /// An array iterator over `iterable` made, as `make_array_iterator` makes one.
    fn new_array_iterator(&mut self, iterable: NodeId) -> NodeId {
        use crate::builtins::array::KIND_VALUE;
        let (layout, capacity) = self
            .array_iterator_layout()
            .expect("the iterator's layout, asked for first");
        let iterator = self.add(
            Op::NewObject {
                shape: layout.raw(),
                capacity,
                uninitialized: false,
                data: 0,
            },
            Vec::new(),
            Repr::Tagged,
            Type::Object,
        );
        let (index, kind) = (
            self.constant(Value::int(0).bits()),
            self.constant(Value::int(KIND_VALUE).bits()),
        );
        for (slot, value) in [(0, iterable), (1, index), (2, kind)] {
            let value = self.fitted(self.slot_owner(layout.raw(), slot), value);
            self.add(
                Op::StoreField { slot, capacity },
                vec![iterator, value],
                Repr::None,
                Type::Never,
            );
            let key = self.held(iterator);
            self.known.fields.insert((key, slot), value);
        }
        let key = self.held(iterator);
        self.known.exact(key, layout.raw());
        self.known.objects.insert(key);
        self.effected = true;
        iterator
    }

    /// The realm's own iteration of a plain array, checked.
    ///
    /// `None`, with nothing added, where the pieces are not there to check.
    fn guard_array_iteration(&mut self, iterable: NodeId) -> Option<()> {
        let plain = self
            .engine
            .shapes
            .array_root_of(self.engine.realm.array_prototype)?;
        self.array_iteration_untouched()?;
        self.guard_shape(iterable, plain.raw());
        Some(())
    }

    /// The realm's own array iteration checked, for a forwarded rest parameter.
    fn array_iteration_untouched(&mut self) -> Option<()> {
        let realm = &self.engine.realm;
        let (values, next) = (realm.array_values, realm.array_iterator_next);
        let (array_prototype, iterator_prototype) =
            (realm.array_prototype, realm.array_iterator_prototype);
        if values.is_none() || next.is_none() || iterator_prototype.is_none() {
            return None;
        }
        let plain = self.engine.shapes.array_root_of(array_prototype)?;
        let data_slot = |engine: super::view::View<'_>,
                         holder: crate::heap::object::ObjectId,
                         key: PropertyKey| {
            let location = engine
                .shapes
                .lookup(engine.objects.get(holder).shape, key)?;
            (!location.attributes.is_accessor()).then_some(location.slot)
        };
        let iterator_key =
            PropertyKey::Symbol(self.engine.realm.symbol(crate::realm::WellKnown::Iterator));
        let values_slot = data_slot(self.engine, array_prototype, iterator_key)?;
        let next_slot = data_slot(self.engine, iterator_prototype, self.engine.realm.keys.next)?;
        self.guard_chains(&[plain.raw()]);
        self.guard_prototypes(iterator_prototype);
        for (holder, slot, wanted) in [
            (array_prototype, values_slot, values),
            (iterator_prototype, next_slot, next),
        ] {
            let held = self.load_slot(None, holder.raw(), slot);
            let wanted = self.constant(Value::object(wanted.raw()).bits());
            let same = self.add(
                Op::StrictEqual { content: false },
                vec![held, wanted],
                Repr::Bool,
                Type::Bool,
            );
            self.guarded(Op::CheckTrue, vec![same], Repr::None, Type::Never);
        }
        Some(())
    }

    /// A `for…of` opening what its lines learned.
    ///
    /// A realm-made `@@iterator` is opened in place, anything else is the engine's.
    fn open_by_lines(&mut self, iterable: NodeId, line: u32) -> Option<(NodeId, NodeId)> {
        if self.effected || self.failed(Failed::SHAPE) {
            return None;
        }
        // One place for the method under every layout the line learned, a prototype's slot holding
        // one of the realm's own openings, where a constant can stand for it.
        let cases = self.field_cases(line)?;
        let first = cases[0];
        if first.holder == FieldCase::OWN
            || first.holder == FieldCase::ABSENT
            || cases
                .iter()
                .any(|case| (case.holder, case.slot) != (first.holder, first.slot))
        {
            return None;
        }
        let holder = crate::heap::object::ObjectId::from_raw(first.holder);
        let held = self.engine.objects.try_get(holder)?;
        let method = self.engine.slot(held, first.slot);
        if !held.watched() || !method.is_object() {
            return None;
        }
        let realm = &self.engine.realm;
        let (iterator_self, map_entries, set_values, array_values) = (
            realm.iterator_self,
            realm.map_entries,
            realm.set_values,
            realm.array_values,
        );
        // `%AsyncIteratorPrototype%[@@asyncIterator]` answers its receiver as well, what a
        // `for await` opens an async generator with.
        let async_self = realm.async_iterator_self;
        let is = |intrinsic: crate::heap::object::ObjectId| {
            intrinsic.is_some() && method.as_handle() == intrinsic.raw()
        };
        if !(is(iterator_self)
            || is(async_self)
            || is(map_entries)
            || is(set_values)
            || is(array_values) && self.array_iterator_layout().is_some())
        {
            return None;
        }
        let read = self.fb.line(line as usize);
        let method = self.get_prop_value(iterable, line, read);
        let Op::Constant(bits) = self.graph.node(method).op else {
            return None;
        };
        let method = Value::from_bits(bits);
        // An array's, its `next` checked as the plain layout's is and a constant, which leaves the
        // iterator nothing escape analysis cannot take apart.
        if method.as_handle() == array_values.raw() {
            self.array_iteration_untouched()?;
            let iterator = self.new_array_iterator(iterable);
            let next =
                self.constant(Value::object(self.engine.realm.array_iterator_next.raw()).bits());
            return Some((iterator, next));
        }
        let iterator = if method.as_handle() == iterator_self.raw()
            || method.as_handle() == async_self.raw()
        {
            iterable
        } else {
            let set = method.as_handle() == set_values.raw();
            let layout = self.iterator_layout(set)?;
            self.table_iterator(
                iterable,
                set,
                if set {
                    IterKind::Value
                } else {
                    IterKind::Entry
                },
                layout,
            )
        };
        let read = self.fb.line(line as usize + 1);
        let next = self.get_prop_value(iterator, line + 1, read);
        Some((iterator, next))
    }

    /// A `for…of` opening an iterable whose `[Symbol.iterator]()` is bytecode, called directly.
    fn open_own(&mut self, iterable: NodeId, line: u32) -> Option<(NodeId, NodeId)> {
        if self.effected || self.failed(Failed::SHAPE) {
            return None;
        }
        let cases = self.field_cases(line)?;
        let first = cases[0];
        if first.holder == FieldCase::OWN
            || first.holder == FieldCase::ABSENT
            || cases
                .iter()
                .any(|case| (case.holder, case.slot) != (first.holder, first.slot))
        {
            return None;
        }
        let held = self
            .engine
            .objects
            .try_get(crate::heap::object::ObjectId::from_raw(first.holder))?;
        let method = self.engine.slot(held, first.slot);
        if !held.watched() || !method.is_object() {
            return None;
        }
        self.plain_body(method.as_handle())?;
        let read = self.fb.line(line as usize);
        let method = self.get_prop_value(iterable, line, read);
        let Op::Constant(_) = self.graph.node(method).op else {
            return None;
        };
        let iterator = self.effect(
            Op::Invoke { argc: 0 },
            vec![method, iterable],
            Repr::Tagged,
            Type::Any,
        );
        let next = self.effect(
            Op::Runtime(RuntimeCall::IteratorOpened),
            vec![iterator],
            Repr::Tagged,
            Type::Any,
        );
        Some((iterator, next))
    }

    /// A collection's iterator made in place.
    fn table_iterator(
        &mut self,
        collection: NodeId,
        set: bool,
        kind: IterKind,
        layout: u32,
    ) -> NodeId {
        use rockjumper_jit::layout as contract;
        let table = if set {
            contract::TABLE_SET
        } else {
            contract::TABLE_MAP
        };
        let capacity = crate::heap::object::capacity::ORDINARY;
        self.guarded(
            Op::CheckCollection { kind: table },
            vec![collection],
            Repr::None,
            Type::Never,
        );
        let state = kind.bits() | if set { contract::ITERATOR_OF_SET } else { 0 };
        let data = u64::from(contract::DATA_TABLE_ITERATOR) | u64::from(state) << 32;
        let made = self.from_window(
            Op::NewObject {
                shape: layout,
                capacity,
                uninitialized: false,
                data,
            },
            Vec::new(),
        );
        self.add(
            Op::WalkTable,
            vec![made, collection],
            Repr::None,
            Type::Never,
        );
        let key = self.held(made);
        self.known.exact(key, layout);
        self.known.objects.insert(key);
        made
    }

    /// The layout of the realm's map or set iterators, where it has made one.
    fn iterator_layout(&self, set: bool) -> Option<u32> {
        let realm = &self.engine.realm;
        let prototype = if set {
            realm.set_iterator_prototype
        } else {
            realm.map_iterator_prototype
        };
        self.engine
            .shapes
            .root_of(prototype, crate::heap::object::capacity::ORDINARY)
            .map(crate::heap::arena::Id::raw)
    }

    /// A branch out of the instruction to `target` where `condition` holds.
    fn split(&mut self, condition: NodeId, target: Pc, frame: &Frame) -> (BlockId, BlockId) {
        let from = self.current.expect("a branch from a block");
        let otherwise = self.graph.block(self.at);
        self.graph.at_mut(otherwise).predecessors.push(from);
        let known = self.known.clone();
        self.edge(target, frame.clone());
        let then_to = self.block_at(target);
        self.end(End::Branch {
            condition,
            then_to,
            else_to: otherwise,
        });
        self.known = known;
        (otherwise, from)
    }

    /// What a resume asked for, `throw` thrown, `return` to `on_return`, else on.
    fn resume_check(&mut self, on_return: Pc) {
        let sent = *self
            .frame
            .stack
            .last()
            .expect("a resume pushes what it sends");
        let mode = self.effect(
            Op::Runtime(RuntimeCall::ResumeCheck),
            vec![sent],
            Repr::Tagged,
            Type::Bool,
        );
        if on_return == Pc::MAX {
            return;
        }
        let returning = self.constant(TRUE);
        let taken = self.add(
            Op::StrictEqual { content: false },
            vec![mode, returning],
            Repr::Bool,
            Type::Bool,
        );
        let frame = self.frame.clone();
        let then_to = self.block_at(on_return);
        let else_to = self.block_at(self.at + 1);
        self.edge(on_return, frame.clone());
        self.edge(self.at + 1, frame);
        self.end(End::Branch {
            condition: taken,
            then_to,
            else_to,
        });
    }

    /// One step of a `for…in`, the name and position, or the jump out.
    ///
    /// Where the engine's witness holds it is a load ([`Op::ForInHolds`]).
    fn for_in_next(&mut self, target: Pc) {
        let depth = self.frame.stack.len();
        let (subject, names, position) = (
            self.frame.stack[depth - 3],
            self.frame.stack[depth - 2],
            self.frame.stack[depth - 1],
        );
        let (frame, known, effected) = (self.frame.clone(), self.known.clone(), self.effected);
        let index = self.to_int32(position);
        let holds = self.add(Op::ForInHolds, vec![names, subject], Repr::Bool, Type::Bool);
        let (within, asks) = (self.graph.block(self.at), self.graph.block(self.at));
        let from = self.current.expect("a step from a block");
        self.graph.at_mut(within).predecessors.push(from);
        self.graph.at_mut(asks).predecessors.push(from);
        self.end(End::Branch {
            condition: holds,
            then_to: within,
            else_to: asks,
        });
        // The names are a run this walk's start made and nothing else can reach, dense and as long
        // as its length.
        self.current = Some(within);
        self.known = known.clone();
        let run = self.add(Op::LoadElements, vec![names], Repr::Address, Type::Any);
        let length = self.add(Op::LoadLength, vec![run], Repr::Int32, Type::Int32);
        let inside = self.add(
            Op::Int32LessThan,
            vec![index, length],
            Repr::Bool,
            Type::Bool,
        );
        let (loads, ends) = (self.graph.block(self.at), self.graph.block(self.at));
        let from = self.current.expect("the witness's block");
        self.graph.at_mut(loads).predecessors.push(from);
        self.graph.at_mut(ends).predecessors.push(from);
        self.end(End::Branch {
            condition: inside,
            then_to: loads,
            else_to: ends,
        });
        // Past the last name, the walk is over, with the position where it stands.
        self.current = Some(ends);
        self.known = known.clone();
        let out = self.block_at(target);
        self.edge(target, frame.clone());
        self.end(End::Goto(out));
        self.current = Some(loads);
        self.known = known.clone();
        // The engine's list of names, strings and never a double run.
        let name = self.add(
            Op::LoadElement { doubles: false },
            vec![run, index],
            Repr::Tagged,
            Type::String,
        );
        let one = self.add(Op::Int32Constant(1), Vec::new(), Repr::Int32, Type::Int32);
        // Below the length, so past it by one at most, no overflow to leave for.
        let next = self.add(
            Op::Int32AddWrapped,
            vec![index, one],
            Repr::Int32,
            Type::Int32,
        );
        let next = self.tag_int32(next);
        self.frame.stack[depth - 1] = next;
        self.push(name);
        let on = self.frame.clone();
        let to = self.block_at(self.at + 1);
        self.edge(self.at + 1, on);
        self.end(End::Goto(to));
        // The step that asks, from where the instruction began.
        self.current = Some(asks);
        self.frame = frame;
        self.known = known;
        self.effected = effected;
        let step = self.effect(
            Op::Runtime(RuntimeCall::ForInNext),
            vec![subject, names, position],
            Repr::Tagged,
            Type::Any,
        );
        let after = self.add(Op::NameReceiver, Vec::new(), Repr::Tagged, Type::Int32);
        self.frame.stack[depth - 1] = after;
        let done_bits = self.constant(rockjumper_jit::abi::DONE);
        let done = self.add(
            Op::StrictEqual { content: false },
            vec![step, done_bits],
            Repr::Bool,
            Type::Bool,
        );
        let taken = self.frame.clone();
        self.push(step);
        let fallthrough = self.frame.clone();
        let then_to = self.block_at(target);
        let else_to = self.block_at(self.at + 1);
        self.edge(target, taken);
        self.edge(self.at + 1, fallthrough);
        self.end(End::Branch {
            condition: done,
            then_to,
            else_to,
        });
    }

    /// A `switch` of numbers written out, an integer discriminant straight to its clause.
    ///
    /// A table where the range is small ([`Builder::switch_table`]), a binary search otherwise
    /// ([`Builder::switch_search`]).
    fn switch(&mut self, index: u32) {
        let table = &self.code.switches[index as usize];
        let default = table.default;
        let mut cases: Vec<(i32, Pc)> = if table.dense.is_empty() {
            table
                .sparse
                .iter()
                .filter(|&&(_, target)| target != Pc::MAX)
                .filter_map(|&(key, target)| {
                    let number = f64::from_bits(key);
                    let int = number as i32;
                    (f64::from(int) == number).then_some((int, target))
                })
                .collect()
        } else {
            (table.base..)
                .zip(table.dense.iter())
                .filter(|&(_, &target)| target != default)
                .map(|(value, &target)| (value, target))
                .collect()
        };
        cases.sort_unstable_by_key(|&(value, _)| value);
        let (Some(&(low, _)), Some(&(high, _))) = (cases.first(), cases.last()) else {
            return;
        };
        let Some(&discriminant) = self.frame.stack.last() else {
            return;
        };
        let from = self.current.expect("a switch in a block");
        let is_int = self.add(Op::IsInt32, vec![discriminant], Repr::Bool, Type::Bool);
        let frame = self.frame.clone();
        let dispatch = self.graph.block(self.at);
        self.graph.at_mut(dispatch).predecessors.push(from);
        let comparisons = self.block_at(self.at + 1);
        self.edge(self.at + 1, frame.clone());
        let known = self.known.clone();
        self.end(End::Branch {
            condition: is_int,
            then_to: dispatch,
            else_to: comparisons,
        });
        self.current = Some(dispatch);
        self.known = known;
        let value = self.add(
            Op::UntagToInt32,
            vec![discriminant],
            Repr::Int32,
            Type::Int32,
        );
        let width = i64::from(high) - i64::from(low) + 1;
        if width <= 8 * cases.len() as i64 + 64 && width <= 4096 {
            self.switch_table(value, low, width as usize, &cases, default, &frame);
        } else {
            self.switch_search(value, &cases, default, &frame);
        }
    }

    /// The jump through a table of `width` clauses from `base`, holes going to the default.
    fn switch_table(
        &mut self,
        value: NodeId,
        base: i32,
        width: usize,
        cases: &[(i32, Pc)],
        default: Pc,
        frame: &Frame,
    ) {
        let mut targets = vec![default; width];
        for &(held, target) in cases {
            targets[(i64::from(held) - i64::from(base)) as usize] = target;
        }
        let mut reached: Vec<Pc> = Vec::new();
        for &target in targets.iter().chain(std::iter::once(&default)) {
            if !reached.contains(&target) {
                reached.push(target);
                self.edge(target, frame.clone());
            }
        }
        let cases: Box<[BlockId]> = targets
            .iter()
            .map(|&target| self.block_at(target))
            .collect();
        let default = self.block_at(default);
        self.end(End::Switch {
            value,
            base,
            cases,
            default,
        });
    }

    /// A binary search of sorted integer cases, the last miss going to the default.
    fn switch_search(&mut self, value: NodeId, cases: &[(i32, Pc)], default: Pc, frame: &Frame) {
        /// At or below this many cases, one after another.
        const LINEAR: usize = 4;
        if cases.len() <= LINEAR {
            for &(held, target) in cases {
                let key = self.add(
                    Op::Int32Constant(held),
                    Vec::new(),
                    Repr::Int32,
                    Type::Int32,
                );
                let equal = self.add(Op::Int32Equal, vec![value, key], Repr::Bool, Type::Bool);
                let to = self.block_at(target);
                self.edge(target, frame.clone());
                let from = self.current.expect("a search in a block");
                let next = self.graph.block(self.at);
                self.graph.at_mut(next).predecessors.push(from);
                let known = self.known.clone();
                self.end(End::Branch {
                    condition: equal,
                    then_to: to,
                    else_to: next,
                });
                self.current = Some(next);
                self.known = known;
            }
            let to = self.block_at(default);
            self.edge(default, frame.clone());
            self.end(End::Goto(to));
            return;
        }
        let middle = cases.len() / 2;
        let key = self.add(
            Op::Int32Constant(cases[middle].0),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
        );
        let less = self.add(Op::Int32LessThan, vec![value, key], Repr::Bool, Type::Bool);
        let from = self.current.expect("a search in a block");
        let (below, above) = (self.graph.block(self.at), self.graph.block(self.at));
        self.graph.at_mut(below).predecessors.push(from);
        self.graph.at_mut(above).predecessors.push(from);
        let known = self.known.clone();
        self.end(End::Branch {
            condition: less,
            then_to: below,
            else_to: above,
        });
        self.current = Some(below);
        self.known = known.clone();
        self.switch_search(value, &cases[..middle], default, frame);
        self.current = Some(above);
        self.known = known;
        self.switch_search(value, &cases[middle..], default, frame);
    }

    fn branch(&mut self, test: Test, target: Pc) -> Result<(), Refusal> {
        let (condition, taken_keeps) = match test {
            Test::Truthy(when) => {
                let value = self.pop();
                let truthy = self.truthy(value);
                (
                    if when {
                        truthy
                    } else {
                        self.add(Op::BoolNot, vec![truthy], Repr::Bool, Type::Bool)
                    },
                    None,
                )
            }
            Test::Compare(op, when) => {
                let right = self.pop();
                let left = self.pop();
                let holds = self.compare(op, left, right);
                (
                    if when {
                        holds
                    } else {
                        self.add(Op::BoolNot, vec![holds], Repr::Bool, Type::Bool)
                    },
                    None,
                )
            }
            Test::KeepIfTruthy(when) => {
                let value = self.pop();
                let truthy = self.truthy(value);
                (
                    if when {
                        truthy
                    } else {
                        self.add(Op::BoolNot, vec![truthy], Repr::Bool, Type::Bool)
                    },
                    Some(value),
                )
            }
            // `a ?? b`, the jump, keeping `a`, is where it is not nullish.
            Test::KeepUnlessNullish => {
                let value = self.pop();
                let nullish = self.is_nullish(value);
                (
                    self.add(Op::BoolNot, vec![nullish], Repr::Bool, Type::Bool),
                    Some(value),
                )
            }
            // `a?.b`, the jump, popping `a`, is where it is nullish. The fall-through keeps it.
            Test::Nullish => {
                let value = *self.frame.stack.last().ok_or("`?.` with nothing to test")?;
                let nullish = self.is_nullish(value);
                self.pop();
                let mut kept = self.frame.clone();
                kept.stack.push(value);
                let next = self.at + 1;
                let (then_to, else_to) = (self.block_at(target), self.block_at(next));
                let taken = self.frame.clone();
                self.edge(target, taken);
                self.edge(next, kept);
                self.end(End::Branch {
                    condition: nullish,
                    then_to,
                    else_to,
                });
                return Ok(());
            }
        };
        let next = self.at + 1;
        let mut taken = self.frame.clone();
        if let Some(value) = taken_keeps {
            taken.stack.push(value);
        }
        let fallthrough = self.frame.clone();
        let from = self.current.expect("a branch in a block");
        let then_to = self.block_at(target);
        let else_to = self.block_at(next);
        if then_to != else_to {
            let [holds, fails] = self.decides(condition);
            self.decided
                .extend(holds.map(|decided| ((from, then_to), decided)));
            self.decided
                .extend(fails.map(|decided| ((from, else_to), decided)));
        }
        self.edge(target, taken);
        self.edge(next, fallthrough);
        self.end(End::Branch {
            condition,
            then_to,
            else_to,
        });
        Ok(())
    }
}

/// Whether a body only reads its `arguments`, its length and constant-index elements.
///
/// Where no parameter is mapped and nothing suspends, `var a = arguments` too, which `Some` names.
fn arguments_read_only(
    engine: super::view::View<'_>,
    code: &Code,
    shape: &Shape,
    fb: &dyn crate::bytecode::Feedback,
) -> Option<Option<u32>> {
    use crate::bytecode::CodeFlags;
    let length = engine.length_key();
    let micros_at = |at: usize| code.instrs.get(at).map(|&instr| decode(instr));
    let is_length = |site: u32| {
        fb.line(site as usize)
            .is_some_and(|line| line.key == length)
    };
    let resumes = !code
        .flags
        .intersects(CodeFlags::GENERATOR.union(CodeFlags::ASYNC));
    let unmade = code.mapped_params.is_empty() && resumes;
    // `Array.prototype.slice.call(arguments)` with `argc` arguments at `call`
    // ([`Builder::arguments_slice`]). A call that has met another function makes the object, or
    // each compile would hand the body back there ([`Builder::sliced_from`]).
    let (slice, call_of) = (engine.realm.array_slice, engine.realm.function_call);
    let sliced = |call: usize, argc: u32| {
        matches!(micros_at(call).as_deref(), Some(&[Micro::Call { argc: n }]) if n == argc)
            && u32::try_from(call).is_ok_and(|call| {
                fb.callees_at(call)
                    .iter()
                    .all(|&callee| callee == slice.raw() || callee == call_of.raw())
            })
    };
    // The local the object is put in, and where.
    let mut alias: Option<(u32, usize)> = None;
    for (at, &instr) in code.instrs.iter().enumerate() {
        let micros = decode(instr);
        for (n, &micro) in micros.iter().enumerate() {
            match micro {
                Micro::GetArguments => {
                    if n + 1 != micros.len() {
                        return None;
                    }
                    let next = micros_at(at + 1)?;
                    let element = || {
                        micros_at(at + 2).is_some_and(|then| matches!(then[..], [Micro::GetElem]))
                    };
                    // `arguments[arguments.length - k]`.
                    let from_end = || {
                        matches!(micros_at(at + 2).as_deref(), Some(&[Micro::GetProp { site }]) if is_length(site))
                            && matches!(micros_at(at + 3).as_deref(), Some(&[Micro::Int(k)]) if k > 0)
                            && matches!(
                                micros_at(at + 4).as_deref(),
                                Some(&[Micro::Binary(Binary::Sub)])
                            )
                            && matches!(micros_at(at + 5).as_deref(), Some(&[Micro::GetElem]))
                    };
                    let read = match next[..] {
                        [Micro::GetProp { site }] => is_length(site),
                        [Micro::Int(value)]
                            if usize::try_from(value)
                                .is_ok_and(|value| value >= code.mapped_params.len()) =>
                        {
                            element() || resumes && sliced(at + 2, 2)
                        }
                        [Micro::Call { argc: 1 }] => unmade && sliced(at + 1, 1),
                        [Micro::Local { checked: false, .. }] => element(),
                        [
                            Micro::Local { checked: false, .. },
                            Micro::Constant(_),
                            Micro::Binary(Binary::Add),
                        ] => element(),
                        [Micro::GetArguments] => unmade && from_end(),
                        [
                            Micro::SetLocal {
                                slot, keep: false, ..
                            },
                        ] if unmade && alias.is_none_or(|(held, _)| held == slot) => {
                            alias = Some((slot, at + 1));
                            true
                        }
                        _ => false,
                    };
                    if !read {
                        return None;
                    }
                }
                Micro::CallArguments | Micro::ReflectArguments | Micro::SetArguments => {
                    return None;
                }
                _ => {}
            }
        }
    }
    let Some((local, stored)) = alias else {
        return Some(None);
    };
    // Set in the entry block, which every read comes after and no loop is part of, so an entry at a
    // loop's header finds it set.
    if !shape
        .order
        .first()
        .is_some_and(|&(start, end)| start <= stored as Pc && (stored as Pc) < end)
    {
        return None;
    }
    // Every other mention of the local, cleared before it is set and read as `a.length` or `a[i]`
    // after.
    for (at, &instr) in code.instrs.iter().enumerate() {
        let micros = decode(instr);
        for (n, &micro) in micros.iter().enumerate() {
            let fine = match micro {
                Micro::Local { slot, checked } if slot == local => {
                    !checked
                        && at > stored
                        && match micros[n + 1..] {
                            [Micro::GetProp { site }, ..] => is_length(site),
                            [Micro::Local { checked: false, .. }, Micro::GetElem, ..] => true,
                            _ => false,
                        }
                }
                Micro::SetLocal { slot, .. } if slot == local => at == stored,
                Micro::ClearLocals { from, count } if (from..from + count).contains(&local) => {
                    at < stored
                }
                _ => true,
            };
            if !fine {
                return None;
            }
        }
    }
    Some(Some(local))
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn node(id: u32) -> NodeId {
        NodeId(id)
    }

    #[test]
    fn a_way_round_holds_a_header_s_assumption_only_knowing_as_much() {
        let (array, object) = (Held::Node(node(1)), Held::Node(node(2)));
        let mut assumed = Known::default();
        assumed.exact(object, 7);
        assumed.kinds.insert(array, kind::SMI_CLASS);
        assumed.runs.insert(array, (node(3), node(4)));
        assert!(assumed.within(&assumed.clone()));

        let mut more = assumed.clone();
        more.strings.insert(Held::Node(node(9)));
        more.kinds.insert(array, kind::SMI_CLASS);
        assert!(assumed.within(&more));

        let mut wider = assumed.clone();
        wider
            .kinds
            .insert(array, kind::SMI_CLASS | kind::NUMBER_CLASS);
        assert!(!assumed.within(&wider), "a kind the loop widened");

        let mut either = assumed.clone();
        either.one_of(object, smallvec::smallvec![7, 8]);
        assert!(
            !assumed.within(&either),
            "one of two layouts where the header knew one"
        );

        let mut moved = assumed.clone();
        moved.runs.insert(array, (node(5), node(6)));
        assert!(!assumed.within(&moved), "a run loaded again in the loop");

        let mut forgot = assumed.clone();
        forgot.shapes.clear();
        assert!(!assumed.within(&forgot));
    }

    /// The loops of the function `name` in `source`, with their blocks and written locals.
    fn loops_of(source: &str, name: &str) -> Vec<(Vec<Pc>, u32)> {
        use crate::heap::object::{ObjectData, ObjectId};
        let mut engine = Engine::new();
        engine.eval(source).expect("it runs");
        let function = engine.eval(name).expect("the function");
        let ObjectData::Function { code, .. } = *engine
            .objects
            .get(ObjectId::from_raw(function.as_handle()))
            .data()
        else {
            panic!("{name} is no function")
        };
        let shape = shape_of(engine.codes.get(code), None).expect("a body this compiler takes");
        shape
            .loops
            .values()
            .map(|held| {
                (
                    held.blocks.clone(),
                    held.written.iter().map(|word| word.count_ones()).sum(),
                )
            })
            .collect()
    }

    #[test]
    fn a_loop_writes_what_its_blocks_write() {
        let counted = loops_of(
            "function sum(a, n) { let s = 0; for (let i = 0; i < n; i++) s += a[i]; return s; } sum([1], 1);",
            "sum",
        );
        assert_eq!(
            counted
                .iter()
                .map(|(_, written)| *written)
                .collect::<Vec<_>>(),
            [2],
            "`s` and `i`, neither parameter"
        );

        let left = "function find(a, x) { let at = -1; for (let i = 0; i < a.length; i++) { if (a[i] > x) { at = i; break; } } return at; } find([1], 0);";
        assert_eq!(
            loops_of(left, "find")
                .iter()
                .map(|(_, written)| *written)
                .collect::<Vec<_>>(),
            [1],
            "`i` alone: `at` is written on the way out"
        );

        // By their headers, and a `for` loop's header is its test, after its body, the inner first.
        let nested = loops_of(
            "function both(n) { let t = 0; for (let i = 0; i < n; i++) { for (let j = 0; j < i; j++) t += j; } return t; } both(2);",
            "both",
        );
        let [(inner, inner_written), (outer, outer_written)] = &*nested else {
            panic!("two loops: {nested:?}")
        };
        assert!(
            inner.iter().all(|block| outer.contains(block)) && inner.len() < outer.len(),
            "the inner loop's blocks are the outer's: {nested:?}"
        );
        assert_eq!(
            (*outer_written, *inner_written),
            (3, 2),
            "`t`, `i` and `j` outside, `t` and `j` inside"
        );
    }

    #[test]
    fn a_loop_with_a_resume_in_it_is_not_closed() {
        let source = "function* each(n) { for (let i = 0; i < n; i++) yield i; let s = 0; for (let j = 0; j < n; j++) s += j; return s; } each(1).next();";
        let counted = loops_of(source, "each");
        assert_eq!(
            counted
                .iter()
                .map(|(_, written)| *written)
                .collect::<Vec<_>>(),
            [2],
            "the second loop alone, writing `s` and `j`"
        );
    }

    #[test]
    fn a_header_assumes_only_what_it_can_name() {
        let held = |id: NodeId| {
            if id.0 >= 100 {
                Held::Constant(u64::from(id.0))
            } else {
                Held::Node(id)
            }
        };
        let (local, field, deeper, scope, var, lost) =
            (node(1), node(2), node(3), node(4), node(5), node(6));
        let mut known = Known::default();
        known.fields.insert((Held::Node(local), 0), field);
        known.fields.insert((Held::Node(field), 1), deeper);
        known.vars.insert((scope, 0), var);
        for value in [local, field, deeper, var, lost] {
            known.exact(Held::Node(value), value.0);
        }
        known.exact(Held::Constant(100), 100);
        known.runs.insert(Held::Node(lost), (node(7), node(8)));
        known.bounded.insert(node(8), 3);

        let named = known.named_by([Held::Node(local), Held::Node(scope)].into_iter(), held);
        let shapes: Vec<Held> = named.shapes.keys().copied().collect();
        assert_eq!(
            shapes,
            [
                Held::Node(local),
                Held::Node(field),
                Held::Node(deeper),
                Held::Node(var),
                Held::Constant(100)
            ]
        );
        assert_eq!(named.fields.len(), 2);
        assert_eq!(named.vars.len(), 1);
        assert!(
            named.runs.is_empty() && named.bounded.is_empty(),
            "the run of a value nothing names"
        );
    }
}
