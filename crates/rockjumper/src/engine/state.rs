// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The engine's state, every arena and the stack, and the collector that walks them.

use super::{census, cycle};
use std::fmt::Write as _;

use rustc_hash::FxHashMap;

use rockjumper_syntax::Interner;

use crate::bytecode::{Cache, Code, Constant};
use crate::function::{CodeId, FunctionId, FunctionKind, FunctionState};
use crate::heap::arena::Arena;
use crate::heap::object::{
    ElementsRef, Object, ObjectData, ObjectId, PropertyKey, Symbol, SymbolId,
};
use crate::heap::scope::ScopeId;
use crate::heap::shape::{ShapeId, Shapes};
use crate::heap::string::{StringId, Strings};
use crate::realm::Realm;
use crate::value::Value;

/// What every operation in the engine returns.
///
/// `Err` carries the value that was thrown, which is what makes `?` mean the same thing the
/// specification's `?` prefix does, propagate an abrupt completion.
pub type JsResult<T = Value> = Result<T, Value>;

/// The host's probe for this process's resident size ([`host::set_resident_probe`]).
///
/// [`host::set_resident_probe`]: crate::host::set_resident_probe
pub(crate) static RESIDENT_PROBE: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// How many layout-and-name answers the shared table holds.
///
/// Direct-mapped, so a collision evicts an entry, which the next walk puts back.
pub(crate) const KNOWN_SIZE: usize = 32768;

/// The most young-name entries a minor collection looks at one by one ([`Engine::known_young`]).
pub(crate) const KNOWN_YOUNG_MOST: usize = KNOWN_SIZE / 8;

/// One answer in the shared table, which layout, which name, and where the value was.
///
/// `repr(C)` and a power of two wide, since generated code indexes it by a shift.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub(crate) struct Known {
    /// The name asked about, as the word [`PropertyKey::word`] makes, so a probe compares one word.
    pub key: u64,
    /// The receiver's layout, or [`Id::NONE`] for an entry nothing has been written to.
    ///
    /// [`Id::NONE`]: crate::Id::NONE
    pub shape: ShapeId,
    /// The prototype the property was found on, or [`ObjectId::NONE`] for the receiver's own.
    pub holder: ObjectId,
    /// Which slot, in whichever object `holder` names.
    pub slot: u32,
    /// [`Engine::protos`] when learned, which only an inherited answer depends on.
    pub generation: u32,
    /// For an *addition*, the layout the object has after the write, else [`ShapeId::NONE`].
    ///
    /// An addition depends on the generation too, a setter arriving on the chain would take the
    /// write.
    pub next: ShapeId,
    /// What a read alone cannot say about a slot. See [`Known::OWN_WRITABLE`].
    pub flags: u32,
}

/// An entry is a power of two wide, so `index << 5` is its offset.
const _: () = assert!(
    size_of::<Known>() == 32,
    "compiled code lays `Known` out in 32 bytes"
);
/// And the rest of the contract generated code probes it by (`rockjumper_jit::layout`).
const _: () = {
    use rockjumper_jit::layout as contract;
    assert!(
        1 << contract::KNOWN_SHIFT == size_of::<Known>(),
        "compiled code relies on the contract's `KNOWN_SHIFT`"
    );
    assert!(
        KNOWN_SIZE == contract::KNOWN_SIZE,
        "compiled code relies on the contract's `KNOWN_SIZE`"
    );
    assert!(
        std::mem::offset_of!(Known, key) == contract::KNOWN_KEY,
        "compiled code finds `Known::key` at byte contract::KNOWN_KEY"
    );
    assert!(
        std::mem::offset_of!(Known, shape) == contract::KNOWN_SHAPE,
        "compiled code finds `Known::shape` at byte contract::KNOWN_SHAPE"
    );
    assert!(
        std::mem::offset_of!(Known, holder) == contract::KNOWN_HOLDER,
        "compiled code finds `Known::holder` at byte contract::KNOWN_HOLDER"
    );
    assert!(
        std::mem::offset_of!(Known, slot) == contract::KNOWN_SLOT,
        "compiled code finds `Known::slot` at byte contract::KNOWN_SLOT"
    );
    assert!(
        std::mem::offset_of!(Known, generation) == contract::KNOWN_GENERATION,
        "compiled code finds `Known::generation` at byte contract::KNOWN_GENERATION"
    );
    assert!(
        std::mem::offset_of!(Known, next) == contract::KNOWN_NEXT,
        "compiled code finds `Known::next` at byte contract::KNOWN_NEXT"
    );
    assert!(
        std::mem::offset_of!(Known, flags) == contract::KNOWN_FLAGS,
        "compiled code finds `Known::flags` at byte contract::KNOWN_FLAGS"
    );
    assert!(
        Known::OWN_WRITABLE == contract::KNOWN_OWN_WRITABLE,
        "compiled code relies on the contract's `KNOWN_OWN_WRITABLE`"
    );
    assert!(
        Known::OWN_INLINE == contract::KNOWN_OWN_INLINE,
        "compiled code relies on the contract's `KNOWN_OWN_INLINE`"
    );
    assert!(
        Known::WORD_SHIFT == contract::KNOWN_WORD_SHIFT,
        "compiled code relies on the contract's `KNOWN_WORD_SHIFT`"
    );
    assert!(
        contract::OBJECT_INLINE.is_multiple_of(8),
        "compiled code relies on the contract's `OBJECT_INLINE`"
    );
    assert!(
        Known::ACCESSOR.raw() == contract::KNOWN_ACCESSOR,
        "compiled code relies on the contract's `KNOWN_ACCESSOR`"
    );
    assert!(
        Known::ABSENT == contract::KNOWN_ABSENT,
        "compiled code relies on the contract's `KNOWN_ABSENT`"
    );
};

impl Known {
    /// What `next` reads as for an entry that remembers where a getter lives.
    ///
    /// No layout is a value in a slot, the receiver's own an absence, another an addition, and this
    /// an accessor, which only the walk up the prototype chain looks for.
    pub(crate) const ACCESSOR: ShapeId = ShapeId::from_raw(u32::MAX - 1);

    /// An entry nothing has been written to, matching no shape and no name.
    pub(crate) const EMPTY: Self = Self {
        key: u32::MAX as u64,
        shape: ShapeId::NONE,
        holder: ObjectId::NONE,
        slot: 0,
        generation: 0,
        next: ShapeId::NONE,
        flags: 0,
    };

    /// The layouts primitives stand in for, one per kind, guarded by the prototype generation.
    ///
    /// The numbers are ones no arena hands out, next to [`Known::ACCESSOR`].
    pub(crate) const PRIMITIVE: [ShapeId; 5] = [
        ShapeId::from_raw(rockjumper_jit::layout::KNOWN_PRIMITIVE[0]),
        ShapeId::from_raw(rockjumper_jit::layout::KNOWN_PRIMITIVE[1]),
        ShapeId::from_raw(rockjumper_jit::layout::KNOWN_PRIMITIVE[2]),
        ShapeId::from_raw(rockjumper_jit::layout::KNOWN_PRIMITIVE[3]),
        ShapeId::from_raw(rockjumper_jit::layout::KNOWN_PRIMITIVE[4]),
    ];
    /// Which of [`Known::PRIMITIVE`] a primitive value stands under.
    pub(crate) const NUMBER: usize = 0;
    pub(crate) const STRING: usize = 1;
    pub(crate) const BOOLEAN: usize = 2;
    pub(crate) const SYMBOL: usize = 3;
    pub(crate) const BIGINT: usize = 4;

    /// The slot is the receiver's own writable data property, on an ordinary object.
    ///
    /// A store may use an entry only where this says so. Each is a fact about the keyed layout.
    pub(crate) const OWN_WRITABLE: u32 = 1;

    /// The slot is the receiver's own, inside its record at the word above [`Known::WORD_SHIFT`].
    pub(crate) const OWN_INLINE: u32 = 2;
    pub(crate) const WORD_SHIFT: u32 = 8;

    /// A read of the name finds nothing while the prototypes are as they were.
    ///
    /// An addition's entry may say so too, so a read and then a write of a missing name share one
    /// entry.
    pub(crate) const ABSENT: u32 = rockjumper_jit::layout::KNOWN_ABSENT;

    /// What a write straight to the entry's slot may store, in its flags.
    ///
    /// The field's representation, and an object of the field's type, never where only a first
    /// write could say.
    pub(crate) fn store_bits(fit: crate::heap::shape::Fit, own: bool) -> u32 {
        use crate::heap::shape::Rep;
        use rockjumper_jit::layout as contract;
        let code = match fit.rep {
            Rep::Object | Rep::ObjectOrNullish if fit.field_type.is_some() && own => {
                contract::KNOWN_STORE_TYPED
            }
            Rep::Object | Rep::ObjectOrNullish if fit.field_type.is_some() => {
                contract::KNOWN_STORE_TYPED_ADDITION
            }
            Rep::Object | Rep::ObjectOrNullish => contract::KNOWN_STORE_OBJECT,
            Rep::Tagged => contract::KNOWN_STORE_ANY,
            Rep::Smi => contract::KNOWN_STORE_INT,
            Rep::Number => contract::KNOWN_STORE_NUMBER,
            Rep::None | Rep::Nullish => contract::KNOWN_STORE_NEVER,
        };
        // `null` and `undefined` fit a field that holds objects and them, and one that has held
        // nothing else yet.
        let nullish = if matches!(fit.rep, Rep::ObjectOrNullish | Rep::Nullish) {
            contract::KNOWN_STORE_NULLISH
        } else {
            0
        };
        code << contract::KNOWN_STORE_SHIFT | nullish
    }

    /// Whether the entry's store takes `value`, as `Lowering::emit_fits_stub` decides.
    #[inline]
    pub(crate) fn takes(&self, value: Value, layout_of: impl Fn(Value) -> ShapeId) -> bool {
        use rockjumper_jit::layout as contract;
        let nullish = self.flags & contract::KNOWN_STORE_NULLISH != 0 && value.is_nullish();
        match (self.flags & contract::KNOWN_STORE_MASK) >> contract::KNOWN_STORE_SHIFT {
            contract::KNOWN_STORE_ANY => true,
            contract::KNOWN_STORE_INT => value.is_int(),
            contract::KNOWN_STORE_NUMBER => value.is_number(),
            contract::KNOWN_STORE_OBJECT => nullish || value.is_object(),
            contract::KNOWN_STORE_TYPED => {
                nullish || value.is_object() && layout_of(value).raw() == self.generation
            }
            contract::KNOWN_STORE_TYPED_ADDITION => {
                nullish || value.is_object() && layout_of(value).raw() == self.holder.raw()
            }
            _ => nullish,
        }
    }

    /// The flags placing a slot where one load reads it, an own record slot.
    pub(crate) fn inline_word(
        holder: ObjectId,
        slot: u32,
        capacity: rockjumper_jit::layout::Capacity,
    ) -> u32 {
        use rockjumper_jit::layout::{SlotPlace, slot_place};
        match slot_place(slot, capacity) {
            SlotPlace::Record(offset) if holder.is_none() => {
                Self::OWN_INLINE | (offset as u32 / 8) << Self::WORD_SHIFT
            }
            _ => 0,
        }
    }
}

/// How many layouts [`Engine::untagged`] remembers.
pub(crate) const UNTAGGED: usize = 64;

/// How many layouts [`Engine::primitive_ways`] holds a way for.
pub(crate) const PRIMITIVE_WAYS: usize = 64;

/// What converting an object of one layout to a primitive calls ([`Engine::primitive_ways`]).
///
/// Where `valueOf` and `toString` are, with no `Symbol.toPrimitive` on the chain.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PrimitiveWay {
    pub(crate) shape: ShapeId,
    pub(crate) generation: u32,
    pub(crate) value_of: (ObjectId, u32),
    pub(crate) to_string: (ObjectId, u32),
}

impl PrimitiveWay {
    pub(crate) const EMPTY: Self = Self {
        shape: ShapeId::NONE,
        generation: 0,
        value_of: (ObjectId::NONE, 0),
        to_string: (ObjectId::NONE, 0),
    };
}

/// How many `instanceof` answers the engine remembers ([`rockjumper_jit::layout::INSTANCES`]).
pub(crate) const INSTANCES_SIZE: usize = 16384;

/// Where the `instanceof` table holds a constructor's records, by the constructor's id, the last
/// few of them, which a build asks about instead of reading the whole table.
pub(crate) type InstanceIndex = FxHashMap<u32, smallvec::SmallVec<[u32; 4]>>;

/// The `instanceof` records and their index as compile requests read them
/// ([`Engine::instances_shared`]), each constructor's records at the places its index names.
#[derive(Debug)]
pub(crate) struct InstanceCopy {
    pub(crate) table: Box<[Instance]>,
    pub(crate) index: InstanceIndex,
}

/// One remembered `instanceof`, for a constructor and a receiver layout.
///
/// `repr(C)` at the offsets `rockjumper_jit::layout` names (`layout::INSTANCE_*`).
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub(crate) struct Instance {
    /// The right side.
    pub constructor: ObjectId,
    /// The constructor's layout then, fixing its `prototype` slot and no own `Symbol.hasInstance`.
    pub(crate) constructor_shape: ShapeId,
    /// The slot its `prototype` is in, and what was there.
    pub prototype_slot: u32,
    pub prototype: ObjectId,
    /// The left side's layout, which fixes its chain.
    pub shape: ShapeId,
    /// [`Engine::protos`] then, which a reshape of either chain moves.
    pub generation: u32,
    pub answer: bool,
}

/// The heap contract, proved for `instanceof` records, see `rockjumper_jit::layout`.
const _: () = {
    use rockjumper_jit::layout as contract;
    use std::mem::offset_of;
    assert!(
        size_of::<Instance>() == contract::INSTANCE_SIZE,
        "compiled code lays `Instance` out in contract::INSTANCE_SIZE bytes"
    );
    assert!(
        offset_of!(Instance, constructor) == contract::INSTANCE_RIGHT,
        "compiled code finds `Instance::constructor` at byte contract::INSTANCE_RIGHT"
    );
    assert!(
        offset_of!(Instance, constructor_shape) == contract::INSTANCE_RIGHT_SHAPE,
        "compiled code finds `Instance::constructor_shape` at byte contract::INSTANCE_RIGHT_SHAPE"
    );
    assert!(
        offset_of!(Instance, prototype_slot) == contract::INSTANCE_PROTOTYPE_SLOT,
        "compiled code finds `Instance::prototype_slot` at byte contract::INSTANCE_PROTOTYPE_SLOT"
    );
    assert!(
        offset_of!(Instance, prototype) == contract::INSTANCE_PROTOTYPE,
        "compiled code finds `Instance::prototype` at byte contract::INSTANCE_PROTOTYPE"
    );
    assert!(
        offset_of!(Instance, shape) == contract::INSTANCE_LAYOUT,
        "compiled code finds `Instance::shape` at byte contract::INSTANCE_LAYOUT"
    );
    assert!(
        offset_of!(Instance, generation) == contract::INSTANCE_GENERATION,
        "compiled code finds `Instance::generation` at byte contract::INSTANCE_GENERATION"
    );
    assert!(
        offset_of!(Instance, answer) == contract::INSTANCE_ANSWER,
        "compiled code finds `Instance::answer` at byte contract::INSTANCE_ANSWER"
    );
    assert!(
        INSTANCES_SIZE == contract::INSTANCES,
        "compiled code relies on the contract's `INSTANCES`"
    );
};

impl Instance {
    /// An entry nothing has been written to.
    pub(crate) const EMPTY: Self = Self {
        constructor: ObjectId::NONE,
        constructor_shape: ShapeId::NONE,
        prototype_slot: 0,
        prototype: ObjectId::NONE,
        shape: ShapeId::NONE,
        generation: 0,
        answer: false,
    };

    /// A table of empty entries made on the heap directly, too large for the stack.
    pub(crate) fn empty_table() -> Box<[Self; INSTANCES_SIZE]> {
        vec![Self::EMPTY; INSTANCES_SIZE]
            .into_boxed_slice()
            .try_into()
            .expect("as many entries as the table has")
    }
}

/// What the collection's trigger counts as one allocation, in granules.
///
/// Eighty-eight bytes, so the thresholds keep their meaning with records of any size.
pub(crate) const ALLOCATION_GRANULES: u64 = 11;

/// The bytes an allocation stands for in [`Engine::note_allocations`]' count.
const ALLOCATION_BYTES: usize = ALLOCATION_GRANULES as usize * crate::heap::cage::GRANULE;

/// The longest name looked for among the engine's own before a string is made of it.
///
/// Longer, it is text more often than a name, and a miss hashes it twice
/// ([`Engine::name_from_wtf8`]).
const NAME_LOOKED_FOR: usize = 64;

/// How many small integers keep their printed string ([`Engine::printed`]).
pub(crate) const PRINTED_INTEGERS: usize = rockjumper_jit::abi::PRINTED_INTEGERS;
/// How many numbers [`Engine::number_strings`] keeps the strings of.
pub(crate) const NUMBER_STRINGS: usize = rockjumper_jit::abi::NUMBER_STRINGS;
/// The words `ToString` spells, kept after the integers in [`Engine::printed`], in this order.
pub(crate) const PRINTED_WORDS: [&str; 4] = ["undefined", "null", "true", "false"];

/// In-object slack tracking, how big the records of a prototype's instances are.
///
/// The first [`SLACK_CONSTRUCTIONS`] get room to spare, then the size settles and they shrink in
/// place ([`Engine::settle_instances`]). Keyed by the prototype.
#[derive(Debug)]
pub(crate) struct Slack {
    /// The root the instances start at, in no shared table, so its tree is theirs.
    pub(crate) root: ShapeId,
    /// Constructions left before the size is settled. Zero once it is.
    pub(crate) left: u8,
    /// The instances made while learning, which settling shrinks.
    pub(super) made: Vec<ObjectId>,
}

/// How many constructions a prototype's instances are learned over.
pub(super) const SLACK_CONSTRUCTIONS: u8 = 7;
/// How many slots past the estimate the instances made while learning have.
pub(super) const SLACK: u32 = 8;
/// How long learning waits for any instance to have a property.
pub(super) const SLACK_PATIENCE: u8 = 64;

/// A bounded, weak table shared by every constructor site.
pub(super) const CREATIONS_SIZE: usize = rockjumper_jit::layout::CREATIONS;

/// An own data `prototype` and the empty layout for objects inheriting from its current value.
///
/// `repr(C)` at the offsets `rockjumper_jit::layout` names, because compiled code's `new` reads it
/// (`layout::CREATION_*`).
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub(super) struct Creation {
    pub(super) constructor: ObjectId,
    pub(super) constructor_shape: ShapeId,
    pub(super) prototype_slot: u32,
    pub(super) prototype: ObjectId,
    pub(super) shape: ShapeId,
    /// The upper half of the instance's first word, as compiled code's `new` writes it.
    pub(super) form: u8,
    pub(super) flags: u8,
    pub(super) kind: u8,
    /// `shape`'s capacity, how many slots the instance's record holds.
    pub(super) capacity: u8,
    /// How many granules the instance's record takes, which compiled code's `new` bumps.
    pub(super) granules: u8,
    /// The window it is bumped from (`layout::window_of_record`).
    pub(super) window: u8,
}

impl Creation {
    /// The record of `constructor` whose instances start at `shape`, of `capacity`.
    pub(super) fn of(
        constructor: ObjectId,
        constructor_shape: ShapeId,
        prototype_slot: u32,
        prototype: ObjectId,
        shape: ShapeId,
        capacity: rockjumper_jit::layout::Capacity,
    ) -> Self {
        let granules = u8::try_from(capacity.granules())
            .expect("a record of a hundred and twenty-eight slots at most");
        let window = u8::try_from(rockjumper_jit::layout::window_of_record(capacity))
            .expect("fewer than 256 windows");
        Self {
            constructor,
            constructor_shape,
            prototype_slot,
            prototype,
            shape,
            form: capacity.form_byte(),
            flags: 0,
            kind: 0,
            capacity: capacity.slots(),
            granules,
            window,
        }
    }

    /// Whether the instance's record is compact.
    pub(super) fn compact(&self) -> bool {
        rockjumper_jit::layout::Capacity::of_bytes(self.form, self.capacity).is_compact()
    }
}

/// The heap contract, proved for creation records, see `rockjumper_jit::layout`.
const _: () = {
    use rockjumper_jit::layout as contract;
    use std::mem::offset_of;
    assert!(
        size_of::<Creation>() == contract::CREATION_SIZE,
        "compiled code lays `Creation` out in contract::CREATION_SIZE bytes"
    );
    assert!(
        offset_of!(Creation, constructor) == contract::CREATION_CONSTRUCTOR,
        "compiled code finds `Creation::constructor` at byte contract::CREATION_CONSTRUCTOR"
    );
    assert!(
        offset_of!(Creation, constructor_shape) == contract::CREATION_CONSTRUCTOR_SHAPE,
        "compiled code finds `Creation::constructor_shape` at byte contract::CREATION_CONSTRUCTOR_SHAPE"
    );
    assert!(
        offset_of!(Creation, prototype_slot) == contract::CREATION_PROTOTYPE_SLOT,
        "compiled code finds `Creation::prototype_slot` at byte contract::CREATION_PROTOTYPE_SLOT"
    );
    assert!(
        offset_of!(Creation, prototype) == contract::CREATION_PROTOTYPE,
        "compiled code finds `Creation::prototype` at byte contract::CREATION_PROTOTYPE"
    );
    assert!(
        offset_of!(Creation, shape) == contract::CREATION_SHAPE,
        "compiled code finds `Creation::shape` at byte contract::CREATION_SHAPE"
    );
    assert!(
        offset_of!(Creation, form) == contract::CREATION_HEAD,
        "compiled code finds `Creation::form` at byte contract::CREATION_HEAD"
    );
    assert!(
        offset_of!(Creation, capacity)
            == contract::CREATION_HEAD + contract::OBJECT_CAPACITY - contract::OBJECT_FORM,
        "compiled code relies on the contract's `CREATION_HEAD`, `OBJECT_CAPACITY`, `OBJECT_FORM`"
    );
    assert!(
        offset_of!(Creation, granules) == contract::CREATION_GRANULES,
        "compiled code finds `Creation::granules` at byte contract::CREATION_GRANULES"
    );
    assert!(
        offset_of!(Creation, window) == contract::CREATION_WINDOW,
        "compiled code finds `Creation::window` at byte contract::CREATION_WINDOW"
    );
};

impl Creation {
    pub(super) const EMPTY: Self = Self {
        constructor: ObjectId::NONE,
        constructor_shape: ShapeId::NONE,
        prototype_slot: 0,
        prototype: ObjectId::NONE,
        shape: ShapeId::NONE,
        form: 0,
        flags: 0,
        kind: 0,
        capacity: 0,
        granules: 0,
        window: 0,
    };
}

/// A native waiting on JavaScript it called back into, and the frame count then.
///
/// See [`Stacks`].
///
/// [`Stacks`]: crate::trace::Stacks
#[derive(Clone, Copy, Debug)]
pub(crate) struct NativeFrame {
    /// The frame stack's depth when the native called.
    pub below: usize,
    /// The native.
    pub function: ObjectId,
    /// Its `this`.
    pub this: Value,
    /// Its `new.target`, `undefined` for a call.
    pub new_target: Value,
    /// Where on the machine stack it was noted, which places it among compiled frames.
    pub sp: usize,
}

/// One suspended function.
///
/// `repr(C)`, its eight-byte fields first, eighty bytes, which the profiler's sampler copies in
/// place with the rest of the stack (`os::sampler`).
#[derive(Clone, Debug)]
#[repr(C)]
pub(crate) struct Frame {
    /// Where this frame's slots start in the shared stack.
    pub base: usize,
    /// Where its operand stack starts, just past the slots.
    pub(crate) stack_base: usize,
    /// The `this` the body sees.
    pub this: Value,
    /// `new.target`, or `undefined`.
    pub new_target: Value,
    /// The `arguments` object, built on first use.
    pub arguments: Value,
    /// Where this frame's arguments start in the shared stack.
    pub(crate) args_base: usize,
    /// The code being run.
    pub code: CodeId,
    /// Where in it.
    pub pc: u32,
    /// The function object, for `arguments.callee` and for a stack trace.
    pub function: ObjectId,
    /// The scope chain closures made here will capture.
    pub scope: ScopeId,
    /// How many scopes this frame has opened, so unwinding can close them.
    pub(crate) scope_depth: u32,
    /// How many arguments the caller actually passed.
    pub(crate) argc: u32,
    /// Which realm this frame runs in.
    ///
    /// A function belongs to the realm it was made in, and the running realm is the running
    /// *frame's*. A program with one realm pays a compare for entering the realm already running.
    pub realm: u32,
    /// The generator this frame belongs to, or [`ObjectId::NONE`] for an ordinary call.
    pub generator: ObjectId,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(
    size_of::<Frame>() == 80,
    "compiled code lays `Frame` out in 80 bytes"
);

/// The interpreter's frames, a `Vec<Frame>` the profiler's sampler copies in place.
///
/// `repr(C)`, so its pointer, length and capacity sit at fixed offsets (`os::sampler`).
#[repr(C)]
pub(crate) struct FrameStack {
    pub(super) pointer: std::ptr::NonNull<Frame>,
    pub(super) len: usize,
    pub(super) capacity: usize,
}

impl FrameStack {
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self::of(Vec::with_capacity(capacity))
    }

    /// The stack holding `frames`' allocation, which it now owns.
    pub(super) fn of(frames: Vec<Frame>) -> Self {
        let mut frames = std::mem::ManuallyDrop::new(frames);
        let (len, capacity) = (frames.len(), frames.capacity());
        // SAFETY: a vector's pointer is never null, a dangling one where it has no room.
        let pointer = unsafe { std::ptr::NonNull::new_unchecked(frames.as_mut_ptr()) };
        Self {
            pointer,
            len,
            capacity,
        }
    }

    /// The allocation as the vector it came from, for growing it.
    pub(super) fn with_vec<T>(&mut self, change: impl FnOnce(&mut Vec<Frame>) -> T) -> T {
        // SAFETY: the parts of the vector `of` took apart, whose ownership this hands back for the
        // change and takes again after it.
        let mut frames =
            unsafe { Vec::from_raw_parts(self.pointer.as_ptr(), self.len, self.capacity) };
        let answer = change(&mut frames);
        // The parts written over, not the stack assigned, an assignment would drop the old one and
        // free the buffer the change may have moved away from.
        let mut frames = std::mem::ManuallyDrop::new(frames);
        // SAFETY: as in `of`.
        self.pointer = unsafe { std::ptr::NonNull::new_unchecked(frames.as_mut_ptr()) };
        (self.len, self.capacity) = (frames.len(), frames.capacity());
        answer
    }

    pub(crate) fn capacity(&self) -> usize {
        self.capacity
    }

    pub(crate) fn as_ptr(&self) -> *const Frame {
        self.pointer.as_ptr()
    }

    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn push(&mut self, frame: Frame) {
        if self.len == self.capacity {
            self.with_vec(|frames| frames.reserve(1));
        }
        // SAFETY: inside the room just made sure of.
        unsafe { self.pointer.as_ptr().add(self.len).write(frame) };
        self.len += 1;
    }

    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn pop(&mut self) -> Option<Frame> {
        self.len = self.len.checked_sub(1)?;
        // SAFETY: the frame just past the new length, which is no longer the stack's.
        Some(unsafe { self.pointer.as_ptr().add(self.len).read() })
    }

    pub(crate) fn truncate(&mut self, len: usize) {
        // A frame owns nothing, what is cut off needs no drop.
        self.len = self.len.min(len);
    }

    #[cfg_attr(
        not(any(unix, windows)),
        expect(
            dead_code,
            reason = "for the CPU profile's sampling thread, which a target without threads has none of"
        )
    )]
    pub(crate) fn reserve(&mut self, additional: usize) {
        self.with_vec(|frames| frames.reserve(additional));
    }

    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn spare_capacity_mut(&mut self) -> &mut [std::mem::MaybeUninit<Frame>] {
        // SAFETY: the room past the length, which the stack owns and nothing reads.
        unsafe {
            std::slice::from_raw_parts_mut(
                self.pointer.as_ptr().add(self.len).cast(),
                self.capacity - self.len,
            )
        }
    }

    /// # Safety
    /// As `Vec::set_len`, `len` frames from the start are written.
    pub(crate) unsafe fn set_len(&mut self, len: usize) {
        debug_assert!(len <= self.capacity, "past the room");
        self.len = len;
    }
}

impl std::ops::Deref for FrameStack {
    type Target = [Frame];
    fn deref(&self) -> &[Frame] {
        // SAFETY: the first `len` frames are written.
        unsafe { std::slice::from_raw_parts(self.pointer.as_ptr(), self.len) }
    }
}

impl std::ops::DerefMut for FrameStack {
    fn deref_mut(&mut self) -> &mut [Frame] {
        // SAFETY: as `deref`, and the stack is borrowed mutably.
        unsafe { std::slice::from_raw_parts_mut(self.pointer.as_ptr(), self.len) }
    }
}

impl Drop for FrameStack {
    fn drop(&mut self) {
        // SAFETY: the vector's parts, handed back to drop it.
        drop(unsafe { Vec::from_raw_parts(self.pointer.as_ptr(), self.len, self.capacity) });
    }
}

impl<'a> IntoIterator for &'a FrameStack {
    type Item = &'a Frame;
    type IntoIter = std::slice::Iter<'a, Frame>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl std::fmt::Debug for FrameStack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

const _: () = assert!(
    !std::mem::needs_drop::<Frame>(),
    "frames are popped without a drop"
);

/// Which of a vector's words are its buffer and length, which std does not promise.
#[cfg_attr(
    not(any(unix, windows)),
    expect(
        dead_code,
        reason = "for the CPU profile's sampling thread, which a target without threads has none of"
    )
)]
#[derive(Clone, Copy)]
pub(crate) struct VecWords {
    pub(crate) buffer: usize,
    pub(crate) len: usize,
}

#[cfg_attr(
    not(any(unix, windows)),
    expect(
        dead_code,
        reason = "for the CPU profile's sampling thread, which a target without threads has none of"
    )
)]
impl VecWords {
    /// The engine's frame stack, whose words are its own (`repr(C)`, the buffer, then the length).
    pub(crate) const FRAMES: Self = Self { buffer: 0, len: 1 };

    pub(crate) fn of<T>() -> Option<Self> {
        if size_of::<Vec<T>>() != 3 * size_of::<usize>() || size_of::<T>() == 0 {
            return None;
        }
        // Empty, with room for four, the words are a buffer, a four and a zero.
        let probe: Vec<T> = Vec::with_capacity(4);
        // SAFETY: the vector's three words, read as such.
        let words: [usize; 3] = unsafe { std::mem::transmute_copy(&probe) };
        let buffer = words
            .iter()
            .position(|&word| word == probe.as_ptr().addr())?;
        let len = words.iter().position(|&word| word == 0)?;
        (probe.capacity() == 4 && words.contains(&4)).then_some(Self { buffer, len })
    }
}

/// One thing on the microtask queue.
///
/// What a job is, rather than a native function object carrying its state as properties.
#[derive(Clone, Debug)]
pub(crate) enum Job {
    /// A function to call with arguments.
    Call(Value, Vec<Value>),
    /// A settled promise's reaction, its handler, resolvers, value and outcome.
    Reaction {
        /// What `then` was given, or anything not callable for a forwarding link.
        ///
        /// Where `own` is not [`Own::Handler`], the generator the engine
        /// drives.
        ///
        /// [`Own::Handler`]: crate::heap::table::Own::Handler
        handler: Value,
        /// Whether a program function is involved at all, see [`Own`].
        ///
        /// [`Own`]: crate::heap::table::Own
        own: crate::heap::table::Own,
        /// Resolves the promise this link produced.
        resolve: Value,
        reject: Value,
        /// What the promise before it settled with.
        value: Value,
        /// Whether that was a rejection.
        rejecting: bool,
        /// The promise to settle directly where its resolving functions were never made.
        target: ObjectId,
    },
    /// Adopting a thenable, calling its `then` in a job of its own.
    Adopt {
        /// The promise doing the adopting.
        promise: ObjectId,
        /// The `then` read off the thenable, read once and kept.
        then: Value,
        /// The thenable itself, which is the receiver `then` is called on.
        thenable: Value,
    },
}

impl Job {
    /// Everything the job holds that the collector has to keep alive.
    pub(crate) fn values(&self) -> impl Iterator<Item = Value> {
        let held: [Value; 5] = match *self {
            Self::Call(function, _) => [
                function,
                Value::EMPTY,
                Value::EMPTY,
                Value::EMPTY,
                Value::EMPTY,
            ],
            Self::Reaction {
                handler,
                resolve,
                reject,
                value,
                target,
                ..
            } => {
                let settled = if target.is_some() {
                    Value::object(target.raw())
                } else {
                    Value::EMPTY
                };
                [handler, resolve, reject, value, settled]
            }
            Self::Adopt {
                promise,
                then,
                thenable,
            } => [
                Value::object(promise.raw()),
                then,
                thenable,
                Value::EMPTY,
                Value::EMPTY,
            ],
        };
        let arguments: &[Value] = match self {
            Self::Call(_, args) => args,
            _ => &[],
        };
        held.into_iter()
            .chain(arguments.iter().copied())
            .filter(|value| !value.is_empty())
    }
}

/// One callback a host has asked to run later.
#[derive(Clone, Debug)]
pub(crate) struct Timer {
    /// What `clear_timer` names it by.
    pub id: u64,
    /// When it is due, on the monotonic clock ([`Engine::set_timer`]).
    ///
    /// [`Engine::set_timer`]: crate::Engine::set_timer
    pub due: crate::os::time::Instant,
    /// What to call.
    pub callback: Value,
    /// What to call it with.
    pub args: Vec<Value>,
    /// The realm it was set in, whose disposal clears it.
    pub realm: u32,
}

/// The timers still to come, by id and in the order they come due.
///
/// HTML's order is the earliest deadline first, then the first set. A cleared timer leaves its place
/// in the order behind, passed over once it is first, and the order is made again where such
/// places outnumber the timers, so setting and clearing in a loop holds no more than it keeps.
#[derive(Default)]
pub(crate) struct Timers {
    /// Each timer by its id.
    by_id: FxHashMap<u64, Timer>,
    /// Each one's deadline and id, the soonest on top, whose first is always a timer still set.
    order: std::collections::BinaryHeap<std::cmp::Reverse<(crate::os::time::Instant, u64)>>,
    /// How many arguments the timers hold, a copy each.
    args: usize,
    /// [`Timers::memory`] when the budget was last asked about it.
    weighed: usize,
}

impl Timers {
    /// Sets `timer`, saying whether the timers have grown by a budget step since last asked.
    pub(crate) fn push(&mut self, timer: Timer) -> bool {
        self.args += timer.args.len();
        self.order.push(std::cmp::Reverse((timer.due, timer.id)));
        self.by_id.insert(timer.id, timer);
        let memory = self.memory();
        if memory < self.weighed {
            self.weighed = memory;
        }
        if memory - self.weighed < HEAP_CHECK_BYTES {
            return false;
        }
        self.weighed = memory;
        true
    }

    /// Clears the timer `id`, saying whether it was set.
    pub(crate) fn remove(&mut self, id: u64) -> bool {
        let gone = self.by_id.remove(&id);
        if let Some(timer) = &gone {
            self.args -= timer.args.len();
        }
        self.settle();
        gone.is_some()
    }

    /// Clears every timer.
    pub(crate) fn clear(&mut self) {
        self.by_id.clear();
        self.order.clear();
        self.args = 0;
    }

    /// Keeps only the timers `keep` answers yes for.
    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&Timer) -> bool) {
        self.by_id.retain(|_, timer| keep(timer));
        let by_id = &self.by_id;
        self.order
            .retain(|std::cmp::Reverse((_, id))| by_id.contains_key(id));
        self.args = self.by_id.values().map(|timer| timer.args.len()).sum();
    }

    /// The bytes the timers take outside the heap, their table, their order and their arguments.
    pub(crate) fn memory(&self) -> usize {
        self.by_id.capacity() * (size_of::<(u64, Timer)>() + 1)
            + self.order.capacity()
                * size_of::<std::cmp::Reverse<(crate::os::time::Instant, u64)>>()
            + self.args * size_of::<Value>()
    }

    /// The timer that comes due first.
    pub(crate) fn soonest(&self) -> Option<&Timer> {
        let std::cmp::Reverse((_, id)) = self.order.peek()?;
        self.by_id.get(id)
    }

    /// Takes the timer that comes due first.
    pub(crate) fn take_soonest(&mut self) -> Option<Timer> {
        let std::cmp::Reverse((_, id)) = self.order.pop()?;
        let timer = self.by_id.remove(&id);
        if let Some(timer) = &timer {
            self.args -= timer.args.len();
        }
        self.settle();
        timer
    }

    /// Passes over the places of cleared timers at the top, and makes the order again where they
    /// outnumber the timers.
    fn settle(&mut self) {
        if self.order.len() > 2 * self.by_id.len() + 64 {
            self.order = self
                .by_id
                .values()
                .map(|timer| std::cmp::Reverse((timer.due, timer.id)))
                .collect();
            return;
        }
        while let Some(std::cmp::Reverse((_, id))) = self.order.peek() {
            if self.by_id.contains_key(id) {
                break;
            }
            self.order.pop();
        }
    }

    /// Every timer still set, in no order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = &Timer> {
        self.by_id.values()
    }

    /// How many are set.
    pub(crate) fn len(&self) -> usize {
        self.by_id.len()
    }

    /// Whether none is set.
    pub(crate) fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }
}

/// One `Atomics.waitAsync` that has not been answered yet.
#[derive(Clone, Debug)]
pub(crate) struct Waiter {
    /// What an `Atomics.notify`, from this agent or another, sets.
    pub signal: std::sync::Arc<crate::builtins::atomics::Signal>,
    /// The promise to settle.
    pub promise: ObjectId,
    /// When it gives up, on the monotonic clock, or `None` for never.
    pub deadline: Option<crate::os::time::Instant>,
    /// The place it waits on, as the cluster's lists name it.
    pub key: (usize, usize),
    /// The shared memory waited on, held so its address, the key's half, names no other memory
    /// while the wait lasts, which a `notify` on memory made later at that address would wake.
    #[expect(
        dead_code,
        reason = "held for as long as the wait, never read, its drop is what ends the hold"
    )]
    pub memory: Option<crate::heap::shared::SharedBytes>,
}

/// How many names [`Engine::bound_names`] keeps, by the name's id.
pub(crate) const BOUND_NAMES: usize = 32;

/// A JavaScript engine, its heap, realms and compiled code.
///
/// A host reaches the engine through its checked methods ([`host`]).
///
/// [`host`]: crate::host
// Every field is the crate's own, since an operation borrows parts separately.
pub struct Engine {
    /// Every object. Every object, in a cage of its own, a handle is the cell's offset in granules.
    pub(crate) objects: crate::heap::cells::Cells<Object>,
    /// Every string, and the table that internalizes names.
    pub(crate) strings: Strings,
    /// Every layout.
    pub(crate) shapes: Shapes,
    /// How long the collections took in all.
    pub(crate) gc_time: std::time::Duration,
    /// Collection time by phase ([`GC_PHASES`]), which a profile cannot tell apart.
    pub(crate) gc_phases: [std::time::Duration; GC_PHASES.len()],
    /// How many objects the collections marked, in all, what marking's time is per.
    pub(crate) gc_marked: u64,
    /// What the minor collections' remembered sets held, by kind.
    pub(crate) gc_remembered: [u64; 5],
    /// The shared table of what a layout puts a name in, for polymorphic sites.
    ///
    /// Keyed by layout and name rather than by site, consulted after a line misses, allocated on
    /// first use.
    pub(crate) known: Option<Box<[Known; KNOWN_SIZE]>>,
    /// The [`Engine::known`] entries filed under a name a minor collection may free.
    ///
    /// Past [`KNOWN_YOUNG_MOST`] the whole table is walked.
    #[expect(
        clippy::box_collection,
        reason = "one word in the engine's record, not three"
    )]
    pub(crate) known_young: Box<Vec<u32>>,
    /// The keyed site lines that learned a name or a symbol, by body and line.
    ///
    /// A key no constant holds is no one's to keep, so every collection empties the lines whose
    /// key it freed ([`Engine::forget_dead_keys`]).
    #[expect(
        clippy::box_collection,
        reason = "one word in the engine's record, not three"
    )]
    pub(crate) keyed_names: Box<Vec<(CodeId, u32)>>,
    /// The `instanceof` answers remembered, emptied by every collection.
    pub(crate) instances: Option<Box<[Instance; INSTANCES_SIZE]>>,
    /// Where [`Engine::instances`] holds each constructor's records.
    pub(crate) instance_index: InstanceIndex,
    /// How often [`Engine::instances`] changed, so a compile request copies it only after a change.
    pub(crate) instances_changed: u32,
    /// The copy requests share ([`Engine::instances_shared`]), with the count it was taken at.
    ///
    /// Held until the table changes, the records the index places, a small part of the table.
    pub(crate) instances_copy: std::cell::RefCell<Option<(u32, std::sync::Arc<InstanceCopy>)>>,
    /// What installing a class's private members did to an instance of a layout, by its list.
    pub(crate) private_installs: Box<crate::runtime::PrivateInstalls>,
    /// Layouts whose chain holds no `Symbol.toStringTag`, under the generation walked at.
    ///
    /// Lets `Object.prototype.toString` answer with the builtin tag
    /// (`builtins::object::object_tag`).
    pub(crate) untagged: [(ShapeId, u32); UNTAGGED],
    /// What an object's conversion to a primitive calls, by layout ([`PrimitiveWay`]).
    pub(crate) primitive_ways: [PrimitiveWay; PRIMITIVE_WAYS],
    /// Constructor allocation layouts, learned lazily. Weak, cleared before ids are reused.
    pub(super) creations: Option<Box<[Creation; CREATIONS_SIZE]>>,
    /// How big each prototype's instances are, learned or being learned ([`Slack`]). Weak.
    pub(crate) slack: FxHashMap<(ObjectId, bool), Slack>,
    /// `ROCKJUMPER_GC_HEAP_CENSUS`, the largest heap's census so far, its bytes and its table.
    pub(crate) census_peak: Option<(usize, String)>,
    /// `ROCKJUMPER_GC_HEAP_CENSUS`, the objects made between collections ([`Engine::note_made`]).
    pub(crate) made: FxHashMap<&'static str, (u64, u64)>,
    /// How many times a prototype has been reshaped.
    ///
    /// The rest of an inherited answer's guard, since the receiver's shape says nothing of the
    /// chain. Counted rather than invalidated, as there is no list of the sites.
    pub(crate) protos: u32,
    /// The keys a prototype chain holds as accessors or read-only, for additions to dictionaries.
    pub(crate) chain_specials: crate::ops::property::ChainSpecials,
    /// What the interpreter's call sites learned of their callees, boxed since it is large.
    pub(crate) call_cache: Box<[crate::vm::threaded::CallRecord]>,
    /// The running realm's call stamp, new whenever an object id may have changed hands.
    pub(crate) call_epoch: u32,
    /// Each realm's stamp, with the retirement count it was handed out under.
    pub(crate) call_stamps: Vec<(u32, u32)>,
    /// How often every record went stale at once ([`Engine::retire_call_records`]).
    pub(crate) call_retired: u32,
    /// The last stamp handed out.
    pub(crate) call_stamp_last: u32,
    pub(crate) symbols: Arena<Symbol>,
    /// Every arbitrary-precision integer.
    pub(crate) bigints: crate::heap::bigint::BigInts,
    /// Everything WebAssembly owns, boxed, or nothing before a module is made.
    pub(crate) wasm: Option<Box<crate::wasm::runtime::Runtime>>,
    /// Every captured-variable scope.
    pub(crate) scopes: crate::heap::scope::Scopes,
    /// WebAssembly's structs and arrays in compact cells, a cage made at the first one.
    pub(crate) aggregates: Option<Box<crate::heap::aggregate::Aggregates>>,
    /// The runs of the objects' values, cells of a cage of their own ([`heap::runs`]).
    ///
    /// Declared after the objects, so it outlives them.
    ///
    /// [`heap::runs`]: crate::heap::runs
    pub(crate) runs: crate::heap::runs::RunsHeap,
    /// The watched objects, slots compiled code holds as constants (`heap::watch`).
    pub(crate) watches: crate::heap::watch::WatchesHeap,
    /// The engine's own scope description, naming nothing, held for the engine's life.
    pub(super) empty_scope_info: std::rc::Rc<crate::heap::scope::ScopeInfo>,
    /// The registry of scope descriptions a scope is open over, marked by the scopes.
    pub(super) scope_infos_held: Arena<std::rc::Rc<crate::heap::scope::ScopeInfo>>,
    /// Every function's state.
    pub(crate) functions: Arena<FunctionState>,
    /// Every compiled body, behind an `Rc` so the interpreter can hold one while borrowing.
    pub(crate) codes: Arena<std::rc::Rc<Code>>,
    /// The bodies that noted a callee a minor collection still answers for ([`Code::note_call`]).
    pub(crate) fresh_callees: std::cell::RefCell<Vec<CodeId>>,
    /// The running realm, boxed, so entering another trades two pointers.
    pub(crate) realm: Box<Realm>,
    /// Frame slots and operand stacks, for every frame at once.
    pub(crate) stack: Vec<Value>,
    /// How much of `stack` is in use.
    pub(crate) stack_top: usize,
    /// The private names an array iterator keeps its index, target and kind under.
    pub(crate) array_iterator_keys: Option<[PropertyKey; 3]>,
    /// The eight strings `typeof` can answer with, interned once and rooted.
    pub(crate) type_of_names: Option<[StringId; 8]>,
    /// The names a proxy's traps are looked up under, interned once.
    pub(crate) trap_names: Option<Box<[StringId; crate::ops::proxy::Trap::COUNT]>>,
    /// Where a loop's back edge is about to jump to, for `Engine::h_turn`.
    ///
    /// `become` needs the same signature, so the target travels here rather than as an argument.
    pub(crate) turn_target: usize,
    /// How many frames were on when the running dispatch chain began, saved around re-entry.
    pub(crate) threaded_entry: usize,
    /// What was compiled at a first call, for the next realm loading the same text.
    pub(crate) compilation_cache: crate::compilation_cache::CompilationCache,
    /// The programs the `Function` constructors compiled, by their text.
    pub(crate) dynamic_functions: crate::compilation_cache::DynamicFunctions,
    /// The entry the checkpoint loop began the running chain at, plus one, or zero.
    pub(crate) job_chain: usize,
    /// How many frames were on when the loop handed an instruction to `step`, or zero.
    ///
    /// A sampling profiler tells the slow path's own work from its callbacks by it.
    pub(crate) slow_frames: u32,
    /// The call stack.
    pub(crate) frames: FrameStack,
    /// How deep [`Self::frames`] was when the running job began, so the code it runs finds no
    /// script below its own, as a job runs on an empty execution context stack, wherever a host
    /// drains the queue from. Stack traces still show every frame, as V8's do.
    pub(crate) job_floor: usize,
    /// Values a native function is holding and the collector must not free.
    pub(crate) roots: Vec<Value>,
    /// How many of [`Engine::roots`] the engine held when the host code now running began, which
    /// that code may not give back ([`Engine::in_host`]).
    pub(crate) root_floor: usize,
    /// Objects a native function holds across the guards its callees take and give back, the
    /// native truncating the list to where it found it.
    pub(crate) object_roots: Vec<ObjectId>,
    /// The outermost compiled entry's frame address, up to which the collector scans the stack.
    pub(crate) compiled_stack_top: usize,
    /// The interpreter loop's frames, which the stack scan passes over.
    pub(crate) precise_frames: Vec<(usize, usize)>,
    /// Whether a realm was disposed since idle, the least old set any began over and the least
    /// [`Engine::allocated_ever`] any began at.
    pub(crate) realms_disposed: Option<(usize, u64, u64)>,
    /// Whether the last collection before the heap is said full is under way.
    ///
    /// Attributed only where `ROCKJUMPER_GC_OOM_CENSUS` asks, so the timing stays as it was.
    pub(crate) oom_census: bool,
    /// The compiler, boxed, to keep the engine record narrow.
    pub(crate) jit: Box<crate::jit::Jit>,
    /// Names, shared with the parser.
    pub(crate) interner: Interner,
    /// The patterns compiled so far, by source text and flags, aged by every major collection.
    pub(crate) regexp_cache: FxHashMap<Box<[u8]>, Vec<CompiledPattern>>,
    /// The pattern cache before the last major collection.
    pub(crate) regexp_cache_old: FxHashMap<Box<[u8]>, Vec<CompiledPattern>>,
    /// The names a `for…in` walks, by layout ([`Engine::for_in_names_of`]).
    pub(crate) enum_cache: FxHashMap<ShapeId, EnumKeys>,
    /// The name epoch, moved whenever a direct `eval` adds a binding to a scope.
    pub(crate) name_epoch: u32,
    /// Every name a direct `eval` has given a scope ([`Engine::name_added`]).
    ///
    /// A `GetName` site learns its name is the global's only for a name not among them.
    pub(crate) names_added: rustc_hash::FxHashSet<StringId>,
    /// Layouts whose ordinary objects enumerate nothing, by the generation asked at.
    pub(crate) enum_nothing: FxHashMap<ShapeId, (u32, bool)>,
    /// The compiled pattern of each `/…/` literal, by its two constants.
    ///
    /// Kept across collections, an entry whose strings died dropped before their ids are reused.
    pub(crate) regexp_literals: FxHashMap<(StringId, StringId), u32>,
    /// The literals entered since the last collection, all a minor looks at, the older ones' strings
    /// and patterns being old.
    pub(crate) young_literals: Vec<(StringId, StringId)>,
    /// The `eval`s compiled lately ([`EvalCached`]).
    ///
    /// [`EvalCached`]: crate::eval::EvalCached
    pub(crate) eval_cache: Vec<crate::eval::EvalCached>,
    /// The large `eval` texts compiled once, filed in the cache the second time.
    pub(crate) eval_seen: [(u64, usize); 32],
    /// The compiled patterns every regular expression points at ([`Patterns`]).
    ///
    /// [`Patterns`]: crate::regexp::Patterns
    pub(crate) patterns: crate::regexp::Patterns,
    /// The last search's captures, lent to the next (`builtins::regexp::lend_scratch`).
    pub(crate) regexp_scratch: Option<Box<crate::regexp::Match>>,
    /// The last global count of a literal over a view.
    pub(crate) regexp_prefix: Option<crate::builtins::PrefixCount>,
    /// The answers of recent splits ([`builtins::split`]), forgotten at each collection.
    ///
    /// [`builtins::split`]: crate::builtins::split
    pub(crate) split_cache: crate::builtins::split::SplitCache,
    /// The array each `new Array(length)` site or array literal made last.
    ///
    /// What the site's next array learns its kind from ([`Engine::new_array_at_site`]).
    pub(crate) array_sites: FxHashMap<(usize, u32), ObjectId>,
    /// Every literal holding a shared run (`ArrayConstant::shared`), emptied before each sweep.
    pub(crate) shared_runs: Vec<*const std::sync::atomic::AtomicU64>,
    /// What `JSON.parse` expects each layout's next member to be, forgotten at each collection.
    pub(crate) json_expected: crate::builtins::json::Expectations,
    /// How long the last text `JSON.stringify` wrote was, which the next one's buffer starts as.
    pub(crate) json_written: usize,
    /// What `JSON.stringify` writes of each layout, forgotten at each collection.
    pub(crate) json_plans: crate::builtins::json::Plans,
    /// What recent `JSON.parse`s made, to make again, forgotten at each collection.
    pub(crate) json_answers: Box<crate::builtins::json::Answers>,
    /// Where patterns' machine code lives ([`rockjumper_jit::regexp`]).
    pub(crate) regexp_code: rockjumper_jit::CodeArena,
    /// The running frame's scope, so a captured variable read need not find the frame.
    ///
    /// Only [`Engine::enter_frame`], [`Engine::drop_frame`], [`Engine::cut_frames`] and
    /// [`Engine::set_scope`] change it.
    pub(crate) scope_now: ScopeId,
    /// The internalized string for each parser atom, filled in on first use.
    pub(super) atom_strings: FxHashMap<u32, StringId>,
    /// Bodies a sweep found dead, let go a portion at a time ([`Engine::bury_some`]).
    ///
    /// Dropping a dead realm's bodies at once would lengthen a pause.
    pub(super) graveyard: Vec<std::rc::Rc<Code>>,
    /// The atoms made since a collection last marked them.
    pub(super) young_atoms: Vec<StringId>,
    pub(crate) young_templates: Vec<ObjectId>,
    /// What `ToString` spells most, small integers and the singletons ([`Engine::printed`]).
    ///
    /// Ordinary strings, since a canonical one would send its joins to the name table.
    pub(crate) printed: Box<[StringId]>,
    /// The numbers printed lately, by bits ([`Engine::number_slot`]).
    pub(crate) number_strings: Box<[rockjumper_jit::abi::NumberString]>,
    /// The state of objects that need more than properties, indexed by [`ObjectData::Internal`].
    ///
    /// A side table, so an ordinary object stays its size.
    pub(crate) internals: Vec<crate::heap::table::Internal>,
    /// The object each side table belongs to ([`Engine::attach_internal`]), or `NONE`.
    pub(crate) internal_owners: Vec<ObjectId>,
    /// The views over each buffer of the side table, by buffer.
    pub(crate) view_index: crate::ops::internal::ViewIndex,
    /// One bit per ownerless side table written since the last collection.
    pub(super) dirty_internals: Vec<u64>,
    /// Set by [`Engine::collect_major`]. Taken by the next collection.
    pub(super) force_major: bool,
    /// A paced major left to the helpers (`engine::concurrent`), and whether it is through.
    pub(super) begin_after: Option<bool>,
    /// Why the next collection is major, and why the last was, for `--trace-gc`.
    pub(super) major_why: &'static str,
    pub(super) was_why: &'static str,
    /// Whether the collection that just ran was a major one.
    pub(super) was_major: bool,
    /// Whether it was a major in part ([`Settled`]).
    pub(super) was_part: bool,
    /// What the instruction that just ran wants the loop to do next.
    ///
    /// A call and a return are the only instructions that hand anything back, and putting it here
    /// keeps every instruction's returned value sixteen bytes rather than forty.
    pub(crate) pending: crate::vm::Pending,
    /// The top-level script's file, which a script's `import()` resolves against.
    pub(crate) script_path: String,
    /// The zone `new Date()` and `Intl` use by default, `None` until first needed.
    ///
    /// [`Zone::system`] where the host set none
    /// ([`Engine::set_time_zone`]).
    ///
    /// [`Zone::system`]: crate::temporal::Zone::system
    /// [`Engine::set_time_zone`]: crate::Engine::set_time_zone
    pub(crate) time_zone: std::cell::Cell<Option<crate::temporal::Zone>>,
    /// The last date taken apart and the last zone offset looked up, for `Date`'s readers.
    pub(crate) date_cache: crate::builtins::date::DateCache,
    /// Every module loaded, by its [`ModuleId`].
    ///
    /// A dead realm's module leaves its slot for the next ([`Self::free_modules`]).
    ///
    /// [`ModuleId`]: crate::module::ModuleId
    pub(crate) modules: Vec<crate::module::Module>,
    /// The vacant slots of [`Self::modules`], a dead realm's modules, which nothing can name.
    pub(crate) free_modules: Vec<crate::module::ModuleId>,
    /// What each name a link resolved came to, by the module asked, for the link under way.
    pub(crate) link_answers:
        FxHashMap<crate::module::ModuleId, FxHashMap<String, crate::module::Resolution>>,
    /// Module graphs a loader that answers later is fetching (`crate::host::loading`).
    pub(crate) loading: crate::host::loading::Loading,
    /// What the host is told of an exception nothing caught (`crate::host::report`).
    pub(crate) on_uncaught: Option<crate::host::report::OnUncaught>,
    /// Where the last `throw` was and what it threw, for a report.
    pub(crate) thrown_at: Option<(StringId, u32, u64)>,
    /// What schedules `FinalizationRegistry` callbacks, where the host does.
    pub(crate) cleanup_scheduler: Option<crate::host::report::CleanupScheduler>,
    /// Whether the scheduler has been told and has not run the callbacks yet.
    pub(crate) cleanup_scheduled: bool,
    /// Names waiting to be made, by object (`crate::host::lazy`).
    pub(crate) lazies: crate::host::lazy::Lazies,
    /// What the host is asked when the heap passes its budget (`crate::host::memory`).
    pub(crate) on_heap_limit: Option<crate::host::memory::OnHeapLimit>,
    /// How long the last major collection took, for an idle period it should fit.
    pub(crate) last_major_pause: std::time::Duration,
    /// The major collection marking between turns, and their history (`engine::cycle`).
    pub(crate) incremental: Box<cycle::Incremental>,
    /// The realm the running native was called from (`Engine::incumbent_realm`).
    pub(crate) native_caller_realm: u32,
    /// The realm a native about to run is called for, the calling script's.
    ///
    /// A built-in forwarding to another leaves the incumbent where it was.
    pub(crate) forwarded_incumbent: Option<u32>,
    /// Whether `Atomics.wait` may block this agent's thread, `[[CanBlock]]`.
    pub(crate) can_block: bool,
    /// What wakes the host's loop when an `Atomics.waitAsync` is notified from another thread.
    pub(crate) waiter_waker: Option<crate::builtins::atomics::Waker>,
    /// Every realm but the running one, `None` where one died (`crate::host::realm`).
    ///
    /// Entering one swaps it with [`Self::realm`], and leaving swaps it back.
    pub(crate) realms: Vec<Option<Box<Realm>>>,
    /// The slots of [`Self::realms`] that hold a realm, so walks skip the dead ones.
    #[expect(
        clippy::box_collection,
        reason = "one word in the engine's record where a vector is three, a field more there moves the hot ones"
    )]
    pub(crate) live_realms: Box<Vec<u32>>,
    /// What keeps each realm alive that the heap does not say (`crate::host::realm`).
    pub(crate) realm_lives: crate::host::realm::RealmLives,
    /// Which slot of [`Self::realms`] the running realm came out of.
    pub(crate) realm_index: u32,
    /// The next `[[AsyncEvaluationOrder]]`, one counter for the agent, never reset.
    pub(crate) async_evaluation_order: u32,
    /// What `WeakRef.prototype.deref` has handed out this turn, with the realm it ran in.
    ///
    /// `ClearKeptObjects` empties it at the next checkpoint. Until then the targets are roots, so
    /// two reads of one `WeakRef` in a single job agree. A set, since a job may read many. A realm
    /// the host is done with lets go of its own ([`Engine::realm_disposed`]), or a program that is
    /// one long checkpoint would hold every realm it ever read a `WeakRef` in.
    pub(crate) kept: rustc_hash::FxHashSet<(Value, u32)>,
    /// What [`Engine::kept`] took since the last collection, all a minor one reads of it, since
    /// what was there before is old.
    pub(crate) kept_fresh: super::RootLog<(Value, u32)>,
    /// Which run of the agent cluster this engine belongs to.
    ///
    /// A host bumps it to let go of every wait still parked in the cluster.
    pub(crate) cluster: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// The run of that cluster this engine was started for.
    ///
    /// A spinning loop stops where the interpreter checks its step budget and finds the run moved
    /// on.
    pub(crate) cluster_run: u64,
    /// Whether something outside this engine can still wake it, set by the host.
    ///
    /// An engine alone ends a turn on an unanswerable `Atomics.waitAsync`.
    pub(crate) waits_for_others: bool,
    /// Callbacks a host has asked to run later, soonest first.
    ///
    /// The language has no timers, a host does. The engine keeps the list because a timer that
    /// comes due is a job like any other, and a turn is not over while one is still to come.
    pub(crate) timers: Timers,
    /// The number the next timer will be known by.
    pub(crate) next_timer: u64,
    /// How many timer callbacks threw since the host last asked ([`Engine::take_timer_failures`]).
    pub(crate) timer_failures: u32,
    /// What `Atomics.waitAsync` is waiting on.
    pub(crate) waiters: Vec<Waiter>,
    /// Set when a `notify` wakes one of [`Engine::waiters`], so they are looked over only when one
    /// may be due and not before every job.
    pub(crate) waiters_woken: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The earliest of [`Engine::waiters`]' deadlines, `None` where none has one.
    pub(crate) waiters_due: Option<crate::os::time::Instant>,
    /// Registries whose targets died and whose callback is owed a turn.
    ///
    /// Run at the next checkpoint, since the callback cannot run during a sweep.
    pub(crate) pending_cleanups: Vec<u32>,
    /// Weak collections a major found three quarters empty with nothing appended since the major
    /// before, whose tables are made smaller once the sweep is done ([`Engine::shrink_sparse_weak`]).
    pub(crate) sparse_weak: Vec<u32>,
    /// The weak collections the last major found three quarters empty, and how many entries each
    /// table had been given then. One given none since is idle, and its room goes back.
    ///
    /// A table refilled between majors keeps its run, so a cache of fresh keys does not rebuild.
    pub(crate) weak_seen_sparse: FxHashMap<u32, u32>,
    /// Whether a host has ever made an `[[IsHTMLDDA]]` object.
    ///
    /// A sticky flag for the fast paths compiled before the first one.
    pub(crate) has_html_dda: bool,
    /// The well-known symbols, which belong to the agent rather than to any realm.
    pub(crate) well_known: [SymbolId; crate::realm::WELL_KNOWN_COUNT],
    /// `Symbol.for`'s registry, one symbol per key, shared by every realm and never collected.
    ///
    /// Asking for the same key twice gives the same symbol, so the registry is a root. Keyed by the
    /// canonical string of the key, which is the symbol's description and lives as long as it.
    pub(crate) symbol_registry: FxHashMap<StringId, SymbolId>,
    /// The symbols [`Engine::symbol_registry`] took since the last collection, all a minor one
    /// reads of it, since what was there before is old and never leaves.
    pub(crate) registered_fresh: super::RootLog<SymbolId>,
    /// The private key each internal slot name lives under, made once and kept.
    pub(crate) internal_slots: FxHashMap<String, SymbolId>,
    /// The native function object that is running.
    ///
    /// A native captures nothing, so what it remembers is on its function object.
    pub(crate) running_native: ObjectId,
    /// What a `for await` step is handed when its generator answered before the body awaited.
    ///
    /// See `builtins::asyncgen::ask_for_await`. `NONE` outside that ask.
    pub(crate) answered_early: ObjectId,
    /// `new.target` while a native constructor runs.
    ///
    /// A native has no frame to read it from, and every built-in constructor takes its prototype
    /// from the target, so `class B extends Array {}` makes a `B`.
    pub(crate) native_new_target: Value,
    /// `this` while a native runs, which a trace names a built-in's frame by.
    pub(crate) native_this: Value,
    /// Whether a trace shows host functions' frames.
    pub(crate) api_frames: bool,
    /// Whether the host has named a function for traces ([`Engine::set_trace_name`]).
    pub(crate) trace_names: bool,
    /// What a trace needs that the frame stack does not say, see [`Stacks`].
    ///
    /// [`Stacks`]: crate::trace::Stacks
    pub(crate) stacks: crate::trace::Stacks,
    /// The head of the free list through `internals`.
    pub(crate) internal_free: u32,
    /// The strings object of each tagged template site, by code and constant.
    ///
    /// Kept only through reachable code, since the array's prototype would keep the code alive.
    pub(crate) template_objects: FxHashMap<(u32, u32), ObjectId>,
    /// How many objects have been allocated since the last collection.
    pub(crate) allocations: usize,
    /// How many were allocated before those, so a realm can tell what was made in its life.
    pub(crate) allocated_before: u64,
    /// How many the next collection waits for.
    pub(crate) gc_threshold: usize,
    /// How many more allocations the flushing cycle waits for (`--flush-young`).
    pub(super) flush_left: usize,
    /// Allocations made during the last cycle, which the next begins that much sooner for.
    ///
    /// At most [`CYCLE_ROOM`]. And how many objects the last major marked.
    pub(super) cycle_made: usize,
    pub(super) cycle_most: usize,
    /// The text made when the flushing cycle began ([`Strings::made`]), and how much it may make.
    ///
    /// [`Strings::made`]: crate::heap::string::Strings::made
    pub(super) cycle_text_from: usize,
    pub(super) cycle_text_most: usize,
    pub(super) last_marked: usize,
    /// The objects the last minor collection walked ([`WALKED_ALONE_MINOR`]).
    pub(super) last_minor_marked: usize,
    /// How often a major looked for what realms, wasm and templates reached.
    #[cfg(test)]
    pub(super) reached_rounds: u32,
    /// How many walks the values of weak tables' live keys took.
    #[cfg(test)]
    pub(super) weak_walks: u32,
    /// Whether a round finds the helpers never through, as on a machine that gives them no time.
    #[cfg(test)]
    pub(super) never_through: bool,
    /// Whether futile minors' major is flushes and a cycle in rounds (`--flush-young`).
    pub(super) flushing: bool,
    /// Whether cells were made old in place since the last major sweep ([`Engine::promote`]).
    ///
    /// Their lines are unmarked until one does, so the next collection is major.
    pub(super) made_old: bool,
    /// The last minor collection's time per unit allocated, which [`YOUNG_PAUSE`] bounds.
    pub(super) minor_nanos_per_unit: f64,
    pub(super) minor_fixed_nanos: f64,
    /// What the program is let allocate between two collections to spread their fixed costs.
    ///
    /// In units, what the last two minors agreed on, and what the last asked for alone
    /// ([`Engine::spread_young`]).
    pub(super) young_room: usize,
    pub(super) young_room_last: usize,
    /// The room of a young generation that follows what survives, in units ([`YOUNG_GROWS`]).
    ///
    /// Between `host::Config::young_start` and what the fixed rule gives. Not read where the
    /// start is zero.
    pub(super) young_now: usize,
    /// What the fixed rule gives, the room the counter's major is paced by ([`Engine::ticks`]).
    pub(super) young_fixed: usize,
    /// What was allocated since the major's count last moved, where the room follows.
    pub(super) young_owed: usize,
    /// The collections the counter's major counts, each a fixed room's allocation.
    ///
    /// Every collection where the floor is fixed, so the same number as `collections` there.
    pub(super) major_clock: u64,
    /// When the last collection began, the next measures the program's allocation rate from it.
    pub(super) collected_last: Option<crate::os::time::Instant>,
    /// The share of the last minor collection's allocations that died ([`YOUNG_GARBAGE`]).
    pub(super) young_died: f64,
    /// What the last major collection found live ([`MINOR_REACH`]).
    pub(super) major_live: usize,
    /// What asks for a major collection when the old set has grown ([`OldSetPacer`]).
    pub(super) pacer: OldSetPacer,
    /// What the last collections left live, which [`QUIET_MAJORS`] compares against.
    pub(crate) last_live: usize,
    pub(crate) major_settled: usize,
    pub(super) last_major: u64,
    /// Whether the counter's major was passed over at a period's end for little growth in bytes
    /// ([`OldSetPacer::grown_little`]).
    pub(super) major_owed: bool,
    /// The threshold a stress run pins, zero for none, the default.
    ///
    /// Otherwise the threshold grows with the live heap. `1` collects after every allocation.
    pub(super) gc_stress: usize,
    /// Whether nested functions compile at their first call, or eagerly with the program.
    pub(crate) lazy_compile: bool,
    /// Set when the threshold is passed. Acted on at the next safepoint.
    pub(crate) gc_pending: bool,
    /// When an idle gap last collected young garbage ([`Engine::idle_gap`]).
    pub(crate) idle_scavenged: Option<crate::os::time::Instant>,
    /// How many bytes of heap the engine may hold before it refuses to grow.
    ///
    /// Past it a program gets a catchable `RangeError`.
    pub(crate) heap_budget: usize,
    /// Whether the host set [`Engine::heap_budget`], and what it bounds.
    pub(crate) host_budget: crate::host::memory::HostBudget,
    /// Bytes asked for since the budget was last checked.
    ///
    /// The heap is walked only where [`Engine::note_bytes`] finds the growth could matter.
    pub(crate) uncounted_bytes: usize,
    /// What the last heap walk found, and the bytes [`Engine::note_bytes`] was told of since.
    pub(crate) walked_memory: usize,
    /// The buffers' bytes in [`Engine::walked_memory`], which no budget check counts.
    pub(crate) walked_buffers: usize,
    pub(super) noted_since_walk: usize,
    /// Whether the last collection left the heap over budget, so the next loop turn stops.
    ///
    /// Read at a loop's back edge, where the step limit is read.
    pub(crate) heap_full: bool,
    /// Whether a program was stopped for a full heap since the job walk last looked
    /// ([`Engine::heap_limit_error`]).
    ///
    /// A job that keeps allocating after it is told would otherwise have the collector find the
    /// heap full again for ever, so the walk ends the queue where the heap stayed full.
    pub(crate) heap_stopped: bool,
    /// How many collections have run, for the tests and for a memory report.
    pub(crate) collections: u64,
    /// The bytes made between the start and the last collection, in the cages' lines, for
    /// [`Engine::total_allocated_bytes`].
    ///
    /// [`Engine::total_allocated_bytes`]: crate::Engine::total_allocated_bytes
    pub(crate) bytes_made_before: u64,
    /// How many of those were major ones.
    pub(crate) majors: u64,
    /// The largest the heap and the resident set have been, measured at collections.
    ///
    /// So a report compares peaks with peaks rather than with the heap at exit.
    pub(crate) peak_heap: usize,
    /// Whether `ROCKJUMPER_GC_TRACE_PEAKS` asked for a line per collection.
    pub(super) heap_trace: bool,
    /// The syntax tree's arenas, handed in by the caller that has the tree.
    pub(super) tree_parts: Option<[usize; 9]>,
    /// How much machine stack the engine may use, shared by parser, compiler and interpreter.
    ///
    /// [`STACK_BUDGET`] at first. A host on a smaller thread lowers it.
    pub(crate) stack_budget: usize,
    /// How many units of the next source's first line belong to the host's wrapper.
    pub(crate) source_column_offset: u32,
    /// How many units at the next source's end close that wrapper.
    pub(crate) source_tail: u32,
    /// Where the next source starts in the file it reports positions for.
    pub(crate) source_start: (u32, u32),
    /// Where the next source compiled comes from (`crate::source::Origin`).
    pub(crate) source_origin: crate::source::Origin,
    /// Whether the host runs the microtask checkpoint ([`Engine::set_host_checkpoint`]).
    pub(crate) host_checkpoint: bool,
    /// Whether the microtask queue is being drained, so a job does not drain it again.
    pub(crate) draining: bool,
    /// The lowest machine stack address the engine may use, or zero for no limit.
    ///
    /// Kept here as well as in `rockjumper_syntax`, since a thread-local read on every call is
    /// costly.
    pub(crate) stack_floor: usize,
    /// The call depth at which the fast paths take the general path.
    ///
    /// [`Engine::max_call_depth`] itself, or zero while a profile is taken, since the general
    /// path is where a call looks for a sample (`host::profile`).
    pub(crate) call_gate: usize,
    /// The state of `Math.random`, seeded on first use.
    pub(crate) random_state: [u64; 2],
    /// How many steps have run, loop turns and the turns of built-ins' own loops, against an
    /// optional budget.
    pub(crate) steps: u64,
    /// The count of [`Self::steps`] where the budget runs out, or [`u64::MAX`] for none.
    ///
    /// Private, since it and [`Self::check_at`] are one invariant, both written by
    /// [`Engine::set_step_budget`].
    pub(crate) max_steps: u64,
    /// Whether the termination holding the engine is the step budget's ([`Engine::is_out_of_steps`]).
    pub(crate) out_of_steps: bool,
    /// The step count at which the interpreter's back edge leaves its fast path.
    ///
    /// The smallest of the budget, the next interrupt poll and the compiler's next look at the
    /// loop.
    pub(crate) check_at: u64,
    /// The same for a built-in's own loop ([`Engine::count_step`]), without the compiler's look.
    ///
    /// So a built-in cannot starve tiering.
    pub(crate) native_check_at: u64,
    /// How many times the interpreter has been re-entered from Rust.
    ///
    /// A native calling back into JavaScript uses machine stack, so this nesting is what would
    /// overflow.
    pub(crate) native_depth: usize,
    /// The arrays a `join` is inside, so one containing itself renders as nothing.
    pub(crate) joining: Vec<ObjectId>,

    // What the host owns, last since no hot path reads it. See `crate::host`.
    /// Values the host is holding across turns. A root, traced by every collection.
    pub(crate) handles: std::rc::Rc<crate::host::Handles>,
    /// The Rust closures behind the host's functions.
    pub(crate) host_closures: crate::host::native::Closures,
    /// The classes of the host's objects, and the deaths it is owed word of.
    pub(crate) host_classes: crate::host::class::Classes,
    /// The handle a host can stop this engine with, once it has asked for one.
    pub(crate) interrupt: Option<crate::host::Interrupt>,
    /// What to run when an interrupt is *requested* rather than a termination.
    pub(crate) on_interrupt: Option<crate::host::OnInterrupt>,
    /// Whether this engine was terminated and must run nothing until resumed.
    ///
    /// Read where an exception handler is looked for, which makes a termination uncatchable.
    pub(crate) terminating: bool,
    /// The evaluation being watched for side effects, where one runs ([`effects`]).
    ///
    /// [`effects`]: crate::effects
    pub(crate) effects: Option<Box<crate::effects::Watch>>,
    /// Whether a report places an error where it was made ([`Engine::set_report_where_made`]).
    pub(crate) report_where_made: bool,
    /// Whether a panic has crossed this engine, which no host may run again.
    ///
    /// A panic leaves the engine half-changed, so the host boundary ends the program and marks it
    /// (`host::native::trampoline`).
    pub(crate) dead: bool,
    /// Whether a missing module loader means the file system, as for a shell's engine.
    ///
    /// False for [`Engine::embedded`], so [`Engine::clear_module_loader`] cannot reopen the disk.
    pub(crate) reads_files: bool,
    /// Finalizers owed to the host, run at the next checkpoint ([`Finalize`]).
    ///
    /// [`Finalize`]: crate::host::Finalize
    pub(crate) pending_finalizers: Vec<PendingFinalizer>,
    /// What a host asked to be told about every promise, `None` until one is installed.
    pub(crate) on_promise: Option<crate::host::promise::OnPromise>,
    /// Counts each set and clear of [`Self::on_promise`], so a hook that changed it in its call
    /// is not put back.
    pub(crate) on_promise_changes: u32,
    /// The kinds of event [`Self::on_promise`] hears of, [`PromiseEvents`]' bits.
    ///
    /// [`PromiseEvents`]: crate::host::PromiseEvents
    pub(crate) on_promise_events: u8,
    /// The jobs of each realm with a queue of its own ([`Engine::give_own_jobs`]), waiting for
    /// its next run, as a V8 context's own microtask queue keeps them.
    pub(crate) own_jobs: Vec<(u32, std::collections::VecDeque<(Job, Value)>)>,
    /// What a host asked to be told about rejections nothing handled.
    pub(crate) on_rejection: Option<crate::host::promise::OnRejection>,
    /// What a refused structured clone throws, as the host set it ([`Engine::set_clone_refusal`]).
    pub(crate) clone_refusal: Option<crate::host::clone::HeldCloneRefusal>,
    /// Whether refused clones use the wire format's wording ([`Engine::set_v8_clone_wording`]).
    pub(crate) v8_clone_wording: bool,
    /// Whether private elements go on an object that takes no properties, as V8 puts them
    /// ([`Engine::set_v8_private_elements`]).
    pub(crate) v8_private_elements: bool,
    /// Whether each error owns its `stack` accessor, as V8's do ([`Engine::use_v8_error_stacks`]).
    pub(crate) v8_error_stacks: bool,
    /// Whether `stack` may be set to what is no string ([`Engine::let_stacks_take_any_value`]).
    pub(crate) any_stack: bool,
    /// How many bodies had their bytecode flushed, and how many were compiled again.
    pub(crate) bytecode_flushed: u64,
    /// The runtime call counts at the last reset (`%GetAndResetRuntimeCallStats`).
    pub(crate) call_counts_since: crate::host::natives::CallCounts,
    /// `ROCKJUMPER_GC_MEMORY_REPORT=peak`, the most the slabs held after a major collection so far.
    pub(super) memory_peak: usize,
    pub(crate) bytecode_recompiled: u64,
    /// Promises rejected this turn with nothing attached, awaiting the end of the checkpoint.
    ///
    /// A root, since the promise must survive to be reported. One handled since stays on it and
    /// the report passes it over, so handling a rejection costs no search.
    pub(crate) pending_rejections: super::RootLog<crate::host::promise::PendingRejection>,
    /// The report of the rejection the host is being told of now.
    pub(crate) report_in_hand: Option<crate::host::ErrorReport>,
    /// Promises whose rejection was reported, so a later handler can be reported too.
    ///
    /// Weak, since a promise nothing holds can gain no handler. A dead entry's id may name a newer
    /// object, so an entry counts only while its handle is live.
    pub(crate) reported_rejections: FxHashMap<ObjectId, crate::host::Weak>,
    /// How many reported rejections were live at the last prune, the next waits for twice that.
    pub(crate) reported_live: usize,
    /// The name and line table of each compiled source text ([`source`]).
    ///
    /// [`source`]: crate::source
    pub(crate) sources: crate::source::Sources,
    /// The names `bind` made, `"bound "` and a target's name, by that name ([`BOUND_NAMES`]).
    ///
    /// A printer binding each node kind's method in turn misses a single entry every time.
    pub(crate) bound_names: [(StringId, StringId); BOUND_NAMES],
    /// What the next source compiled will be called.
    pub(crate) source_name: String,
    /// Where an `eval` or a `Function` made the source being compiled ([`trace`]).
    ///
    /// [`trace`]: crate::trace
    pub(crate) source_eval_origin: Option<crate::source::EvalOrigin>,
    /// Set while an `import()` no script wrote is resolved, which has no referrer.
    pub(crate) import_without_referrer: bool,
    /// The debugger a host has attached, if one is. See [`host::debug`].
    ///
    /// Boxed and absent rather than empty, so a program nobody is debugging tests one pointer, and
    /// only at a statement marker, which such a program has none of.
    ///
    /// [`host::debug`]: crate::host::debug
    pub(crate) debug: Option<Box<crate::host::debug::Debug>>,
    /// How deep the stack was when the engine stopped, while it is stopped.
    ///
    /// Outside [`Debug`], which is taken out of the engine during a pause.
    ///
    /// [`Debug`]: crate::host::debug::Debug
    pub(crate) paused_frames: Option<usize>,
    /// The frame a debugger's `eval` runs in, until that `eval` starts running.
    pub(crate) eval_frame: Option<usize>,
    /// Functions whose `catch` only reports a throw as uncaught, which catch prediction skips.
    pub(crate) reporting_functions: Vec<crate::host::Persistent>,
    /// Whether this engine may turn text into code. See [`host::script`].
    ///
    /// [`host::script`]: crate::host::script
    pub(crate) code_generation: crate::host::CodeGeneration,
    /// The host's per-realm, per-text answer beside it (`crate::host::script::CodeGenerationHook`).
    pub(crate) code_generation_hook: Option<crate::host::script::CodeHook>,
    /// What an object handed to `eval` stands for, where the host says (`HostGetCodeForEval`).
    pub(crate) code_for_eval: Option<crate::host::script::CodeForEval>,
    /// Who answers `import`, or `None` for the file system ([`host::loader`]).
    ///
    /// An `Rc`, since a loader may import from inside its own answer.
    ///
    /// [`host::loader`]: crate::host::loader
    pub(crate) loader: Option<std::rc::Rc<dyn crate::host::ModuleLoader>>,
    /// What the host adds to `import.meta` ([`Engine::set_import_meta_hook`]).
    pub(crate) meta_hook: Option<crate::host::loader::ImportMetaHook>,
    /// What formats a stack before `Error.prepareStackTrace` ([`Engine::set_stack_trace_hook`]).
    pub(crate) stack_trace_hook: Option<crate::host::report::StackTraceHook>,
    /// Memory the host holds for the engine outside the heap ([`Engine::adjust_external_memory`]).
    pub(crate) external_bytes: usize,
    /// Bytes of buffers made since the last major collection ([`Engine::note_buffer_bytes`]).
    pub(crate) buffer_bytes: usize,
    /// And since the last collection of either kind.
    buffers_since: usize,
    /// What was made since the last major collection that only a major frees, as counted.
    unswept_bytes: usize,
    /// What the Wasm store made outside the heap, its memories, modules, instances and tables,
    /// counted since the engine began, for [`Engine::realm_gone`].
    pub(crate) wasm_ever: u64,
    /// And since the heap was last weighed against the budget for them.
    buffers_unweighed: usize,
    /// Layouts made for one object alone, as a dictionary's are ([`Engine::note_layout`]).
    pub(crate) layouts_made: u32,
    /// How many layouts there were after the last major, and which major that was.
    layouts_left: (usize, u64),
    pub(crate) buffer_limit: usize,
    /// The most bytes one buffer may be made with.
    pub(crate) buffer_allocation_limit: usize,
    /// How the engine was made to behave (`host::Config`), boxed and last.
    pub(crate) config: Box<crate::host::Config>,
    /// The profile being taken, where one is (`host::profile`), read at safepoints only.
    pub(crate) profiler: Option<Box<crate::host::profile::Profiler>>,
    /// Precise coverage, while it counts (`host::coverage`).
    pub(crate) coverage: Option<Box<crate::host::coverage::Coverage>>,
    /// How deep calls may nest, which the general paths throw at.
    pub(crate) max_call_depth: usize,
}

/// What [`Engine::enum_cache`] holds for a layout, the names a walk reads and their generation.
///
/// Only a walk reads the array, which keeps it alive.
pub(crate) struct EnumKeys {
    pub(crate) generation: u32,
    pub(crate) names: ObjectId,
    pub(crate) own_only: bool,
}

/// One finalizer the host is owed, and the data to hand it.
pub(crate) type PendingFinalizer = (
    Box<dyn FnOnce(&mut Engine, Box<dyn std::any::Any>)>,
    Option<Box<dyn std::any::Any>>,
);

/// One pattern in [`Engine::regexp_cache`], its flags and its place in [`Engine::patterns`].
pub(crate) type CompiledPattern = (rockjumper_syntax::regexp::Flags, u32);

/// How many allocations trigger the first collection, and the floor of every later threshold.
///
/// 22 MB in units of 88 bytes, so a minor collection's fixed costs are paid less often.
pub(super) const INITIAL_GC_THRESHOLD: usize = 256 * 1024;

/// The least heap budget the engine starts with, two gigabytes.
pub(super) const LEAST_HEAP_BUDGET: usize = 2 * 1024 * 1024 * 1024;

/// The heap budget unless the host says otherwise.
///
/// A quarter of the machine's memory, a program that fits a desktop browser's tab fitting here
/// too, never past [`HEAP_CEILING`] and, where the cage allows, never below [`LEAST_HEAP_BUDGET`].
///
/// [`HEAP_CEILING`]: crate::host::HEAP_CEILING
pub(super) fn default_heap_budget() -> usize {
    static HELD: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *HELD.get_or_init(|| heap_budget_for(crate::os::memory::physical()))
}

/// [`default_heap_budget`] on a machine of this much memory, or of memory it does not know.
fn heap_budget_for(physical: Option<u64>) -> usize {
    let quarter = physical.map_or(0, |bytes| usize::try_from(bytes / 4).unwrap_or(usize::MAX));
    // A small cage, as on wasm32, holds less than the least budget.
    let ceiling = crate::host::HEAP_CEILING;
    quarter.clamp(LEAST_HEAP_BUDGET.min(ceiling), ceiling)
}

/// How much a program may ask for between budget checks, which walk the arenas.
pub(super) const HEAP_CHECK_BYTES: usize = 4 * 1024 * 1024;

/// The least buffer bytes a major collection waits for.
pub(super) const BUFFER_SOFT_LIMIT: usize = 64 << 20;

/// The most buffer bytes made between two collections, a minor freeing those of objects that died
/// young.
///
/// A loop making short-lived typed arrays otherwise holds a major's worth of them.
pub(super) const BUFFER_YOUNG_STEP: usize = 8 << 20;

/// The most bytes made between two major collections of what only they free, compiled patterns
/// and the Wasm store's modules and instances ([`Engine::note_unswept_bytes`]).
const UNSWEPT_MAJOR_STEP: usize = 64 << 20;

/// The buffer bytes made between two weighings of the heap against the budget.
///
/// Weighing sums every heap's counters, too much for each small typed array.
const BUFFER_WEIGH_STEP: usize = 64 << 10;

/// How many live entries make weighing the heap worth it.
pub(super) const HEAP_CHECK_ENTRIES: usize = 1 << 16;

/// How many majors a heap goes unweighed where it is far from the budget.
pub(super) const WALK_EVERY: u64 = 8;

/// The phases [`Engine::gc_phases`] times, the seven of a collection and three around them.
pub(crate) const GC_PHASES: [&str; 10] = [
    "roots",
    "remembered",
    "marking",
    "weak",
    "sweep",
    "what the dead owned",
    "layouts and caches",
    "before",
    "budget",
    "after",
];

/// [`GC_PHASES`] by index in the order a collection runs them.
pub(crate) const GC_RUN_ORDER: [usize; GC_PHASES.len()] = [7, 0, 1, 2, 3, 4, 5, 6, 8, 9];

/// The most a program allocates between two collections, in bytes.
///
/// None by default, the pause is the rule (`host::Config::young_limit`, `ROCKJUMPER_GC_YOUNG_MB`).
pub(crate) const YOUNG_LIMIT: usize = usize::MAX;

/// The default machine stack budget, six megabytes of a main thread's eight.
pub(crate) const STACK_BUDGET: usize = 6 * 1024 * 1024;

/// The most garbage the young generation may hold (`host::Config::young_garbage`).
///
/// Without it a young generation of short-lived objects grows as large as the heap.
pub(crate) const YOUNG_GARBAGE: usize = 96 << 20;

/// The share of a minor's allocations that, kept, doubles a room that follows what survives.
///
/// An eighth. Survivors of a minor are made old, and a round's data caught alive by a room too
/// small is garbage the next major pays for (`host::Config::young_start`).
pub(crate) const YOUNG_GROWS: f64 = 0.125;

/// The share at or under which such a room halves.
///
/// A sixty-fourth, an eighth of [`YOUNG_GROWS`], so a room does not swing between two sizes.
pub(crate) const YOUNG_SHRINKS: f64 = 0.015_625;

/// The most [`Engine::spread_young`] asks for where the room follows what survives, in bytes.
///
/// Past what a cache holds every allocation is a miss, which costs more than a minor's fixed
/// costs save.
pub(crate) const YOUNG_CACHED: usize = 4 << 20;

/// The share of the time between two minors their fixed costs may take (`host::Config::young_fixed`).
///
/// The roots and the remembered set cost a minor the same however little was allocated since the
/// last. A program that fills the young generation faster than that is given more of it.
pub(crate) const YOUNG_FIXED: f64 = 0.01;

/// The longest a minor collection may take (`host::Config::young_pause`).
///
/// Bounding the pause rather than the size keeps cheap minors whole and stops a doubling young
/// generation where old garbage keeps young objects alive.
pub(crate) const YOUNG_PAUSE: std::time::Duration = std::time::Duration::from_millis(12);

/// How far the old set may grow, as a multiple of the last major's.
pub(crate) const OLD_FACTOR: f64 = 2.0;

/// And not less than this many bytes more.
///
/// So a program building its heap in its first moments is not stopped for a major that frees
/// next to nothing ([`OLD_FLOOR`]).
pub(crate) const OLD_HEADROOM: usize = 128 << 20;

/// The old set under which no minor is weighed against a major ([`OldSetPacer::minor_futile`]).
///
/// A major of less is too cheap for its fixed costs to be repaid. Its own measure, not the growth
/// rule's headroom, or a larger headroom would stop the rule for a heap it was made for.
pub(super) const FUTILE_FROM: usize = 32 << 20;

/// What a finished realm must have left in the old set for a collection between programs.
///
/// With a share of what was there before ([`Engine::realm_gone`]).
pub(super) const REALM_LEFT: usize = 8 << 20;

/// How many layouts of single objects are made between two looks at what a major would free.
const LAYOUTS_ASKED_EVERY: u32 = 4096;

/// The share of the time since the last major that the next may take.
pub(crate) const OLD_OVERHEAD: f64 = 0.04;

/// How far the old set may grow past the last major's, whatever the next costs.
pub(crate) const OLD_MOST: f64 = 4.0;

/// What the old set may always grow to.
pub(super) const OLD_FLOOR: usize = 128 << 20;

/// What asks for a major collection because the old set has grown ([`Engine::collect`]).
#[derive(Debug)]
pub(super) struct OldSetPacer {
    /// The old set the last major left, in bytes.
    pub(super) left: usize,
    /// When the last major ended. The engine's start before there is one.
    pub(super) ended: crate::os::time::Instant,
    /// Nanoseconds a major collection took per byte of heap, as the last one did.
    pub(super) nanos_per_byte: f64,
    /// How many majors it has asked for.
    pub(super) asked: u64,
    /// The share of young bytes the last minor collection kept, and the one before.
    ///
    /// A rate is what two in a row kept ([`OldSetPacer::kept_twice`]), so zero until two ran.
    pub(super) kept: f64,
    pub(super) kept_before: f64,
    /// The share of the old set's growth the later of the last two majors freed.
    pub(super) died: f64,
    /// Minors not run since the last that was ([`OldSetPacer::minor_futile`]).
    pub(super) skipped: u32,
    /// How often in a row the measuring minor kept as much ([`FUTILE_MOST`]).
    pub(super) confirmed: u32,
}

/// How many futile minors in a row are skipped before one measures the rate again.
pub(super) const FUTILE_MOST: u32 = 4;

impl OldSetPacer {
    pub(super) fn new() -> Self {
        // A guess, replaced by the first major's own.
        Self {
            left: 0,
            ended: crate::os::time::Instant::now(),
            nanos_per_byte: 0.3,
            asked: 0,
            kept: 0.0,
            kept_before: 0.0,
            died: 0.0,
            skipped: 0,
            confirmed: 0,
        }
    }

    /// The share of young bytes the minors keep, the lesser of the last two.
    ///
    /// One minor is no rate, as a program's first runs while it builds what it keeps.
    pub(super) fn kept_twice(&self) -> f64 {
        self.kept.min(self.kept_before)
    }

    /// The most the old set may grow to.
    pub(super) fn most(&self, config: &crate::host::Config) -> usize {
        ((self.left as f64 * config.old_most) as usize).max(OLD_FLOOR)
    }

    /// Whether the collection about to run should be major, its old set past the most.
    pub(super) fn past_most(&self, old: usize, young: usize, config: &crate::host::Config) -> bool {
        config.old_most > 0.0
            && old as f64 + self.kept_twice() * young as f64 >= self.most(config) as f64
    }

    /// Whether the next minor would free too little for what it marks.
    ///
    /// Weighs `(1 − kept) / kept` against the major at the limit, at most [`FUTILE_MOST`] in a row.
    pub(super) fn minor_futile(&mut self, config: &crate::host::Config) -> bool {
        let kept = self.kept_twice();
        if config.old_most <= 0.0 || self.left < FUTILE_FROM || kept <= 0.0 || self.measures() {
            return false;
        }
        let (left, most) = (self.left as f64, self.most(config) as f64);
        let live = left + (1.0 - self.died) * (most - left);
        let futile = (1.0 - kept) / kept * (most / left) < (most - live) / live;
        self.skipped += u32::from(futile);
        futile
    }

    /// Forgets what the minors kept, so the next minor runs and measures again.
    pub(super) fn forget_young_rates(&mut self) {
        self.kept = 0.0;
        self.kept_before = 0.0;
        self.skipped = 0;
        self.confirmed = 0;
    }

    /// Whether the next minor is the one run to measure the rate again.
    pub(super) fn measures(&self) -> bool {
        self.skipped >= FUTILE_MOST << self.confirmed.min(4)
    }

    /// A minor collection that kept `kept` of the `young` bytes it went through.
    pub(super) fn minor_done(&mut self, young: usize, kept: usize) {
        let measured = self.skipped > 0;
        self.skipped = 0;
        if young > 0 {
            let before = self.kept;
            self.kept_before = before;
            self.kept = (kept as f64 / young as f64).min(1.0);
            // The minor that measured again kept as much as the one before, the next waits longer.
            self.confirmed = if measured && self.kept >= before * 0.95 {
                self.confirmed + 1
            } else {
                0
            };
        }
    }

    /// Whether an old set of `old` bytes has grown by little since the last major.
    ///
    /// By no more than [`QUIET_BYTES`], where that major left [`QUIET_FROM`] or more.
    pub(super) fn grown_little(&self, old: usize) -> bool {
        self.left >= QUIET_FROM && old <= self.left.saturating_add(QUIET_BYTES)
    }

    /// Whether a major collection is called for with `old` bytes of old set.
    pub(super) fn wants_major(&self, old: usize, config: &crate::host::Config) -> bool {
        if self.past_most(old, 0, config) {
            return true;
        }
        let factor = config.old_factor;
        if factor <= 0.0
            || old < (self.left as f64 * factor) as usize
            || old < self.left.saturating_add(config.old_headroom)
        {
            return false;
        }
        let cost = self.nanos_per_byte * old as f64;
        cost <= config.old_overhead * self.ended.elapsed().as_nanos() as f64
    }

    /// A major that went through `before` bytes of heap in `took` and left `left`.
    pub(super) fn major_done(&mut self, before: usize, left: usize, took: std::time::Duration) {
        if before > self.left {
            self.died = (before.saturating_sub(left) as f64 / (before - self.left) as f64).min(1.0);
        }
        self.left = left;
        self.ended = crate::os::time::Instant::now();
        if before > 0 {
            self.nanos_per_byte = took.as_nanos() as f64 / before as f64;
        }
    }
}

/// How many dead bodies a collection lets go of ([`Engine::bury_some`]).
pub(super) const BURIED_AT_A_TIME: usize = 1024;

/// Why a major collection ran that a realm going asked for ([`Engine::realm_gone`]).
pub(super) const REALM_WENT: &str = "a realm went";

/// How many collections a major one comes round in.
///
/// A minor collection never frees an old object, so the old set only grows between majors. Too
/// large a number is a program that holds its garbage, too small is the cost minors exist to avoid.
pub(super) const MAJOR_EVERY: u64 = 8;

/// How full the heap has to be, relative to what survived, before the next collection.
///
/// Collecting when the heap has doubled since the last survivor count keeps the total work
/// proportional to the amount of live data rather than to the allocation rate.
pub(super) const GC_GROWTH_FACTOR: usize = 2;

/// How many counter periods a major may be skipped for while the old set holds.
///
/// The one that comes then marks an old set nothing says has changed, for what died in it without
/// its growing. A program that makes no old cell at all pays it for nothing, so it comes seldom.
pub(super) const QUIET_MAJORS: u64 = 12;

/// How far the old set may grow and still count as not grown.
pub(super) const QUIET_GROWTH: usize = 4096;

/// How far the old set may grow in bytes and its counter major still be passed over.
///
/// Such a major frees little for what it walks, and it is the longest pause of the work around
/// it. Past this much, what died spreads what the program reads over more memory than a major
/// costs.
pub(super) const QUIET_BYTES: usize = 32 << 20;

/// What the last major has to have left for [`QUIET_BYTES`] to pass the next one over.
///
/// A smaller old set is walked in no time, and freeing what died in it keeps what the program
/// makes next close together.
pub(super) const QUIET_FROM: usize = 4 << 20;

/// The share of what the last major marked, in hundredths, that has to be settled for the next
/// to be one in part ([`Settled`]).
///
/// Below it most of what lives is made anew between two majors, and a major in part walks nearly
/// what a whole one walks.
pub(super) const SETTLED_SHARE: usize = 50;

/// One block in this many is looked at to tell whether most of what a major marks is settled.
///
/// The marks of all of them are kept only once it says so, since the copy is what a major costs
/// a heap that is made anew between its majors.
pub(super) const SAMPLED: u32 = 16;

/// The old set, in bytes, from which marks are kept for majors in part ([`Settled`]).
///
/// Keeping them costs every major a copy of the mark maps, and a major of a small old set is
/// short as it is.
pub(super) const PARTIAL_FROM: usize = 8 << 20;

/// The share of the old set it may grow by between two counter majors.
pub(super) const QUIET_SHARE: f64 = 0.25;

/// How far past the last major's live set a minor may push the next threshold.
///
/// The marked set holds old garbage, so without it each minor doubles the threshold. This makes
/// minors more frequent only where the marked set has run away.
pub(super) const MINOR_REACH: usize = 48;

/// How large the marked set must be before the cap above binds.
pub(super) const CAP_ABOVE: usize = 1 << 21;

/// An engine that goes leaves no waiter behind.
///
/// `Atomics.waitAsync`'s waiter list is the process's, so a dropped engine's waits would swallow
/// notifies meant for live ones.
impl Drop for Engine {
    fn drop(&mut self) {
        // A CPU profile's thread stopped before anything it samples goes.
        self.profiler = None;
        self.report_jit_at_end();
        // Before the cages go, a marking on the helpers reads them (`engine::concurrent`).
        self.abandon_cycle();
        // And a sweep left for later, a dead cell's owner is told there, and no one is told after.
        self.finish_deferred_sweep();
        // Before any field goes, since the cage, the strings, the layouts and the bodies are
        // dropped ahead of the compiler's record, and the builder's thread may be reading them.
        self.jit_stop_graphs();
        let signals: Vec<_> = std::mem::take(&mut self.waiters)
            .into_iter()
            .map(|waiter| waiter.signal)
            .collect();
        crate::builtins::atomics::unpark_all(&signals);
    }
}

/// Objects and strings, timers, agent clusters, collections and memory reports.
impl Engine {
    /// A new engine with an empty realm, the caller populating the globals.
    ///
    /// # Panics
    /// Where the system refuses a cage's address space, as a process with many engines can meet.
    /// [`Engine::try_new`] reports it instead.
    #[must_use]
    pub(crate) fn bare() -> Self {
        Self::try_bare().expect("an engine's address space was refused")
    }

    /// The same, `None` where a cage's address space is refused.
    #[must_use]
    pub(crate) fn try_bare() -> Option<Self> {
        Self::try_bare_with(crate::host::Config::default())
    }

    /// The same, made to behave as `config` says (`host::Config`).
    #[must_use]
    pub(crate) fn try_bare_with(config: crate::host::Config) -> Option<Self> {
        crate::os::register_thread_floor();
        crate::heap::object::set_raw_doubles(config.raw_doubles);
        crate::heap::object::set_cow_literals(config.cow_literals);
        crate::heap::object::set_compact_records(config.compact_records);
        // Reads the environment once, for the diagnostic switches.
        crate::switches::arm();
        if config.trace_gc {
            crate::switches::trace_gc_on();
        }
        crate::regexp::cost::arm();
        // What the engine asks the system, it asks while it is made.
        crate::os::ask_ahead();
        // Starts the clock the reports measure a run against, here rather than at its first reader,
        // since a memory report asked at exit would otherwise measure nothing and divide by it.
        let _ = crate::switches::since_start();
        // And `ROCKJUMPER_GC_STRESS`, which collects wherever the engine allows one, what the
        // conformance runner uses to find a value a built-in held where the collector cannot see.
        let gc_stress = crate::switches::env("ROCKJUMPER_GC_STRESS")
            .and_then(|held| held.to_str().and_then(|text| text.parse().ok()))
            .unwrap_or(0);
        let mut engine = Self {
            objects: {
                // Records of many sizes, each saying its own in its first word, generated code's
                // too.
                let mut cells = crate::heap::cells::Cells::try_new()?;
                cells.set_sized_by(Object::SIZING);
                cells.set_classes();
                #[cfg(feature = "diagnostics")]
                cells
                    .cage_mut()
                    .set_field_payload_kind(crate::heap::field_payload::Kind::Objects);
                cells
            },
            strings: Strings::try_seeded(
                config
                    .hash_seed
                    .unwrap_or_else(crate::os::random::hash_seed),
            )?,
            shapes: Shapes::new(),
            gc_time: std::time::Duration::ZERO,
            gc_phases: [std::time::Duration::ZERO; GC_PHASES.len()],
            gc_marked: 0,
            gc_remembered: [0; 5],
            known: None,
            known_young: Box::default(),
            keyed_names: Box::default(),
            instances: None,
            instance_index: InstanceIndex::default(),
            instances_changed: 0,
            instances_copy: std::cell::RefCell::new(None),
            private_installs: Box::default(),
            untagged: [(ShapeId::NONE, 0); UNTAGGED],
            primitive_ways: [PrimitiveWay::EMPTY; PRIMITIVE_WAYS],
            creations: None,
            slack: FxHashMap::default(),
            census_peak: None,
            made: FxHashMap::default(),
            protos: 0,
            chain_specials: crate::ops::property::ChainSpecials::NONE,
            call_cache: vec![
                crate::vm::threaded::CallRecord::EMPTY;
                crate::vm::threaded::CALL_WAYS
            ]
            .into_boxed_slice(),
            call_epoch: 1,
            call_stamps: vec![(0, 1)],
            call_retired: 0,
            call_stamp_last: 1,
            symbols: Arena::new(),
            bigints: crate::heap::bigint::BigInts::try_new()?,
            wasm: None,
            scopes: {
                // Scopes of many sizes, each saying its own in its first word, generated code's
                // too.
                let mut cells = crate::heap::scope::Scopes::try_new()?;
                cells.set_sized_by(crate::heap::scope::Scope::SIZING);
                cells
            },
            aggregates: None,
            runs: crate::heap::runs::RunsHeap::try_new()?,
            watches: crate::heap::watch::WatchesHeap::new(),
            empty_scope_info: crate::heap::scope::ScopeInfo::empty(),
            scope_infos_held: Arena::new(),
            functions: Arena::new(),
            codes: Arena::new(),
            fresh_callees: std::cell::RefCell::new(Vec::new()),
            realm: Box::new(Realm::empty()),
            stack: vec![Value::UNDEFINED; 4096],
            stack_top: 0,
            array_iterator_keys: None,
            type_of_names: None,
            trap_names: None,
            turn_target: 0,
            threaded_entry: 0,
            compilation_cache: crate::compilation_cache::CompilationCache::default(),
            dynamic_functions: crate::compilation_cache::DynamicFunctions::default(),
            job_chain: 0,
            slow_frames: 0,
            frames: FrameStack::with_capacity(64),
            job_floor: 0,
            roots: Vec::new(),
            root_floor: 0,
            object_roots: Vec::new(),
            compiled_stack_top: 0,
            precise_frames: Vec::new(),
            realms_disposed: None,
            oom_census: false,
            jit: Box::new(crate::jit::Jit::new(&config)),
            interner: Interner::new(),
            regexp_cache: FxHashMap::default(),
            regexp_cache_old: FxHashMap::default(),
            enum_cache: FxHashMap::default(),
            name_epoch: 0,
            names_added: rustc_hash::FxHashSet::default(),
            enum_nothing: FxHashMap::default(),
            regexp_literals: FxHashMap::default(),
            young_literals: Vec::new(),
            eval_cache: Vec::new(),
            eval_seen: [(0, 0); 32],
            patterns: crate::regexp::Patterns::default(),
            regexp_scratch: None,
            regexp_prefix: None,
            split_cache: crate::builtins::split::SplitCache::default(),
            array_sites: FxHashMap::default(),
            shared_runs: Vec::new(),
            json_expected: crate::builtins::json::Expectations::default(),
            json_written: 0,
            json_plans: crate::builtins::json::Plans::default(),
            json_answers: Box::default(),
            regexp_code: rockjumper_jit::CodeArena::default(),
            scope_now: ScopeId::NONE,
            atom_strings: FxHashMap::default(),
            graveyard: Vec::new(),
            young_atoms: Vec::new(),
            young_templates: Vec::new(),
            printed: vec![StringId::NONE; PRINTED_INTEGERS + PRINTED_WORDS.len()]
                .into_boxed_slice(),
            number_strings: vec![
                rockjumper_jit::abi::NumberString {
                    bits: 0,
                    id: StringId::NONE.raw()
                };
                NUMBER_STRINGS
            ]
            .into_boxed_slice(),
            internals: Vec::new(),
            internal_owners: Vec::new(),
            view_index: crate::ops::internal::ViewIndex::default(),
            dirty_internals: Vec::new(),
            force_major: false,
            begin_after: None,
            major_why: "",
            was_why: "",
            was_major: false,
            was_part: false,
            internal_free: u32::MAX,
            native_new_target: Value::UNDEFINED,
            native_this: Value::UNDEFINED,
            api_frames: false,
            trace_names: false,
            stacks: crate::trace::Stacks::default(),
            answered_early: ObjectId::NONE,
            running_native: ObjectId::NONE,
            script_path: String::new(),
            time_zone: std::cell::Cell::new(None),
            date_cache: crate::builtins::date::DateCache::default(),
            modules: Vec::new(),
            free_modules: Vec::new(),
            link_answers: FxHashMap::default(),
            loading: crate::host::loading::Loading::default(),
            on_uncaught: None,
            thrown_at: None,
            cleanup_scheduler: None,
            cleanup_scheduled: false,
            native_caller_realm: 0,
            forwarded_incumbent: None,
            lazies: crate::host::lazy::Lazies::default(),
            on_heap_limit: None,
            last_major_pause: std::time::Duration::ZERO,
            incremental: Box::default(),
            // Not on `wasm32-unknown-unknown`, where no thread could notify a waiter and the only
            // clock is a browser main thread's, which may not block.
            can_block: !cfg!(all(target_family = "wasm", target_os = "unknown")),
            waiter_waker: None,
            realms: vec![Some(Box::new(Realm::empty()))],
            live_realms: Box::new(vec![0]),
            realm_lives: crate::host::realm::RealmLives::default(),
            realm_index: 0,
            async_evaluation_order: 0,
            has_html_dda: false,
            kept: rustc_hash::FxHashSet::default(),
            kept_fresh: super::RootLog::default(),
            waiters: Vec::new(),
            waiters_woken: std::sync::Arc::default(),
            waiters_due: None,
            cluster: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            cluster_run: 0,
            waits_for_others: false,
            timers: Timers::default(),
            timer_failures: 0,
            next_timer: 1,
            pending_cleanups: Vec::new(),
            sparse_weak: Vec::new(),
            weak_seen_sparse: FxHashMap::default(),
            well_known: [SymbolId::NONE; crate::realm::WELL_KNOWN_COUNT],
            symbol_registry: FxHashMap::default(),
            registered_fresh: super::RootLog::default(),
            internal_slots: FxHashMap::default(),
            pending: crate::vm::Pending::EMPTY,
            template_objects: FxHashMap::default(),
            allocations: 0,
            allocated_before: 0,
            gc_threshold: if gc_stress == 0 {
                // Under the host's bound from the first collection on, as every later one is, and
                // no more than its start where the room follows what survives.
                let unit = ALLOCATION_GRANULES as usize * crate::heap::cage::GRANULE;
                let first = match config.young_start {
                    0 => INITIAL_GC_THRESHOLD,
                    start => (start / unit).clamp(1, INITIAL_GC_THRESHOLD),
                };
                first.min((config.young_limit / unit).max(1))
            } else {
                gc_stress
            },
            flush_left: 0,
            cycle_made: 0,
            cycle_most: 0,
            cycle_text_from: 0,
            cycle_text_most: 0,
            last_marked: 0,
            last_minor_marked: 0,
            #[cfg(test)]
            reached_rounds: 0,
            #[cfg(test)]
            weak_walks: 0,
            #[cfg(test)]
            never_through: false,
            flushing: false,
            made_old: false,
            minor_nanos_per_unit: 0.0,
            minor_fixed_nanos: 0.0,
            young_room: 0,
            young_room_last: 0,
            young_now: (config.young_start
                / (ALLOCATION_GRANULES as usize * crate::heap::cage::GRANULE))
                .max(1),
            young_fixed: INITIAL_GC_THRESHOLD,
            young_owed: 0,
            major_clock: 0,
            collected_last: None,
            young_died: 0.0,
            major_live: 0,
            pacer: OldSetPacer::new(),
            last_live: 0,
            major_settled: 0,
            last_major: 0,
            major_owed: false,
            peak_heap: 0,
            heap_trace: crate::switches::env("ROCKJUMPER_GC_TRACE_PEAKS").is_some(),
            tree_parts: None,
            heap_budget: default_heap_budget(),
            host_budget: crate::host::memory::HostBudget::None,
            uncounted_bytes: 0,
            walked_memory: 0,
            walked_buffers: 0,
            noted_since_walk: 0,
            heap_full: false,
            heap_stopped: false,
            gc_stress,
            lazy_compile: !config.eager_bytecode,
            gc_pending: false,
            idle_scavenged: None,
            collections: 0,
            bytes_made_before: 0,
            majors: 0,
            stack_budget: STACK_BUDGET,
            source_column_offset: 0,
            source_tail: 0,
            source_start: (0, 0),
            source_origin: crate::source::Origin {
                host: 0,
                muted: false,
            },
            // The engine keeps the checkpoint until a host asks for it.
            host_checkpoint: false,
            draining: false,
            stack_floor: 0,
            call_gate: 12_000,
            max_call_depth: 12_000,
            random_state: [0; 2],
            steps: 0,
            max_steps: u64::MAX,
            out_of_steps: false,
            // No interrupt armed, so the only reason to leave the fast path is the budget itself.
            // The new compiler looks at loops every `LOOP_POLL` back edges from the start.
            check_at: if config.jit {
                crate::jit::LOOP_POLL
            } else {
                u64::MAX
            },
            native_check_at: u64::MAX,
            native_depth: 0,
            joining: Vec::new(),
            handles: std::rc::Rc::default(),
            host_closures: crate::host::native::Closures::new(),
            host_classes: crate::host::class::Classes::default(),
            interrupt: None,
            on_interrupt: None,
            profiler: None,
            coverage: None,
            terminating: false,
            effects: None,
            report_where_made: false,
            dead: false,
            reads_files: true,
            pending_finalizers: Vec::new(),
            loader: None,
            meta_hook: None,
            stack_trace_hook: None,
            sources: crate::source::Sources::default(),
            bound_names: [(StringId::NONE, StringId::NONE); BOUND_NAMES],
            source_name: String::new(),
            source_eval_origin: None,
            import_without_referrer: false,
            code_generation: crate::host::CodeGeneration::Allowed,
            code_generation_hook: None,
            code_for_eval: None,
            debug: None,
            paused_frames: None,
            eval_frame: None,
            reporting_functions: Vec::new(),
            on_promise: None,
            on_promise_changes: 0,
            on_promise_events: 0,
            own_jobs: Vec::new(),
            on_rejection: None,
            clone_refusal: None,
            v8_clone_wording: false,
            v8_private_elements: false,
            v8_error_stacks: false,
            any_stack: false,
            bytecode_flushed: 0,
            call_counts_since: crate::host::natives::CallCounts::default(),
            memory_peak: 0,
            bytecode_recompiled: 0,
            pending_rejections: super::RootLog::default(),
            report_in_hand: None,
            reported_rejections: FxHashMap::default(),
            reported_live: 0,
            external_bytes: 0,
            buffer_bytes: 0,
            buffers_since: 0,
            unswept_bytes: 0,
            wasm_ever: 0,
            buffers_unweighed: 0,
            layouts_made: 0,
            layouts_left: (0, 0),
            buffer_limit: BUFFER_SOFT_LIMIT,
            buffer_allocation_limit: usize::try_from(crate::builtins::typed::MOST_BUFFER_BYTES)
                .unwrap_or(usize::MAX),
            // Last, the settings above were read from it.
            config: Box::new(config),
        };
        // An object finds its runs from its own cage's header.
        let runs = engine.runs.pointer();
        engine.objects.set_runs(runs);
        let ahead = touch_ahead_asked().unwrap_or(engine.config.touch_ahead);
        engine.each_cage(|cage| cage.set_touch_ahead(ahead));
        // And a watched object fires its registry from its own address.
        let watches = engine.watches.pointer();
        engine.objects.set_watches(watches);
        // And a widened field or a layout left invalidates what compiled code relied on of it.
        engine.shapes.attach(watches);
        Some(engine)
    }

    /// A fresh object of `shape`, its slots `undefined`, written whole before anything sees it.
    pub(crate) fn alloc_object(&mut self, shape: ShapeId, data: ObjectData) -> ObjectId {
        self.alloc_object_filled(shape, data, 0)
    }

    /// The same, its first `empty` slots the empty value, for an object literal's record.
    #[inline(always)]
    pub(crate) fn alloc_object_filled(
        &mut self,
        shape: ShapeId,
        data: ObjectData,
        empty: u8,
    ) -> ObjectId {
        let capacity = self.shapes.get(shape).capacity;
        self.alloc_object_with(shape, capacity, data, empty)
    }

    /// The same where the caller knows the record's size, saving the layout lookup.
    #[inline(always)]
    pub(crate) fn alloc_object_with(
        &mut self,
        shape: ShapeId,
        capacity: rockjumper_jit::layout::Capacity,
        data: ObjectData,
        empty: u8,
    ) -> ObjectId {
        // The one way a layout of arrays could come to anything else, handed to it here.
        debug_assert_eq!(
            self.shapes.get(shape).array(),
            matches!(data, ObjectData::Array { .. }),
            "a layout of arrays is an array's alone"
        );
        let owns = data.owns();
        let window = rockjumper_jit::layout::window_of_record(capacity) as usize;
        let (object, address) = self.objects.alloc_raw_in(window, capacity.granules());
        // SAFETY: a fresh cell of the record's size, aligned to a granule, which nothing reads
        // before this returns.
        unsafe { Object::write_filled(address, shape, capacity, data, empty) };
        if owns {
            self.objects.own(object);
        }
        // Charged by the hole, not the object, since a hole is taken whole by this or by generated
        // code. The runs' holes are charged here too, an object being what a run is grown for.
        if self.objects.owes() || self.runs.with(|runs| runs.owes()) {
            self.charge_made(object);
        }
        object
    }

    /// The same, with room for `slots` values, those past the record in a run.
    pub(crate) fn alloc_object_sized(
        &mut self,
        shape: ShapeId,
        data: ObjectData,
        slots: usize,
    ) -> ObjectId {
        let made = self.alloc_object(shape, data);
        let held = self.objects.get_mut(made);
        if slots > held.slots().capacity() {
            held.slots_mut().resize(slots, Value::UNDEFINED);
        }
        made
    }

    /// The compact WebAssembly cells, which [`Engine::make_aggregates`] made before the first, when
    /// the module making them was instantiated or a host asked for one with none.
    pub(crate) fn aggregates_mut(&mut self) -> &mut crate::heap::aggregate::Aggregates {
        self.aggregates
            .as_deref_mut()
            .expect("an instance's structs and arrays have their cage")
    }

    /// The compact WebAssembly cells, their cage made at the first, `None` where the system
    /// refuses its address space.
    pub(crate) fn make_aggregates(&mut self) -> Option<&mut crate::heap::aggregate::Aggregates> {
        if self.aggregates.is_none() {
            // Compiled code bumps its cells as it does objects, a window a size, each cell saying
            // its own size in its first word.
            let mut cells = crate::heap::aggregate::Aggregates::try_new()?;
            cells.set_sized_by(crate::heap::aggregate::Aggregate::SIZING);
            cells.set_classes();
            self.abandon_cycle();
            self.aggregates = Some(Box::new(cells));
        }
        self.aggregates.as_deref_mut()
    }

    /// Charges the collection trigger for the cage granules taken since ([`ALLOCATION_GRANULES`]).
    #[cold]
    pub(crate) fn charge_objects(&mut self) {
        let granules = self.objects.charge_granules()
            + self.runs.with(crate::heap::runs::Runs::charge)
            + self.scopes.charge_granules()
            + self
                .aggregates
                .as_deref_mut()
                .map_or(0, crate::heap::cells::Cells::charge_granules);
        self.note_allocations((granules / ALLOCATION_GRANULES) as usize);
        // A cell sampled for the heap profiler is placed by the stack it was asked for on.
        if self.incremental.sampler.is_some() {
            self.take_heap_samples();
        }
        // A watched evaluation is told of every object and scope it makes, each of which comes
        // through here once the two cages owe at each, see `crate::effects`.
        if self.effects.is_some() {
            self.objects.rearm();
            self.scopes.rearm();
        }
    }

    /// [`Engine::charge_objects`] for an object a watched evaluation may write (`crate::effects`).
    #[cold]
    pub(super) fn charge_made(&mut self, object: ObjectId) {
        self.charge_objects();
        if let Some(watch) = self.effects.as_deref_mut() {
            watch.made_object(object);
        }
    }

    /// Charges the run holes an array grew into, which the counter would not see.
    #[inline]
    pub(crate) fn charge_runs(&mut self) {
        if self.runs.with(|runs| runs.owes()) {
            self.charge_objects();
        }
    }

    /// The layout every array the engine makes is made under.
    #[inline]
    pub(crate) fn array_shape(&mut self) -> ShapeId {
        let held = self.realm.array_shape;
        if held.is_some() {
            return held;
        }
        // Kept once `Array.prototype` is there, the realm's own making makes arrays before it.
        let prototype = self.realm.array_prototype;
        self.note_prototype(prototype);
        let shape = self
            .shapes
            .array_root_for(prototype, crate::heap::object::capacity::ARRAY);
        if prototype.is_some() {
            self.realm.array_shape = shape;
        }
        shape
    }

    /// The empty layout for objects with this prototype, noting that the prototype is one.
    ///
    /// Every object gets its prototype here, so [`Object::prototype`] is complete for
    /// `learn_inherited`.
    pub(crate) fn root_shape(
        &mut self,
        proto: ObjectId,
        capacity: rockjumper_jit::layout::Capacity,
    ) -> ShapeId {
        self.note_prototype(proto);
        self.shapes.root_for(proto, capacity)
    }

    /// Notes that objects are about to have `proto` as their prototype.
    ///
    /// Marked and watched, a prototype getting a layout of its own (`heap::watch`).
    pub(crate) fn note_prototype(&mut self, proto: ObjectId) {
        if proto.is_none() {
            return;
        }
        let held = self.objects.get(proto);
        if !held.prototype() || !held.watched() {
            self.objects.get_mut(proto).set_prototype();
            self.watch(proto);
        }
    }

    /// The unchecked half of [`Api::new_object`](crate::Api::new_object).
    pub(crate) fn new_object(&mut self, proto: ObjectId) -> ObjectId {
        self.new_object_holding(proto, crate::heap::object::capacity::ORDINARY)
    }

    /// A plain object with room in its record for `capacity` properties.
    pub(crate) fn new_object_holding(
        &mut self,
        proto: ObjectId,
        capacity: rockjumper_jit::layout::Capacity,
    ) -> ObjectId {
        let shape = self.root_shape(proto, capacity);
        self.alloc_object(shape, ObjectData::ORDINARY)
    }

    /// The creation table slot of a constructor, whose record makes its receiver.
    ///
    /// Only for an own data `prototype` holding an object, compiled code computes the same.
    pub(super) fn creation_probe(constructor: ObjectId) -> usize {
        use rockjumper_jit::layout as contract;
        ((u64::from(constructor.raw()).wrapping_mul(contract::CREATION_HASH)
            >> contract::CREATION_SHIFT) as usize)
            % CREATIONS_SIZE
    }

    /// The `instanceof` table as a compile request reads it, one copy shared by every request
    /// until the table changes.
    pub(crate) fn instances_shared(&self) -> Option<std::sync::Arc<InstanceCopy>> {
        let table = self.instances.as_ref()?;
        let mut held = self.instances_copy.borrow_mut();
        if let Some((at, copy)) = &*held
            && *at == self.instances_changed
        {
            return Some(std::sync::Arc::clone(copy));
        }
        // The records the index places, the only ones a build reads, in a table of their own with
        // the index numbered to it, not the whole table, which changes with every new answer.
        let mut records = Vec::with_capacity(
            self.instance_index
                .values()
                .map(smallvec::SmallVec::len)
                .sum(),
        );
        let index = self
            .instance_index
            .iter()
            .map(|(&constructor, positions)| {
                let placed = positions
                    .iter()
                    .filter_map(|&at| {
                        records.push(*table.get(at as usize)?);
                        u32::try_from(records.len() - 1).ok()
                    })
                    .collect();
                (constructor, placed)
            })
            .collect();
        let copy = std::sync::Arc::new(InstanceCopy {
            table: records.into_boxed_slice(),
            index,
        });
        *held = Some((self.instances_changed, std::sync::Arc::clone(&copy)));
        Some(copy)
    }

    /// The `instanceof` table's address, made now where it was not yet, compiled code reads it.
    pub(crate) fn instances_address(&mut self) -> usize {
        let table = self.instances.get_or_insert_with(Instance::empty_table);
        table.as_ptr() as usize
    }

    /// The creation table's address, made now if needed, for compiled code's `new`.
    pub(crate) fn creations_address(&mut self) -> usize {
        let table = self
            .creations
            .get_or_insert_with(|| Box::new([Creation::EMPTY; CREATIONS_SIZE]));
        table.as_ptr() as usize
    }

    /// The object `new` of `constructor` makes, or `None` where its `prototype` is no own object.
    ///
    /// From the creation table, or [`Engine::construct_tracked`], where first instances are sized.
    pub(crate) fn new_constructor_object(&mut self, constructor: ObjectId) -> Option<ObjectId> {
        self.new_instance_of(constructor, crate::heap::object::compact_records())
    }

    /// The object a built-in constructor makes for `new.target`, in a full record.
    pub(crate) fn new_object_for_builtin(&mut self, constructor: ObjectId) -> Option<ObjectId> {
        self.new_instance_of(constructor, false)
    }

    /// [`Engine::new_constructor_object`] in a record of the form asked for.
    pub(super) fn new_instance_of(
        &mut self,
        constructor: ObjectId,
        compact: bool,
    ) -> Option<ObjectId> {
        let probe = Self::creation_probe(constructor);
        let entry = self
            .creations
            .as_ref()
            .map_or(Creation::EMPTY, |table| table[probe]);
        let target = self.objects.get(constructor);
        if entry.constructor == constructor
            && entry.constructor_shape == target.shape
            && entry.compact() == compact
            && target.slot(entry.prototype_slot) == Value::object(entry.prototype.raw())
        {
            return Some(self.alloc_object(entry.shape, ObjectData::ORDINARY));
        }
        self.construct_tracked(constructor, probe, compact)
    }

    /// Where a constructor's `prototype` is and what it holds.
    pub(crate) fn prototype_of_constructor(
        &self,
        constructor: ObjectId,
    ) -> Option<(ShapeId, u32, ObjectId)> {
        let target = self.objects.get(constructor);
        if !matches!(*target.data(), ObjectData::Function { .. }) {
            return None;
        }
        let location = self
            .shapes
            .lookup(target.shape, self.realm.keys.prototype)?;
        if !location.attributes.is_direct_data() {
            return None;
        }
        let prototype = target.slot(location.slot);
        prototype.is_object().then(|| {
            (
                target.shape,
                location.slot,
                ObjectId::from_raw(prototype.as_handle()),
            )
        })
    }

    /// Whether `constructor.prototype` can never change, as every class's.
    ///
    /// No check of it is then needed.
    pub(crate) fn prototype_is_fixed(&self, constructor: ObjectId) -> bool {
        let target = self.objects.get(constructor);
        matches!(*target.data(), ObjectData::Function { .. })
            && self
                .shapes
                .lookup(target.shape, self.realm.keys.prototype)
                .is_some_and(|location| {
                    location.attributes.is_direct_data()
                        && !location.attributes.is_writable()
                        && !location.attributes.is_configurable()
                })
    }

    /// What a construct of this callee makes, once its instances' size is settled ([`Slack`]).
    ///
    /// For a compilation to bake and check without learning anything.
    pub(crate) fn creation_of(
        &self,
        constructor: ObjectId,
    ) -> Option<(ShapeId, u32, ObjectId, ShapeId)> {
        let (constructor_shape, slot, prototype) = self.prototype_of_constructor(constructor)?;
        let settled = |compact| {
            self.slack
                .get(&(prototype, compact))
                .filter(|slack| slack.left == 0)
                .map(|slack| slack.root)
        };
        let root = settled(crate::heap::object::compact_records()).or_else(|| settled(false))?;
        Some((constructor_shape, slot, prototype, root))
    }

    /// [`Engine::creation_of`] for a `new` whose object this constructor's layout does not make.
    ///
    /// A derived class, or a constructor-less chain ending at a built-in.
    pub(crate) fn creation_facts_of(
        &self,
        constructor: ObjectId,
    ) -> Option<(ShapeId, u32, ObjectId, ShapeId)> {
        let (constructor_shape, slot, prototype) = self.prototype_of_constructor(constructor)?;
        // Whichever form is settled, a chain whose base is bytecode makes them compact, one whose
        // base is a built-in full.
        let settled = |compact| {
            self.slack
                .get(&(prototype, compact))
                .filter(|slack| slack.left == 0)
                .map(|slack| slack.root)
        };
        let shape = settled(crate::heap::object::compact_records())
            .or_else(|| settled(false))
            .unwrap_or(ShapeId::NONE);
        Some((constructor_shape, slot, prototype, shape))
    }

    /// `new` of a constructor the creation table has no answer for.
    ///
    /// The instance made under its prototype's root, and the table taught once the size is settled.
    #[cold]
    pub(super) fn construct_tracked(
        &mut self,
        constructor: ObjectId,
        probe: usize,
        compact: bool,
    ) -> Option<ObjectId> {
        let (constructor_shape, prototype_slot, prototype) =
            self.prototype_of_constructor(constructor)?;
        let root = self.instance_root(constructor, prototype, compact);
        let object = self.alloc_object(root, ObjectData::ORDINARY);
        let slack = self
            .slack
            .get_mut(&(prototype, compact))
            .expect("made by `instance_root`");
        if slack.left == 0 {
            let capacity = self.shapes.get(root).capacity;
            let table = self
                .creations
                .get_or_insert_with(|| Box::new([Creation::EMPTY; CREATIONS_SIZE]));
            table[probe] = Creation::of(
                constructor,
                constructor_shape,
                prototype_slot,
                prototype,
                root,
                capacity,
            );
            return Some(object);
        }
        slack.made.push(object);
        slack.left -= 1;
        if slack.left == 0 {
            self.settle_instances((prototype, compact));
        }
        Some(object)
    }

    /// The root a prototype's instances start at, made with room to spare ([`Slack`]).
    pub(super) fn instance_root(
        &mut self,
        constructor: ObjectId,
        prototype: ObjectId,
        compact: bool,
    ) -> ShapeId {
        if let Some(slack) = self.slack.get(&(prototype, compact)) {
            return slack.root;
        }
        self.note_prototype(prototype);
        // A constructor that adds nothing itself likely has properties added later.
        let expected = self.expected_properties(constructor).max(2) + SLACK;
        let capacity = u8::try_from(expected)
            .unwrap_or(u8::MAX)
            .min(crate::heap::object::capacity::MOST);
        let capacity = if compact {
            rockjumper_jit::layout::Capacity::compact(capacity)
        } else {
            rockjumper_jit::layout::Capacity::full(capacity)
        };
        let root = self.shapes.fresh_root(prototype, capacity);
        self.note_maker(root, constructor);
        self.slack.insert(
            (prototype, compact),
            Slack {
                root,
                left: SLACK_CONSTRUCTIONS,
                made: Vec::new(),
            },
        );
        root
    }

    /// Notes a base constructor as the maker of a fresh instance root, as a V8 map keeps one.
    fn note_maker(&mut self, root: ShapeId, constructor: ObjectId) {
        let ObjectData::Function { state, .. } = *self.objects.get(constructor).data() else {
            return;
        };
        let kind = self.functions.get(state).constructor;
        if !matches!(
            kind,
            crate::function::ConstructorKind::Base | crate::function::ConstructorKind::ClassBase
        ) {
            return;
        }
        let name = self
            .data_name(constructor)
            .unwrap_or_else(|| self.function_debug_name(constructor));
        self.shapes.note_made_by(root, constructor, name.into());
    }

    /// What `constructor` puts on `this`.
    pub(super) fn expected_properties(&mut self, constructor: ObjectId) -> u32 {
        let mut expected = 0u32;
        let mut current = constructor;
        // As far as the chain is functions. A class hierarchy is never this deep.
        for _ in 0..64 {
            let ObjectData::Function { state, .. } = *self.objects.get(current).data() else {
                break;
            };
            let held = self.functions.get(state);
            let (initializer, fields) = (held.initializer, held.fields);
            for code in [self.code_of(current), self.code_of(initializer)]
                .into_iter()
                .flatten()
            {
                if self.compile_lazy(code).is_ok() {
                    expected += u32::from(self.codes.get(code).expected_properties);
                }
            }
            // A private method or accessor, or a computed field's key, four words each.
            if fields.is_some()
                && let ObjectData::Array { length } = *self.objects.get(fields).data()
            {
                expected += length / 4;
            }
            current = self.ordinary_prototype_of(current);
            if current.is_none() {
                break;
            }
        }
        expected
    }

    /// The body of a function of bytecode, where `function` is one.
    pub(super) fn code_of(&self, function: ObjectId) -> Option<CodeId> {
        if function.is_none() {
            return None;
        }
        let ObjectData::Function { state, .. } = *self.objects.get(function).data() else {
            return None;
        };
        match self.functions.get(state).kind {
            FunctionKind::Js { code, .. } => Some(code),
            _ => None,
        }
    }

    /// The instances' size, settled.
    ///
    /// Every layout of the root's tree holds the most any uses, and the records made shrink in
    /// place.
    pub(super) fn settle_instances(&mut self, key: (ObjectId, bool)) {
        let Some(slack) = self.slack.get(&key) else {
            return;
        };
        let root = slack.root;
        let before = self.shapes.get(root).capacity;
        let tree = self.shapes.tree(root);
        let used = tree
            .iter()
            .map(|&shape| self.shapes.get(shape).slot_count)
            .max()
            .unwrap_or(0);
        let slack = self.slack.get_mut(&key).expect("asked above");
        if used == 0 && slack.made.len() < usize::from(SLACK_PATIENCE) {
            slack.left = 1;
            return;
        }
        slack.left = 0;
        let made = std::mem::take(&mut slack.made);
        let settled = before.with_slots(u8::try_from(used).unwrap_or(u8::MAX).min(before.slots()));
        if settled == before {
            return;
        }
        // Their holes walked first, since a walk of a hole reads each cell's size from it and would
        // cross a record that shrank.
        self.objects.note_holes_holding(made.iter().copied());
        let in_tree: rustc_hash::FxHashSet<ShapeId> = tree.iter().copied().collect();
        for object in made {
            // A handle of one that died may name another object since. Only a record of the tree
            // still its size shrinks.
            let Some(held) = self.objects.try_get(object) else {
                continue;
            };
            if held.capacity() != before || !in_tree.contains(&held.shape) {
                continue;
            }
            self.objects.get_mut(object).shrink(settled.slots());
        }
        for shape in tree {
            self.shapes.set_capacity(shape, settled);
        }
    }

    /// A plain object with the realm's `Object.prototype`.
    pub fn new_ordinary_object(&mut self) -> ObjectId {
        let proto = self.realm.object_prototype;
        self.new_object(proto)
    }

    /// `{}`, a plain object in a compact record, as `NewObject` makes it.
    pub(crate) fn new_literal_object(&mut self) -> ObjectId {
        let proto = self.realm.object_prototype;
        self.new_object_holding(
            proto,
            crate::heap::object::capacity::plain(crate::heap::object::capacity::ORDINARY.slots()),
        )
    }

    /// The unchecked half of [`Api::new_array`](crate::Api::new_array).
    pub(crate) fn new_array(&mut self, values: Vec<Value>) -> ObjectId {
        self.new_array_holding(values, crate::heap::object::capacity::ARRAY)
    }

    /// The same, with room in its record for `capacity` own properties.
    pub(crate) fn new_array_holding(
        &mut self,
        values: Vec<Value>,
        capacity: rockjumper_jit::layout::Capacity,
    ) -> ObjectId {
        let shape = if capacity == crate::heap::object::capacity::ARRAY {
            self.array_shape()
        } else {
            let prototype = self.realm.array_prototype;
            self.note_prototype(prototype);
            self.shapes.array_root_for(prototype, capacity)
        };
        let length = values.len() as u32;
        // Placed first, its run is a cell of the runs' cage, which it finds from its own address.
        let made = self.alloc_object(shape, ObjectData::Array { length });
        self.objects.get_mut(made).install_dense(values);
        made
    }

    /// An empty array literal at `pc` of `code`, of its site's kind and room.
    ///
    /// As [`Engine::new_array_at_site`] makes a `new Array(n)` ([`Code::room_at`]).
    pub(crate) fn new_literal_at_site(
        &mut self,
        code: &Code,
        pc: u32,
        capacity: usize,
    ) -> ObjectId {
        use crate::heap::object::kind;
        if !crate::heap::object::raw_doubles() {
            return self.new_array_with_room(capacity);
        }
        let site = (std::ptr::from_ref(code) as usize, pc);
        if let Some(&last) = self.array_sites.get(&site)
            && let Some(made) = self.objects.try_get(last)
            && kind::is_dense(made.elements_kind())
        {
            code.note_dense_at(pc, kind::classes(made.elements_kind()));
            code.note_room_at(pc, made.dense_len());
        }
        let array = self.new_array_with_room(capacity.max(code.room_at(pc)));
        let classes = code.dense_kind_at(pc);
        if classes & kind::DOUBLE_CLASS != 0 && classes & kind::VALUE_CLASS == 0 {
            self.objects.get_mut(array).adopt_kind(kind::PACKED_DOUBLE);
        }
        self.array_sites.insert(site, array);
        array
    }

    pub(crate) fn new_array_with_room(&mut self, capacity: usize) -> ObjectId {
        let shape = self.array_shape();
        let made = self.alloc_object(shape, ObjectData::Array { length: 0 });
        self.objects.get_mut(made).install_dense_copy(
            &[],
            capacity,
            crate::heap::object::kind::PACKED_SMI,
        );
        made
    }

    /// An array of what `values` yields, under a kind the caller knows admits them.
    pub(crate) fn new_array_from(
        &mut self,
        values: impl ExactSizeIterator<Item = Value>,
        of: u8,
    ) -> ObjectId {
        let shape = self.array_shape();
        let length = values.len() as u32;
        let made = self.alloc_object(shape, ObjectData::Array { length });
        self.objects.get_mut(made).install_dense_from(values, of);
        made
    }

    /// An array of a copy of `values`, under a kind the caller knows admits them.
    pub(crate) fn new_array_of_slice(&mut self, values: &[Value], of: u8) -> ObjectId {
        let shape = self.array_shape();
        let made = self.alloc_object(
            shape,
            ObjectData::Array {
                length: values.len() as u32,
            },
        );
        self.objects
            .get_mut(made)
            .install_dense_copy(values, values.len(), of);
        made
    }

    /// An array of the few values the caller has, such as an entry's `[key, value]`.
    pub(crate) fn new_array_of_values<const N: usize>(&mut self, values: [Value; N]) -> ObjectId {
        let of = crate::heap::object::kind::of_all(&values);
        self.new_array_from(values.into_iter(), of)
    }

    /// An array of values none of which is a number, names or pieces of a string, its kind known
    /// without a look at each one. An empty one is made as any empty array is.
    pub(crate) fn new_array_of_names(&mut self, values: Vec<Value>) -> ObjectId {
        if values.is_empty() {
            return self.new_array(values);
        }
        debug_assert!(
            values.iter().all(|value| !value.is_number()),
            "a list of names holds no number"
        );
        self.new_array_of_kind(values, crate::heap::object::kind::PACKED)
    }

    /// The same, under a kind the caller knows, saving the scan. See [`Object::install_dense_of`].
    pub(crate) fn new_array_of_kind(&mut self, values: Vec<Value>, of: u8) -> ObjectId {
        let shape = self.array_shape();
        let length = values.len() as u32;
        let made = self.alloc_object(shape, ObjectData::Array { length });
        // An empty dense buffer can still reserve room for an array literal's elements, the run is
        // made with the vector's capacity, so the literal fills it without a copy.
        self.objects.get_mut(made).install_dense_of(values, of);
        made
    }

    /// The realms in [`Self::realms`]' slots, every realm but the running one.
    pub(crate) fn other_realms(&self) -> impl Iterator<Item = &Realm> {
        self.live_realms
            .iter()
            .filter_map(|&at| self.realms[at as usize].as_deref())
    }

    /// An element defined on `object`, which watchers and the realm's protector must know.
    #[inline(always)]
    pub(crate) fn note_indexed_on(&mut self, object: ObjectId) {
        // Neither watched nor a prototype, as every array a method makes, nothing to say.
        let held = self.objects.get(object);
        if held.watched() || held.prototype() {
            self.noted_indexed_on(object);
        }
    }

    /// [`Engine::note_indexed_on`] for a watched object or a prototype.
    ///
    /// On a realm's object or array prototype it clears the hole protector for good.
    #[inline(never)]
    pub(super) fn noted_indexed_on(&mut self, object: ObjectId) {
        // A watched prototype given an element invalidates the bodies that filled holes in place.
        let held = self.objects.get(object);
        if held.watched() {
            self.watches
                .with(|watches| watches.layout_changed(object.raw()));
        }
        // Only a prototype can be a standard one, each realm marks its two from their making, so
        // the realms are asked of a prototype alone.
        if !self.jit.no_elements() || !self.objects.get(object).prototype() {
            return;
        }
        // The active realm is not in `realms`, entering one swaps it out of its slot into `realm`,
        // so it is asked as well.
        if std::iter::once(&*self.realm)
            .chain(self.other_realms())
            .any(|realm| realm.object_prototype == object || realm.array_prototype == object)
        {
            self.jit.lose_no_elements();
            // And the bodies that held it against their validity are no bodies any more.
            self.watches
                .with(crate::heap::watch::Watches::elements_made);
        }
    }

    /// An array with a length, and a run of holes where the length fits one.
    ///
    /// Building a dense run for `new Array(1e9)` would exhaust the memory.
    pub(crate) fn new_array_of_length(&mut self, length: u32) -> ObjectId {
        // The realm's own array layout, kept rather than looked up in the layouts' table.
        let shape = self.array_shape();
        // A run made at the length asked for, so no growth moves the global runs epoch, unless
        // the run alone would pass the budget, where it grows as it is written.
        let made = self.alloc_object(shape, ObjectData::Array { length });
        if (length as usize).saturating_mul(size_of::<Value>()) <= self.memory_budget() {
            self.objects.get_mut(made).presize(length);
        }
        made
    }

    /// `new Array(length)` at an interpreted site, made the kind its arrays become.
    ///
    /// Kept as the classes the site met ([`Code::dense_kind_at`]).
    pub(crate) fn new_array_at_site(&mut self, code: &Code, pc: u32, length: u32) -> ObjectId {
        use crate::heap::object::kind;
        let site = (std::ptr::from_ref(code) as usize, pc);
        if let Some(&last) = self.array_sites.get(&site)
            && let Some(made) = self.objects.try_get(last)
            && kind::is_dense(made.elements_kind())
        {
            code.note_dense_at(pc, kind::classes(made.elements_kind()));
        }
        let array = self.new_array_of_length(length);
        let classes = code.dense_kind_at(pc);
        let double =
            length > 0 && classes & kind::DOUBLE_CLASS != 0 && classes & kind::VALUE_CLASS == 0;
        // `new Array(0)` is holey too, though there is no hole to see, the length said what the
        // program meant to fill.
        self.objects.get_mut(array).adopt_kind(if double {
            kind::HOLEY_DOUBLE
        } else {
            kind::HOLEY_SMI
        });
        self.array_sites.insert(site, array);
        array
    }

    /// `new Array(a, b, …)` at a site, noting what its arrays became.
    pub(crate) fn new_array_holding_at_site(
        &mut self,
        code: &Code,
        pc: u32,
        values: Vec<Value>,
    ) -> ObjectId {
        use crate::heap::object::kind;
        let site = (std::ptr::from_ref(code) as usize, pc);
        if let Some(&last) = self.array_sites.get(&site)
            && let Some(made) = self.objects.try_get(last)
            && kind::is_dense(made.elements_kind())
        {
            code.note_dense_at(pc, kind::classes(made.elements_kind()));
        }
        let array = self.new_array_holding(values, crate::heap::object::capacity::ARRAY);
        // An array of whole numbers a double run too where the site's arrays were, so one read of
        // them all takes one way.
        let classes = code.dense_kind_at(pc);
        if classes & kind::DOUBLE_CLASS != 0 && classes & kind::VALUE_CLASS == 0 {
            self.objects.get_mut(array).adopt_kind(kind::PACKED_DOUBLE);
        }
        code.note_dense_at(pc, kind::classes(self.objects.get(array).elements_kind()));
        self.array_sites.insert(site, array);
        array
    }

    /// The unchecked half of [`Api::new_symbol`](crate::Api::new_symbol).
    pub(crate) fn new_symbol(&mut self, description: Option<StringId>) -> SymbolId {
        self.note_allocation();
        self.symbols.alloc(Symbol {
            description,
            well_known: false,
            registered: false,
            private: false,
        })
    }

    /// A scope holding the named captured variables.
    pub(crate) fn new_scope(&mut self, parent: ScopeId, code: CodeId, index: u32) -> ScopeId {
        let info_id = self.register_scope_info(code, index);
        let shape = &self.codes.get(code).scope_names[index as usize];
        let (info, variable_environment) = (&shape.info, shape.variable_environment);
        let made = self.scopes.open(
            parent,
            ObjectId::NONE,
            info,
            info_id,
            variable_environment,
            info.names.len(),
            Value::EMPTY,
        );
        self.charge_scopes(made);
        made
    }

    /// The registry entry of one of `code`'s scope descriptions, made by the first scope.
    pub(crate) fn register_scope_info(
        &mut self,
        code: CodeId,
        index: u32,
    ) -> crate::heap::scope::ScopeInfoId {
        let info = &self.codes.get(code).scope_names[index as usize].info;
        let mut info_id = crate::heap::scope::ScopeInfoId::from_raw(info.registered.get());
        if info_id.is_none() {
            info_id = self.scope_infos_held.alloc(std::rc::Rc::clone(info));
            info.registered.set(info_id.raw());
        }
        info_id
    }

    /// Charged by the hole, not the scope, as objects are ([`Engine::charge_objects`]).
    #[inline]
    pub(super) fn charge_scopes(&mut self, made: ScopeId) {
        if self.scopes.owes() {
            self.charge_made_scope(made);
        }
    }

    /// [`Engine::charge_objects`] for a scope a watched evaluation may write.
    #[cold]
    pub(super) fn charge_made_scope(&mut self, made: ScopeId) {
        self.charge_objects();
        if let Some(watch) = self.effects.as_deref_mut() {
            watch.made_scope(made);
        }
    }

    /// A scope over the engine's own description, which names nothing.
    pub(crate) fn new_engine_scope(
        &mut self,
        parent: ScopeId,
        variable_environment: bool,
    ) -> ScopeId {
        let info = &self.empty_scope_info;
        let made = self.scopes.open(
            parent,
            ObjectId::NONE,
            info,
            crate::heap::scope::ScopeInfoId::NONE,
            variable_environment,
            info.names.len(),
            Value::EMPTY,
        );
        self.charge_scopes(made);
        made
    }

    /// A scope for natives to close over ([`Engine::make_native_holding`]), named nothing.
    pub(crate) fn native_scope(&mut self, parent: ScopeId, values: &[Value]) -> ScopeId {
        let made = self
            .scopes
            .open_holding(parent, &self.empty_scope_info, values);
        self.charge_scopes(made);
        made
    }

    /// The scope a `with` opens around an object.
    pub(crate) fn new_with_scope(&mut self, parent: ScopeId, object: ObjectId) -> ScopeId {
        let info = &self.empty_scope_info;
        let made = self.scopes.open(
            parent,
            object,
            info,
            crate::heap::scope::ScopeInfoId::NONE,
            false,
            0,
            Value::EMPTY,
        );
        self.charge_scopes(made);
        made
    }

    /// A copy of a scope, for a loop's next turn, see [`Scopes::copy`].
    ///
    /// [`Scopes::copy`]: crate::heap::scope::Scopes::copy
    pub(crate) fn copy_scope(&mut self, scope: ScopeId) -> ScopeId {
        let made = self.scopes.copy(scope);
        self.charge_scopes(made);
        made
    }

    /// Records a function's state.
    pub(crate) fn alloc_function(&mut self, state: FunctionState) -> FunctionId {
        self.note_allocation();
        self.functions.alloc(state)
    }

    /// The state every ordinary closure of `code` shares ([`Code::shared_state`]).
    ///
    /// `None` where it is another realm's. The body is written through `get_mut` to stay marked.
    pub(crate) fn shared_state(
        &mut self,
        code: CodeId,
        make: impl FnOnce() -> FunctionState,
    ) -> FunctionId {
        let held = self.codes.get(code).shared_state.get();
        if held.is_some() && self.functions.get(held).realm == self.realm_index {
            return held;
        }
        let state = self.alloc_function(make());
        if held.is_none() {
            self.codes.get_mut(code).shared_state.set(state);
        }
        state
    }

    /// A function's state, its own to write, copied first where shared ([`Code::shared_state`]).
    pub(crate) fn own_state(&mut self, function: ObjectId) -> Option<FunctionId> {
        let ObjectData::Function { code, state, .. } = *self.objects.get(function).data() else {
            return None;
        };
        if code.is_none() || self.codes.get(code).shared_state.get() != state {
            return Some(state);
        }
        let copy = self.functions.get(state).copy_of_js();
        let own = self.alloc_function(copy);
        if let ObjectData::Function { state, .. } = self.objects.get_mut(function).data_mut() {
            *state = own;
        }
        Some(own)
    }

    /// Whether the compiler takes bodies (`Config::jit`).
    pub(crate) fn tiering(&self) -> bool {
        self.config.jit
    }

    /// Records a compiled body.
    pub(crate) fn alloc_code(&mut self, code: Code) -> CodeId {
        if self.coverage.is_some() && code.lazy.is_none() {
            self.note_covered_body(code.source, code.span);
        }
        self.note_stores_by_name(&code);
        let id = self.codes.alloc(std::rc::Rc::new(code));
        if self.jit.enabled {
            self.jit_cover(id);
            crate::jit::feedback::seed(self, id);
        }
        id
    }

    /// The names a body writes by, told to the watches before the body runs.
    ///
    /// So no compiled code holds such a `let` or `class` as a constant
    /// ([`Watches::lexical_written`]).
    ///
    /// [`Watches::lexical_written`]: crate::heap::watch::Watches::lexical_written
    pub(crate) fn note_stores_by_name(&self, code: &Code) {
        use crate::bytecode::Instr;
        for instr in &code.instrs {
            let index = match *instr {
                Instr::SetGlobal(index)
                | Instr::SetGlobalChecked(index)
                | Instr::SetName(index)
                | Instr::SetNameRef(index)
                | Instr::SetNameOrArguments(index)
                | Instr::SetEvalVar(index)
                | Instr::InitReplLexical(index) => index,
                Instr::StepGlobal { index, .. } => u32::from(index),
                _ => continue,
            };
            if let Some(&Constant::String(name)) = code.constants.get(index as usize) {
                self.watches
                    .with(|watches| watches.lexical_written(name.raw()));
            }
        }
    }

    /// Counts memory the collector's threshold cannot see, refusing past the host's budget.
    ///
    /// A sparse array's elements are one object. A collection is tried first.
    ///
    /// # Errors
    /// A `RangeError` when the live heap is past [`Engine::heap_budget`] after a collection.
    pub(crate) fn note_bytes(&mut self, bytes: usize) -> JsResult<()> {
        self.uncounted_bytes += bytes;
        if self.uncounted_bytes < HEAP_CHECK_BYTES {
            return Ok(());
        }
        self.noted_since_walk += std::mem::take(&mut self.uncounted_bytes);
        // The walk runs only where the last figure and the noted bytes could pass the budget, or
        // the noted bytes grew by a quarter of the heap.
        let near =
            self.past_budget_walked(self.walked_memory.saturating_add(self.noted_since_walk));
        if !near && self.noted_since_walk < self.walked_memory / 4 {
            return Ok(());
        }
        let walked = self.walk_memory();
        if !self.past_budget_walked(walked) {
            return Ok(());
        }
        self.collect();
        let walked = self.walk_memory();
        if !self.past_budget_walked(walked) {
            return Ok(());
        }
        // The host may raise the budget rather than see the program stopped.
        self.heap_full = true;
        if !self.heap_still_full() {
            return Ok(());
        }
        // Stopped once, as a safe point stops it, so the program's handler can let go of memory.
        let error = self.heap_limit_error();
        Err(error)
    }

    /// Walks the heap where nothing has walked it yet, since the figures read from counters take
    /// what lies outside them from the last walk.
    pub(crate) fn walk_once(&mut self) {
        if self.walked_memory == 0 {
            self.walk_memory();
        }
    }

    /// [`Engine::memory`], remembered as what [`Engine::note_bytes`] measures from.
    pub(crate) fn walk_memory(&mut self) -> usize {
        self.finish_deferred_sweep();
        let memory = self.memory();
        self.walked_buffers = self.live_buffer_bytes();
        self.note_walked(memory)
    }

    /// Whether a walk's `memory` passes the budget, where it stops the program.
    ///
    /// A host's memory budget counts the buffers' bytes, a heap budget and the engine's own only
    /// the heap. Large buffers then ask for collections but never stop a program, one too large
    /// refused where it is made.
    pub(crate) fn past_budget(&self, memory: usize) -> bool {
        let counted = if self.host_budget == crate::host::memory::HostBudget::Memory {
            memory
        } else {
            memory.saturating_sub(self.walked_buffers)
        };
        counted > self.memory_budget()
    }

    /// [`Engine::past_budget`] of a walk's figure, which leaves the Wasm cells, tables and parked
    /// runs out.
    ///
    /// A Wasm struct or array, a table's slots or a suspended run has no object to count it, so the
    /// walk misses it, and these are counted only where the budget is asked.
    pub(crate) fn past_budget_walked(&self, walked: usize) -> bool {
        let cells = self
            .aggregates
            .as_deref()
            .map_or(0, crate::heap::cells::Cells::memory);
        let store = self
            .wasm
            .as_deref()
            .map_or(0, crate::wasm::runtime::Runtime::uncounted_bytes);
        self.past_budget(walked.saturating_add(cells).saturating_add(store))
    }

    /// Whether the compiled bodies the program keeps take the last walk's figure past a host's
    /// budget, those already taken out and waiting to be freed left out.
    ///
    /// They are the engine's own cache, given back ([`Engine::jit_after_collection`]) rather than
    /// counted toward a budget that would stop the program.
    pub(crate) fn compiled_past_budget(&self) -> bool {
        let kept = self.jit.bodies_held.saturating_sub(self.jit.bodies_dropped);
        self.budget_from_host() && self.past_budget_walked(self.walked_memory.saturating_add(kept))
    }

    /// `memory` remembered as the walk's ([`Engine::walk_memory`]).
    pub(super) fn note_walked(&mut self, memory: usize) -> usize {
        self.walked_memory = memory;
        self.noted_since_walk = 0;
        self.incremental.walked_outside = self.walked_memory.saturating_sub(self.counted_bytes());
        // What the next idle period's estimate grows from (`Engine::might_pass_budget`).
        self.incremental.walked_heap = self.heap_bytes();
        self.incremental.walked_external = self.external_bytes;
        self.incremental.walked_major = self.majors;
        self.walked_memory
    }

    /// Room for `bytes` the collector cannot see, asked before they are spent at once.
    ///
    /// The heap's `RangeError` where even a collection leaves too little, which
    /// [`Engine::note_bytes`] would only give once the memory is taken.
    ///
    /// # Errors
    /// `RangeError: out of memory: the heap is full`.
    pub(crate) fn make_room_for(&mut self, bytes: usize) -> JsResult<()> {
        if bytes < HEAP_CHECK_BYTES {
            return Ok(());
        }
        let walked = self.walk_memory();
        if !self.past_budget_walked(walked.saturating_add(bytes)) {
            return Ok(());
        }
        self.collect();
        let walked = self.walk_memory();
        if !self.past_budget_walked(walked.saturating_add(bytes)) {
            return Ok(());
        }
        // The host may raise the budget rather than see the program stopped.
        self.heap_full = true;
        if !self.heap_still_full() && !self.past_budget_walked(walked.saturating_add(bytes)) {
            return Ok(());
        }
        Err(self.heap_limit_error())
    }

    /// Stops execution for heap pressure, catchably, the next collection checking again.
    pub(crate) fn heap_limit_error(&mut self) -> Value {
        self.heap_full = false;
        self.heap_stopped = true;
        self.owe_between_jobs();
        self.range_error("out of memory: the heap is full")
    }

    /// Several allocations at once, charged to the budget as one.
    pub(crate) fn note_allocations(&mut self, count: usize) {
        self.allocations += count;
        if self.allocations >= self.gc_threshold {
            self.collection_due();
        }
    }

    /// Asks for a collection at the next safepoint, a back edge or a call's entry.
    ///
    /// The interpreter's call records are closed meanwhile (an epoch no record has), so every call
    /// takes the general path, which collects. Taking it retires them all.
    #[cold]
    #[inline(never)]
    pub(crate) fn collection_due(&mut self) {
        self.gc_pending = true;
        self.call_epoch = 0;
        // A compiled loop's is its next back edge.
        self.jit.ring();
    }

    /// The allocations counted since the last collection, the count begun again.
    pub(super) fn take_allocations(&mut self) -> usize {
        let taken = std::mem::take(&mut self.allocations);
        self.allocated_before = self.allocated_before.saturating_add(taken as u64);
        taken
    }

    /// How many objects the engine has allocated, in the units of [`Engine::allocations`].
    pub(crate) fn allocated_ever(&self) -> u64 {
        self.allocated_before
            .saturating_add(self.allocations as u64)
    }

    /// Marks what a collection, slice or sweep asked for done, and opens the call records.
    ///
    /// Where the collection retired them they are open already, under a new stamp.
    #[inline]
    pub(crate) fn collection_taken(&mut self) {
        self.die_if_host_panicked();
        self.gc_pending = false;
        self.buffers_since = 0;
        if self.call_epoch == 0 {
            self.open_call_records();
        }
    }

    /// Counts the bytes of what no counter sees and only a major collection frees, a compiled
    /// pattern or a Wasm module or instance, `why` naming it in `--trace-gc`.
    ///
    /// A program making fresh ones in a loop makes little else a collection comes for, so past
    /// [`UNSWEPT_MAJOR_STEP`] of them since the last major, the next safe point takes one.
    pub(crate) fn note_unswept_bytes(&mut self, bytes: usize, why: &'static str) {
        self.unswept_bytes = self.unswept_bytes.saturating_add(bytes);
        if self.unswept_bytes >= UNSWEPT_MAJOR_STEP.min(self.memory_budget() / 4)
            && !self.force_major
        {
            self.force_major = true;
            self.major_why = why;
            self.collection_due();
        }
    }

    /// [`Engine::note_unswept_bytes`] for a Wasm module, at most half the step between two majors.
    ///
    /// Many modules bring a major every two at most, while one large module, which lives, brings
    /// none alone.
    pub(crate) fn note_unswept_module(&mut self, bytes: usize) {
        let step = UNSWEPT_MAJOR_STEP.min(self.memory_budget() / 4);
        self.note_wasm_unswept(bytes.min(step / 2), "Wasm modules");
    }

    /// [`Engine::note_unswept_bytes`] for what the Wasm store makes, counted for
    /// [`Engine::realm_gone`] too.
    pub(crate) fn note_wasm_unswept(&mut self, bytes: usize, why: &'static str) {
        self.wasm_ever = self.wasm_ever.saturating_add(bytes as u64);
        self.note_unswept_bytes(bytes, why);
    }

    /// [`Engine::note_buffer_bytes`] for a Wasm memory grown, which lives as long as an instance.
    pub(crate) fn note_wasm_memory(&mut self, bytes: usize) {
        self.wasm_ever = self.wasm_ever.saturating_add(bytes as u64);
        self.note_buffer_bytes(bytes);
    }

    /// Counts the bodies compiling a text at run time made, which lie outside the heap and only a
    /// major collection frees once their functions are gone.
    ///
    /// The program's body, and with `inner` each of the functions it makes, which `new Function`'s
    /// wrapper compiles at once, each at its whole size, a small one being mostly its record. A
    /// function compiled at its first call is not counted.
    pub(crate) fn note_compiled(&mut self, code: CodeId, inner: bool) {
        let body = self.codes.get(code);
        let mut bytes = body.memory();
        if inner {
            for constant in &body.constants {
                if let Constant::Function(inner) = constant {
                    bytes = bytes.saturating_add(self.codes.get(*inner).memory());
                }
            }
        }
        self.note_unswept_bytes(bytes, "compiled code");
    }

    /// Counts the bytes of a buffer made or grown, which the allocation counter cannot see.
    ///
    /// Once [`BUFFER_YOUNG_STEP`] are made in smaller buffers with no collection between, the next
    /// safe point takes a minor, past [`Engine::buffer_limit`] a major.
    pub(crate) fn note_buffer_bytes(&mut self, bytes: usize) {
        self.buffer_bytes = self.buffer_bytes.saturating_add(bytes);
        // The step is for loops of short-lived small buffers. One as large alone waits for the
        // major the limit brings, as V8 leaves a large backing store to its external memory limit,
        // so a program that measures memory around making one sees all of it.
        if bytes < BUFFER_YOUNG_STEP {
            self.buffers_since = self.buffers_since.saturating_add(bytes);
            if self.buffers_since >= BUFFER_YOUNG_STEP && !self.gc_pending {
                self.collection_due();
            }
        }
        // And past the host's budget by the counters' figure, which counts them, so a program
        // holding typed arrays is weighed with their bytes, once enough of them are made.
        self.buffers_unweighed = self.buffers_unweighed.saturating_add(bytes);
        let weigh = self.buffers_unweighed >= BUFFER_WEIGH_STEP;
        if weigh {
            self.buffers_unweighed = 0;
        }
        if self.buffer_bytes > self.buffer_limit
            || (weigh && self.heap_figure() > self.memory_budget())
        {
            self.force_major = true;
            self.major_why = "buffers or the budget";
            self.collection_due();
        }
    }

    /// Asks for a major at the next safe point where `bytes` made now, the heap's figure `after`
    /// them, leave no room under the budget for as many again.
    ///
    /// A long number's cell and a buffer's bytes are refused before they are made, where nothing
    /// may collect ([`Engine::room_for_cell`], `builtins::typed::views::within_budget`), and each
    /// minor finds the newest live and makes it old, garbage only a major frees.
    #[cold]
    pub(crate) fn note_large_allocation(&mut self, after: usize, bytes: usize) {
        if self.past_budget(after.saturating_add(bytes)) {
            self.force_major = true;
            self.major_why = "a large allocation near the budget";
            self.collection_due();
        }
    }

    /// Counts a layout made for one object alone, which only a major frees.
    ///
    /// No minor is asked for, since one frees no layout. Every so often the layouts made since the
    /// last major are weighed instead, a major due once they could double the old set.
    #[inline]
    pub(crate) fn note_layout(&mut self) {
        self.layouts_made = self.layouts_made.wrapping_add(1);
        if self.layouts_made.is_multiple_of(LAYOUTS_ASKED_EVERY) {
            self.layouts_due();
        }
    }

    /// Asks whether dictionaries' tables bring a major, once they grew by enough since the last look
    /// ([`Shapes::own_owes`]).
    #[inline]
    pub(crate) fn note_own_tables(&mut self) {
        if self.shapes.own_owes() {
            self.shapes.own_answered();
            self.layouts_due();
        }
    }

    /// The rest of [`Engine::note_layout`], out of line.
    #[cold]
    #[inline(never)]
    fn layouts_due(&mut self) {
        let (left, major) = self.layouts_left;
        if major != self.majors {
            self.layouts_left = (self.shapes.len(), self.majors);
            return;
        }
        // Each layout's record, and what dictionaries' tables grew by in place, most of what a large
        // object's layout takes.
        let made =
            self.shapes.len().saturating_sub(left) * Shapes::LAYOUT_BYTES + self.shapes.own_made();
        if made >= self.pacer.left.max(self.config.old_headroom) {
            self.force_major = true;
            self.major_why = "the layouts dictionaries made";
            self.collection_due();
        }
    }

    /// What the buffers alive hold, in bytes.
    pub(super) fn live_buffer_bytes(&self) -> usize {
        self.internals
            .iter()
            .map(|held| match held {
                crate::heap::table::Internal::Buffer(buffer)
                | crate::heap::table::Internal::OwnView(buffer) => buffer.bytes.len(),
                _ => 0,
            })
            .sum()
    }

    /// Counts an allocation, and asks for a collection once enough have happened.
    #[inline]
    pub(crate) fn note_allocation(&mut self) {
        self.allocations += 1;
        if self.allocations >= self.gc_threshold {
            self.collection_due();
        }
    }

    /// A string from Rust text.
    pub(crate) fn string(&mut self, text: &str) -> StringId {
        self.note_allocation();
        self.strings.from_str(text)
    }

    /// Asks for a callback after a delay, and hands back the number that cancels it.
    ///
    /// The turn is not over while a timer is still to come, [`Engine::run_jobs`] waits for the next
    /// one rather than returning, which is what a host's `setTimeout` needs.
    pub fn set_timer(&mut self, delay: f64, callback: Value, args: Vec<Value>) -> u64 {
        self.door(callback);
        self.door_all(&args);
        let id = self.next_timer;
        self.next_timer += 1;
        let grown = self.timers.push(Timer {
            id,
            due: crate::os::time::Instant::now() + crate::runtime::after(delay),
            callback,
            args,
            realm: self.realm_index,
        });
        // A loop setting timers may make nothing a collection comes for, and the next safe point's
        // collection stops it where the timers leave no room.
        if grown {
            self.note_large_allocation(self.heap_figure(), 0);
        }
        id
    }

    /// Cancels one, and says whether there was one to cancel.
    pub fn clear_timer(&mut self, id: u64) -> bool {
        self.timers.remove(id)
    }

    /// Cancels every timer still to come, as a host stopping its program does, and says how many.
    pub fn clear_timers(&mut self) -> usize {
        let cleared = self.timers.len();
        self.timers.clear();
        cleared
    }

    /// The unchecked half of [`Api::keep_alive`](crate::Api::keep_alive).
    pub(crate) fn keep_alive(&mut self, value: Value) {
        // A job a disposed realm left behind keeps nothing, or the realm would live by having run.
        if !self.realm_lives.is_disposed(self.realm_index)
            && self.kept.insert((value, self.realm_index))
        {
            self.kept_fresh.push((value, self.realm_index));
        }
    }

    /// Whether there is machine stack left to recurse into, read from a field.
    #[inline]
    #[must_use]
    pub(crate) fn stack_left(&self) -> bool {
        self.stack_floor == 0 || rockjumper_syntax::stack_here() > self.stack_floor
    }

    /// The unchecked half of [`Api::is_html_dda`](crate::Api::is_html_dda).
    #[inline]
    #[must_use]
    pub(crate) fn is_html_dda(&self, value: Value) -> bool {
        self.has_html_dda
            && value.is_object()
            && self
                .objects
                .get(ObjectId::from_raw(value.as_handle()))
                .undetectable()
    }

    /// Gives an object the `[[IsHTMLDDA]]` internal slot, which only a host may do.
    ///
    /// The first one invalidates the compiled bodies that skipped the question.
    pub fn mark_html_dda(&mut self, object: ObjectId) {
        self.door_object(object);
        if self.objects.get(object).undetectable() {
            return;
        }
        self.objects.get_mut(object).set_undetectable();
        if !self.has_html_dda {
            self.watches
                .with(crate::heap::watch::Watches::html_dda_made);
        }
        self.has_html_dda = true;
    }

    /// A string from WTF-8 source text, ill-formed bytes made `U+FFFD`.
    ///
    /// Bytes a host hands over go to [`Engine::new_string_from_wtf8`], which checks them.
    ///
    /// # Panics
    /// For more units than a string may have, which [`Engine::new_string_from_wtf8`] refuses.
    pub fn string_from_wtf8(&mut self, bytes: &[u8]) -> StringId {
        self.note_allocation();
        self.strings.from_wtf8(bytes)
    }

    /// A value holding a string from Rust text.
    ///
    /// # Panics
    /// For more units than a string may have, which [`Engine::new_string_from_wtf8`] refuses.
    pub fn string_value(&mut self, text: &str) -> Value {
        let id = self.string(text);
        Value::string(id.raw())
    }

    /// A program's strings and literal text joined, every unit kept, a lone surrogate too.
    ///
    /// The strings must stay alive meanwhile, which making the literals and the answer does not
    /// threaten, no collection running here. A long string is joined as it is rather than copied,
    /// so a text shown many times, an error's message or a symbol's description, holds one copy.
    ///
    /// # Errors
    /// `RangeError: Invalid string length` for a join longer than a string may be.
    pub(crate) fn concat_texts(&mut self, pieces: &[Piece<'_>]) -> JsResult {
        /// The shortest string joined rather than copied.
        const SHARED: u32 = 64;
        let parts: smallvec::SmallVec<[StringId; 8]> = pieces
            .iter()
            .map(|piece| match *piece {
                Piece::Text(text) => self.strings.from_str(text),
                Piece::String(id) => id,
            })
            .collect();
        let joined = if parts
            .iter()
            .any(|&part| self.strings.len_of(part) >= SHARED)
        {
            let strings = &mut self.strings;
            parts.iter().try_fold(strings.empty(), |joined, &part| {
                strings.concat(joined, part)
            })
        } else {
            self.strings.concat_all(&parts)
        };
        match joined {
            Some(id) => Ok(Value::string(id.raw())),
            None => self.throw_range_error(crate::message::Message::InvalidStringLength, &[]),
        }
    }

    /// [`Engine::string_value`] of text a program's own strings were put together into.
    ///
    /// # Errors
    /// `RangeError: Invalid string length` for text longer than a string may be.
    pub(crate) fn string_value_within(&mut self, text: &str) -> JsResult {
        // A unit is a byte at least, so text no longer than the longest string in bytes fits.
        if text.len() > crate::heap::string::MAX_LENGTH as usize {
            self.string_fits(text.encode_utf16().count())?;
        }
        Ok(self.string_value(text))
    }

    /// The internalized string for a name given as bytes, as [`Engine::name`].
    ///
    /// A name need not be valid UTF-8, an unpaired surrogate is a good one. A short one is looked
    /// for before a string is made of it, as most names read back from a code cache are ones the
    /// engine has, and each was made a string only to be dropped for its twin.
    pub(crate) fn name_from_wtf8(&mut self, bytes: &[u8]) -> StringId {
        if bytes.len() <= NAME_LOOKED_FOR
            && let Ok(text) = std::str::from_utf8(bytes)
            && let Some(known) = self.strings.lookup_str(text)
        {
            return known;
        }
        let id = self.string_from_wtf8(bytes);
        self.strings.intern(id)
    }

    /// Where a number's bits are kept in [`Engine::number_strings`].
    #[inline]
    pub(crate) fn number_slot(bits: u64) -> usize {
        rockjumper_jit::abi::number_slot(bits)
    }

    /// The string `ToString` spells for entry `at` of [`Engine::printed`], made once.
    #[inline]
    pub(crate) fn printed(&mut self, at: usize) -> StringId {
        let held = self.printed[at];
        if held.is_some() {
            return held;
        }
        self.print_first(at)
    }

    #[cold]
    pub(super) fn print_first(&mut self, at: usize) -> StringId {
        let made = if at < PRINTED_INTEGERS {
            let mut buffer = [0; crate::numeric::INTEGER_DIGITS];
            let from = crate::numeric::write_integer(at as i64, &mut buffer);
            self.strings.from_ascii(&buffer[from..])
        } else {
            self.strings
                .from_ascii(PRINTED_WORDS[at - PRINTED_INTEGERS].as_bytes())
        };
        self.printed[at] = made;
        made
    }

    /// The interned string of `text`.
    pub fn name(&mut self, text: &str) -> StringId {
        self.note_allocation();
        self.strings.intern_str(text)
    }

    /// What `typeof` answers, in the order [`Value::type_of_index`] gives.
    ///
    /// [`Value::type_of_index`]: crate::value::Value::type_of_index
    pub(crate) const TYPE_OF_NAMES: [&str; 8] = [
        "undefined",
        "object",
        "boolean",
        "number",
        "string",
        "symbol",
        "bigint",
        "function",
    ];

    /// The eight of them, interned on first use and kept. See [`Engine::type_of_names`].
    pub(crate) fn type_of_strings(&mut self) -> [StringId; 8] {
        if let Some(held) = self.type_of_names {
            return held;
        }
        let mut names = [StringId::NONE; 8];
        for (at, text) in Self::TYPE_OF_NAMES.iter().enumerate() {
            names[at] = self.name(text);
        }
        self.type_of_names = Some(names);
        names
    }

    /// The property key for a name.
    ///
    /// A name that spells an array index becomes one, as `ToPropertyKey` does.
    pub fn key(&mut self, text: &str) -> PropertyKey {
        if let Some(index) = text_as_index(text) {
            return PropertyKey::Index(index);
        }
        PropertyKey::Name(self.name(text))
    }

    /// The internalized string for one of the parser's atoms, made once per atom.
    pub(crate) fn atom_string(&mut self, atom: rockjumper_syntax::Atom) -> StringId {
        if let Some(&id) = self.atom_strings.get(&atom.index()) {
            return id;
        }
        let text = self.interner.resolve(atom).to_text();
        let fresh = self.strings.from_text(text);
        let interned = self.strings.intern(fresh);
        self.atom_strings.insert(atom.index(), interned);
        self.young_atoms.push(interned);
        interned
    }

    /// The property key for one of the parser's atoms, an index where canonical.
    pub(crate) fn atom_key(&mut self, atom: rockjumper_syntax::Atom) -> PropertyKey {
        let id = self.atom_string(atom);
        self.key_from_string(id)
    }

    /// Turns a string into a property key, recognizing the canonical array indices.
    pub(crate) fn key_from_string(&mut self, id: StringId) -> PropertyKey {
        if self.strings.is_name(id) {
            return PropertyKey::Name(id);
        }
        // A string already forwarded to a name is that name, read from its header alone.
        if let Some(name) = self.strings.canonical_of(id)
            && self.strings.is_name(name)
        {
            return PropertyKey::Name(name);
        }
        if let Some(index) = self.string_as_index(id) {
            return PropertyKey::Index(index);
        }
        let name = self.strings.intern(id);
        self.strings.note_name(name);
        PropertyKey::Name(name)
    }

    /// The array index a string spells exactly, as the number's own `ToString` would.
    ///
    /// `"03"`, `"3.0"`, `"+3"`, `" 3"` and `"4294967295"` are not indices.
    pub(crate) fn string_as_index(&mut self, id: StringId) -> Option<u32> {
        let text = self.strings.flatten(id);
        let len = text.len();
        if len == 0 || len > 10 {
            return None;
        }
        let first = text.unit_at(0);
        if !first.ascii_digit() {
            return None;
        }
        // A leading zero is only canonical when the whole string is `"0"`.
        if first == u16::from(b'0') && len > 1 {
            return None;
        }
        let mut value: u64 = 0;
        for i in 0..len {
            let unit = text.unit_at(i);
            if !unit.ascii_digit() {
                return None;
            }
            value = value * 10 + u64::from(unit - u16::from(b'0'));
            if value > u64::from(PropertyKey::MAX_INDEX) {
                return None;
            }
        }
        Some(value as u32)
    }

    /// The unchecked half of [`Api::root`](crate::Api::root), for the engine's own callers.
    #[inline]
    pub(crate) fn root(&mut self, value: Value) -> RootGuard {
        self.roots.push(value);
        // `ROCKJUMPER_GC_TRACE_ROOTS`, the stack of whoever takes the root list past each power of
        // two, since only it names a helper that roots without a boundary.
        if crate::switches::root_report() {
            self.report_roots();
        }
        RootGuard {
            depth: self.roots.len(),
        }
    }

    #[cold]
    #[inline(never)]
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub(super) fn report_roots(&self) {
        if crate::switches::note_roots_high(self.roots.len()) {
            eprintln!(
                "\n  the root list reached {} here:\n{}",
                self.roots.len(),
                std::backtrace::Backtrace::force_capture()
            );
        }
    }

    /// Replaces one live native root without releasing roots added after it.
    ///
    /// The guard must still name its original slot, so it may not be reused after `unroot` or after
    /// the native boundary that owns it returns. Allocates nothing and does not collect.
    pub(crate) fn replace_root(&mut self, guard: RootGuard, value: Value) {
        *self
            .roots
            .get_mut(guard.depth - 1)
            .expect("root guard no longer names a slot") = value;
    }

    /// `ToString`, with the answer rooted while the asking built-in runs.
    ///
    /// A built-in often converts another argument before it is done with the first. The roots go
    /// when the native returns.
    ///
    /// # Errors
    /// Whatever the conversion throws.
    #[expect(
        clippy::wrong_self_convention,
        reason = "the specification's conversions by their names, `ToNumber` is `to_number`, on the engine, which a conversion that calls into the program needs whole"
    )]
    pub(crate) fn to_string_rooted(&mut self, value: Value) -> JsResult<StringId> {
        let id = self.to_string_value(value)?;
        self.root(Value::string(id.raw()));
        Ok(id)
    }

    /// `ToObject`, a wrapper it makes for a primitive rooted, for a built-in that runs the program
    /// again before it is done with it.
    ///
    /// The roots go when the native returns. An object is handed back as it is, its caller holds
    /// it.
    ///
    /// # Errors
    /// `TypeError` for `undefined` and `null`.
    #[expect(
        clippy::wrong_self_convention,
        reason = "the specification's conversions by their names, `ToObject` is `to_object`, on the engine, which a wrapper's rooting needs whole"
    )]
    pub(crate) fn to_object_rooted(&mut self, value: Value) -> JsResult<ObjectId> {
        let object = self.to_object(value)?;
        if !value.is_object() {
            self.root_object(object);
        }
        Ok(object)
    }

    /// The unchecked half of [`Api::root_object`](crate::Api::root_object).
    pub(crate) fn root_object(&mut self, object: ObjectId) -> RootGuard {
        self.root(Value::object(object.raw()))
    }

    /// Adds a value to a list a built-in is gathering, rooted while it gathers.
    ///
    /// A `Vec<Value>` is nowhere the collector looks, as `"a1b2".split(/\d/)` calls `exec` between
    /// pieces.
    pub(crate) fn push_rooted(&mut self, out: &mut Vec<Value>, value: Value) {
        self.root(value);
        out.push(value);
    }

    /// Refuses a list of `held` values gathered outside the heap once it outgrows the heap's budget.
    ///
    /// The collector sees no such list, so an iterator that never ends or a length a program made
    /// up would otherwise grow it until the allocator fails.
    ///
    /// # Errors
    /// A `RangeError` past the budget.
    #[inline]
    pub(crate) fn gathered(&mut self, held: usize) -> JsResult<()> {
        if held.saturating_mul(size_of::<Value>()) > self.memory_budget() {
            return Err(self.range_error("out of memory: too many elements to gather"));
        }
        Ok(())
    }

    /// The unchecked half of [`Api::root_all`](crate::Api::root_all), for the engine's own callers.
    pub(crate) fn root_all(&mut self, values: &[Value]) -> RootGuard {
        self.roots.extend_from_slice(values);
        RootGuard {
            depth: self.roots.len() - values.len() + 1,
        }
    }

    /// The same, for property keys read off an object, an index needing nothing.
    pub(crate) fn root_keys(&mut self, keys: &[PropertyKey]) {
        for &key in keys {
            match key {
                PropertyKey::Name(id) => self.roots.push(Value::string(id.raw())),
                PropertyKey::Symbol(id) => self.roots.push(Value::symbol(id.raw())),
                _ => {}
            }
        }
    }

    /// The same, for one key.
    pub(crate) fn root_key(&mut self, key: PropertyKey) {
        self.root_keys(&[key]);
    }

    /// Drops rooted values back to a guard's depth.
    ///
    /// # Panics
    /// For a guard made before the host code now running began, kept past the call it was made in
    /// or carried into a callback, since the roots past it are the engine's own.
    #[inline]
    #[track_caller]
    pub fn unroot(&mut self, guard: RootGuard) {
        let depth = guard.depth - 1;
        self.door_guard(depth);
        self.roots.truncate(depth);
    }

    /// Runs something that roots as it goes, and lets go of everything it rooted.
    ///
    /// For a helper the interpreter calls directly, which is behind no native boundary.
    ///
    /// # Errors
    /// Whatever the body returns.
    pub(crate) fn in_root_scope<T>(
        &mut self,
        body: impl FnOnce(&mut Self) -> JsResult<T>,
    ) -> JsResult<T> {
        let depth = self.roots.len();
        let out = body(self);
        self.roots.truncate(depth);
        out
    }

    /// Puts this engine in an agent cluster, sharing what can wake another agent.
    pub fn join_cluster(&mut self, cluster: &std::sync::Arc<std::sync::atomic::AtomicU64>) {
        self.cluster_run = cluster.load(std::sync::atomic::Ordering::SeqCst);
        self.cluster = std::sync::Arc::clone(cluster);
    }

    /// The agent cluster this engine is in ([`Engine::join_cluster`]).
    #[must_use]
    pub fn cluster(&self) -> std::sync::Arc<std::sync::atomic::AtomicU64> {
        std::sync::Arc::clone(&self.cluster)
    }

    /// Says whether something outside this engine can still wake it.
    ///
    /// Set by a host that has started agents, and by an agent.
    pub fn set_waits_for_others(&mut self, waits: bool) {
        self.waits_for_others = waits;
    }

    /// Whether the agent that started this one has finished with the cluster.
    pub(crate) fn cluster_ended(&self) -> bool {
        self.cluster.load(std::sync::atomic::Ordering::Relaxed) != self.cluster_run
    }

    /// Counts one step against the budget, at each turn of a built-in's own loop.
    ///
    /// # Errors
    /// The termination where the budget is exhausted.
    #[inline]
    pub(crate) fn count_step(&mut self) -> JsResult<()> {
        self.steps += 1;
        if self.steps >= self.native_check_at {
            return self.checkpoint();
        }
        Ok(())
    }

    /// [`Engine::count_step`] for `count` elements written or moved in one pass.
    ///
    /// # Errors
    /// When the budget is exhausted.
    #[inline]
    pub(crate) fn count_steps(&mut self, count: usize) -> JsResult<()> {
        self.steps += count as u64;
        if self.steps >= self.native_check_at {
            return self.checkpoint();
        }
        Ok(())
    }

    /// What [`Engine::count_step`] does when its one compare trips, cold and out of line.
    ///
    /// # Errors
    /// The step budget, or a termination the host asked for, which is not catchable.
    #[cold]
    #[inline(never)]
    pub(crate) fn checkpoint(&mut self) -> JsResult<()> {
        if self.steps >= self.max_steps {
            return Err(self.run_out_of_steps());
        }
        self.heap_check()?;
        // An armed interrupt, so its flags are read and only the built-ins' threshold moves on.
        // The host's callback waits for a safepoint, as this built-in holds values no root names.
        self.refresh_native_budget();
        if self.poll_interrupt_in_native() {
            return Err(Value::UNDEFINED);
        }
        Ok(())
    }

    /// The heap's part of [`Engine::checkpoint`], for a built-in's loop that may not collect.
    ///
    /// # Errors
    /// `RangeError: out of memory: the heap is full`.
    pub(crate) fn heap_check(&mut self) -> JsResult<()> {
        // A collection found the heap past its budget, which a built-in's loop that calls no
        // JavaScript with a loop of its own hears only here. Taken as that collection left it,
        // since a step may not collect, its callers holding values no root names.
        // The host is asked first, as at every other stop for a full heap, without a collection.
        if self.heap_full && self.heap_limit_holds() {
            self.refresh_native_budget();
            return Err(self.heap_limit_error());
        }
        // A built-in's loop that grows an array's run, `fill` over holes or `Array.from` of a
        // length, makes no object to charge it with, so it is charged here and the next safepoint
        // collects. Under a host's budget, more made since the last collection than twice the
        // budget stops the loop, as runs grown by doubling leave no more than as much again behind.
        if self.runs.with(|runs| runs.owes()) {
            self.charge_objects();
        }
        if self.budget_from_host()
            && self.allocations.saturating_mul(ALLOCATION_BYTES)
                > self.memory_budget().saturating_mul(2)
            && self.heap_limit_holds()
        {
            self.refresh_native_budget();
            return Err(self.heap_limit_error());
        }
        Ok(())
    }

    /// Collects as often as the engine allows, to find a missing root.
    ///
    /// An unrooted `ObjectId` is safe only until a callback allocates. `every` is allocations
    /// between collections, zero for the growing threshold.
    pub fn stress_gc(&mut self, every: usize) {
        self.gc_stress = every;
        if every != 0 {
            self.gc_threshold = every;
        }
    }

    /// Whether this engine collects as often as it can.
    #[inline]
    pub(crate) fn stressing_gc(&self) -> bool {
        self.gc_stress != 0
    }

    /// Runs a collection if one is due, where every live value is rooted.
    pub(crate) fn safepoint(&mut self) {
        // Text counts too, and is counted where it is laid down rather than here, since many of the
        // places that make a string reach the string heap directly.
        if self.strings.grown() && self.text_grown() {
            self.gc_pending = true;
        }
        if self.gc_pending {
            self.collect();
        }
    }

    /// Whether [`Engine::safepoint`] would collect now.
    #[inline]
    pub(crate) fn safepoint_due(&self) -> bool {
        self.gc_pending || self.strings.grown()
    }

    /// Says whether nested functions are compiled on their first call ([`Engine::lazy_compile`]).
    #[cfg(test)]
    pub(crate) fn set_lazy_compile(&mut self, lazy: bool) {
        self.lazy_compile = lazy;
    }

    /// Collects everything, however recently it was made.
    ///
    /// [`Engine::collect`] is usually minor and frees nothing promoted.
    pub fn collect_major(&mut self) {
        self.collect_major_because("asked for");
    }

    /// [`Engine::collect_major`], `why` for `--trace-gc`.
    pub(crate) fn collect_major_because(&mut self, why: &'static str) {
        // A cycle's marks may hold what has died since it began, a full collection starts afresh.
        self.abandon_cycle();
        self.force_major = true;
        self.major_why = why;
        self.collect();
    }

    /// Marks everything reachable and frees the rest, minor unless due to be major.
    ///
    /// Its own stack words are passed over and the frames below are built on zeroed stack, so no
    /// stale word keeps a dead object.
    #[inline(never)]
    pub fn collect(&mut self) {
        crate::heap::stack::in_precise_frame(|bottom| {
            let precise = self.precise_frames.len();
            if let Some(own) = crate::heap::stack::words_down_to(bottom) {
                self.precise_frames.push(own);
            }
            crate::heap::stack::clear_below();
            self.collect_due();
            self.precise_frames.truncate(precise);
        });
    }

    /// Whether futile minors are flushes and cycles run in rounds (`Config::flush_young`).
    pub(super) fn flushes(&self) -> bool {
        flush_young_asked().unwrap_or(self.config.flush_young)
    }

    /// Whether the minor just run leaves the old set within its next room of the most.
    ///
    /// Only under `--flush-young` and from [`FLUSH_FROM`] of old set, where the major it brings is
    /// a cycle in rounds, and where minors keep [`NEAR_MOST_KEPT`] or more. Where they free much,
    /// a flush makes that garbage old, the cycle ends on a heap grown by it and the next major comes
    /// later and larger. Not under stress, nor while a cycle runs.
    pub(super) fn nears_most(&self) -> bool {
        let unit = ALLOCATION_GRANULES as usize * crate::heap::cage::GRANULE;
        self.gc_stress == 0
            && !self.was_major
            && self.flushes()
            && !self.cycling()
            && self.aggregates.is_none()
            && self.old_bytes() >= FLUSH_FROM
            && self.pacer.kept_twice() >= NEAR_MOST_KEPT
            && self.pacer.past_most(
                self.old_bytes(),
                self.gc_threshold.saturating_mul(unit),
                &self.config,
            )
    }

    /// [`Engine::collect`], in frames built on zeroed stack.
    pub(super) fn collect_due(&mut self) {
        // A sweep left for later is what the next due collection does, and a forced major follows
        // it.
        if self.incremental.deferred_sweep.is_some() {
            let asked = self.force_major || self.gc_stress != 0;
            self.finish_deferred_sweep();
            if !asked {
                // As after any collection, a cycle it planned begins now.
                if let Some(soon) = self.begin_after.take() {
                    self.begin_concurrent_cycle(soon);
                }
                return;
            }
        }
        // `ROCKJUMPER_GC_STRESS_INCREMENTAL` makes a collection due during a cycle a slice of it.
        let stress = crate::switches::incremental_stress();
        if stress != 0
            && !self.force_major
            && !self.incremental.in_idle
            && let Some(cycle) = &self.incremental.cycle
            && cycle.slices < stress
        {
            self.stress_slice();
            return;
        }

        // Under `--flush-young` each collection the engine asks for is a round of the running cycle
        // ([`Engine::cycle_round`]), until the helpers are through.
        let due = self.gc_pending && self.gc_stress == 0;
        if due
            && self.flushes()
            && self
                .incremental
                .cycle
                .as_deref()
                .is_some_and(|cycle| cycle.helpers.is_some())
        {
            let (new, marked, throughs) = self.cycle_round();
            self.cycle_made += self.allocations;
            // Not where the helpers marked less than half of the last major, nor under
            // `ROCKJUMPER_GC_STRESS_CONCURRENT` before a few rounds found them through.
            let rounds = if crate::switches::concurrent_stress() {
                STRESS_ROUNDS
            } else {
                1
            };
            let little = new < ROUND_LITTLE && marked >= self.last_marked / 2 && throughs >= rounds;
            let done = little || throughs as usize >= ROUNDS_MOST;
            // And at once where memory asks, buffers, the budget, a heap past it by the counters'
            // figure, or the program has made all a cycle may let it.
            let memory = self.force_major
                || self.heap_figure() > self.memory_budget()
                || self.cycle_made >= self.cycle_most
                || self.cycle_text() >= self.cycle_text_most;
            if !(memory || throughs != 0 && done) {
                self.take_allocations();
                self.collection_taken();
                self.allow_cycle_text();
                return;
            }
        }
        // The major instead of a minor that would promote past [`OLD_MOST`].
        let young = self.heap_bytes().saturating_sub(self.old_bytes());
        let promoted = self.old_bytes() + (self.pacer.kept.clamp(0.0, 1.0) * young as f64) as usize;
        if !self.force_major
            && (self.pacer.past_most(self.old_bytes(), young, &self.config)
                || self.pacer.wants_major(promoted, &self.config))
            && !self.defers_major()
        {
            self.pacer.asked += 1;
            self.force_major = true;
            self.major_why = if self.pacer.past_most(self.old_bytes(), young, &self.config) {
                "the old set past its most"
            } else {
                "the old set grew, before"
            };
        }
        // Under `--flush-young` a futile minor's major is flushes then a cycle in rounds
        // ([`Engine::begin_rounds`]), except past the host's budget.
        let within = self.heap_figure() <= self.memory_budget();
        if due
            && within
            && self.flushing
            && self.force_major
            && (self.major_why == MINORS_FUTILE || self.major_why == NEAR_MOST)
            && !self.cycling()
            && self.aggregates.is_none()
        {
            let flush = !self.strings.grown() && self.allocations < self.flush_left;
            self.flush_left = self.flush_left.saturating_sub(self.allocations);
            self.take_allocations();
            self.collection_taken();
            // A flush, and no more, until the room the pace planned is walked or the text has grown
            // through its own, so the cycle begins on a heap with little young in it.
            if flush {
                let began = crate::os::time::Instant::now();
                self.promote();
                self.gc_time += began.elapsed();
            } else {
                self.force_major = false;
                self.begin_rounds();
            }
            return;
        }
        self.collect_once();
        // Now, and not at the next collection, since the garbage the old set holds is resident now,
        // and the allocation that fills the next nursery goes on top of it.
        if !self.was_major
            && self.begin_after.is_none()
            && self.pacer.wants_major(self.old_bytes(), &self.config)
            && !self.defers_major()
        {
            self.pacer.asked += 1;
            self.force_major = true;
            self.major_why = "the old set grew, after";
            self.collect_once();
        }
        if let Some(soon) = self.begin_after.take() {
            self.begin_concurrent_cycle(soon);
        } else if crate::switches::concurrent_stress() && !self.was_major {
            self.begin_concurrent_cycle(true);
        }
        if stress != 0 {
            self.begin_cycle();
        }
    }

    /// A disposed realm is mostly old garbage, so it is collected while idle.
    ///
    /// Where the old set has taken on enough over the realm's life, a share of what there was and
    /// [`REALM_LEFT`], or where what the realm allocated since the last collection is half way to
    /// due, `made_from` the [`Engine::allocated_ever`] it began at. Left there, the next program
    /// would pay for it. A program making realms one after another allocates little in each, and
    /// its collections come as before. Where the realm's Wasm made [`REALM_LEFT`] outside the heap
    /// since [`Engine::wasm_ever`] stood at `wasm_from`, memories, modules and instances, which
    /// the old set does not show and only a major frees, the major is taken too.
    pub(crate) fn realm_gone(&mut self, born: usize, made_from: u64, wasm_from: u64) {
        let old = self.old_bytes();
        let left = self.pacer.left.min(born);
        let grown = old.saturating_sub(born);
        let left_enough = grown >= REALM_LEFT && grown as f64 >= born as f64 * QUIET_SHARE;
        let outside = self.wasm_ever.saturating_sub(wasm_from) >= REALM_LEFT as u64;
        let major = left_enough
            || outside
            || old
                > left
                    .saturating_mul(2)
                    .saturating_add(self.config.old_headroom);
        let in_its_life = self.allocated_ever().saturating_sub(made_from);
        let young_left = self.gc_stress == 0
            && (self.allocations as u64).min(in_its_life) >= (self.gc_threshold / 2) as u64;
        if major || young_left {
            let (young, text) = (self.gc_threshold, self.strings.growth_limit());
            let buffers = self.buffer_limit;
            if major {
                self.collect_major_because(REALM_WENT);
                // The host is between programs, so the gone realm's bodies go now, not a portion
                // in each of the next program's collections.
                self.bury_some(usize::MAX);
            } else {
                self.collect();
            }
            // The room the last program had stays for the next one's start, so its first iteration
            // runs without collections a fresh engine would not make. Its own collections measure
            // it again.
            if self.gc_stress == 0 {
                let unit = ALLOCATION_GRANULES as usize * crate::heap::cage::GRANULE;
                let most = (self.config.young_garbage / unit).max(INITIAL_GC_THRESHOLD);
                self.gc_threshold = self.gc_threshold.max(young.min(most));
                self.strings
                    .allow_growth(text.min(self.config.young_garbage));
                // And the buffers it may make before a major looks for dead ones.
                self.buffer_limit = self.buffer_limit.max(buffers);
                self.pace_to_budget(self.heap_figure(), self.memory_budget());
            }
        }
        // What the gone realm's program kept of its young says nothing of the next program's, so
        // the next minor runs and measures again, where a stale rate would make every one major.
        self.pacer.forget_young_rates();
        // Nor does what its majors freed say what the next program's old set will hold.
        self.pacer.died = 0.0;
        (self.young_room, self.young_room_last) = (0, 0);
        // And the time a major is weighed against begins with the next program, as in a new engine.
        self.pacer.ended = crate::os::time::Instant::now();
        if self.force_major && (self.major_why == MINORS_FUTILE || self.major_why == NEAR_MOST) {
            self.force_major = false;
            self.flushing = false;
        }
    }

    /// The realms the host disposed of, settled now, for a host never idle between programs.
    ///
    /// So the next program does not pay for the last.
    pub fn settle_disposed_realms(&mut self) {
        if let Some((born, made_from, wasm_from)) = self.realms_disposed.take() {
            self.realm_gone(born, made_from, wasm_from);
        }
    }

    /// The old set the last major left, in bytes ([`OldSetPacer`]).
    pub(crate) fn old_set_left(&self) -> usize {
        self.pacer.left
    }

    /// How many majors the old set has asked for ([`OldSetPacer`]).
    pub(crate) fn majors_asked(&self) -> u64 {
        self.pacer.asked
    }

    /// Brings the collection now due within the young generation's bound, as later ones are.
    pub(crate) fn bound_young_now(&mut self) {
        if self.gc_stress != 0 {
            return;
        }
        let unit = ALLOCATION_GRANULES as usize * crate::heap::cage::GRANULE;
        self.gc_threshold = self
            .gc_threshold
            .min((self.config.young_limit / unit).max(1));
    }

    /// The old set in bytes, the lines live at each cage's last sweep ([`OLD_FACTOR`]).
    pub(crate) fn old_bytes(&self) -> usize {
        self.objects.live_bytes()
            + self.runs.with(|runs| runs.live_bytes())
            + self.scopes.live_bytes()
            + self
                .aggregates
                .as_deref()
                .map_or(0, crate::heap::cells::Cells::live_bytes)
            + self.strings.live_bytes()
            + self.bigints.live_bytes()
    }

    /// The bytes made since the last sweep, the lines filled beyond those it left live.
    pub(crate) fn allocated_since_sweep(&self) -> usize {
        self.heap_bytes().saturating_sub(self.old_bytes())
    }

    /// The bytes of every cage, live lines and what has been made since.
    pub(crate) fn heap_bytes(&self) -> usize {
        self.objects.memory()
            + self.runs.with(|runs| runs.memory())
            + self.scopes.memory()
            + self
                .aggregates
                .as_deref()
                .map_or(0, crate::heap::cells::Cells::memory)
            + self.bigints.memory()
            + self.strings.cage_bytes()
    }

    /// What [`Engine::heap_usage`] answers, from counters alone.
    ///
    /// A buffer's bytes and the host's memory are not the heap's.
    pub(crate) fn heap_held(&self) -> (usize, usize) {
        let outside = self.strings.external_bytes() + self.incremental.walked_outside;
        let used = self.heap_bytes() + outside;
        let held = self.objects.held_bytes()
            + self.runs.with(|runs| runs.held_bytes())
            + self.scopes.held_bytes()
            + self
                .aggregates
                .as_deref()
                .map_or(0, crate::heap::cells::Cells::held_bytes)
            + self.bigints.held_bytes()
            + self.strings.held_bytes();
        (used, (held + outside).max(used))
    }

    /// What the heap holds, from counters and the last walk ([`Engine::walk_memory`]).
    ///
    /// Includes the old set's garbage between majors.
    pub(crate) fn heap_figure(&self) -> usize {
        self.counted_bytes() + self.incremental.walked_outside
    }

    /// The part of [`Engine::heap_figure`] its counters give, the buffers' bytes among them.
    pub(super) fn counted_bytes(&self) -> usize {
        self.heap_bytes()
            + self.strings.external_bytes()
            + self.external_bytes
            + self.buffers_held()
            // Lists a built-in's loop may grow with no end, the jobs it queues and what it roots.
            + self.jit.jobs_bytes()
            + self.roots.capacity() * size_of::<Value>()
            + self.waits_bytes()
    }

    /// The timers a host has set and the `Atomics.waitAsync`s not yet answered, which a loop may
    /// set with no end and nothing else holds a count of.
    pub(crate) fn waits_bytes(&self) -> usize {
        self.timers.memory() + self.waiters.len() * crate::builtins::atomics::WAITER_BYTES
    }

    /// What the buffers hold, from counters.
    pub(crate) fn buffers_held(&self) -> usize {
        self.incremental.buffers_at_major + self.buffer_bytes
    }

    /// One collection, minor or major, as [`Engine::collect`] makes it.
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub(super) fn collect_once(&mut self) {
        self.finish_deferred_sweep();
        // Nothing the collection frees, moves or names again is read by a graph's build on the
        // builder's thread meanwhile (`jit::view::Gate`).
        self.jit_stop_graphs();
        // The agent the tasks of its phases are, where a host's pool runs them.
        let _collecting = crate::host::tasks::collecting_for(self.agent());
        let started = crate::os::time::Instant::now();
        let (before, old_before) = (self.heap_bytes(), self.old_bytes());
        // A trace's `usedHeapSizeBefore`, where a host records one.
        let used_before = if self.incremental.records.is_some() {
            self.heap_held().0
        } else {
            0
        };
        // The heap profiler's cells sampled since it last looked, placed before any can die. And
        // the CPU profile's copied samples named, before a body or an id they hold can go.
        if self.incremental.sampler.is_some() {
            self.take_heap_samples();
        }
        if self.profiler.is_some() {
            self.take_raw_samples();
        }
        self.incremental.collecting = true;
        #[cfg(any(unix, windows))]
        if self.profiler.is_some() {
            self.profile_collecting(true);
        }
        // What this one collection spends by phase and marks, for `--trace-gc`.
        let (phases_before, marked_before, remembered_before) =
            (self.gc_phases, self.gc_marked, self.gc_remembered);
        // A cycle under way is finished by this collection (`engine::cycle`), its marking with it.
        let cycle = self
            .incremental
            .cycle
            .as_ref()
            .map(|cycle| (cycle.slices, cycle.marking, cycle.longest, cycle.began));
        let allocated = self.allocations;
        // For `--trace-gc`, what this thread retired and spent, so a pause that differs from the
        // last for the same marking says whether the machine's clock or its memory made it so.
        let counted = if crate::switches::trace_gc() {
            crate::host::profile::thread_counters()
        } else {
            None
        };
        // The collector's own frames are built next, on stack that the scan of compiled code's
        // roots reads.
        crate::heap::stack::clear_below();
        // The bodies the dead objects' watches set invalid are written after the dead bodies went.
        self.watches.with(crate::heap::watch::Watches::hold_patches);
        self.collect_inner();
        let after = crate::os::time::Instant::now();
        // What a collection queues, a registry's cleanups, a host's finalizers and deaths, is owed
        // before the next job.
        self.owe_between_jobs();
        self.jit_after_collection();
        if self.was_major && crate::switches::env("ROCKJUMPER_GC_HEAP_CENSUS").is_some() {
            self.note_census();
        }
        // `ROCKJUMPER_GC_MEMORY_REPORT=peak`, the report at the largest heap a major collection left,
        // too, since at the end a run that let a realm go has given it all back.
        if self.was_major
            && crate::switches::env_text("ROCKJUMPER_GC_MEMORY_REPORT")
                .is_ok_and(|held| held == "peak")
        {
            let held = self.objects.memory()
                + self.strings.memory()
                + self.shapes.memory()
                + self.codes.memory()
                + self.scopes.memory()
                + self.functions.memory();
            if held > self.memory_peak {
                self.memory_peak = held;
                eprintln!(
                    "[memory] the largest a major collection has left so far, at {:.0} ms:",
                    crate::switches::since_start()
                );
                self.report_memory();
                eprintln!("  {}", self.code_report());
                eprintln!("  {}", self.shape_report());
                eprintln!("  {}", self.function_report());
                // And with `ROCKJUMPER_GC_HEAP_CENSUS`, the objects by what they are, since a
                // browser's tab never reaches the shell's report at exit.
                if let Some((_, text)) = &self.census_peak {
                    eprint!("{text}");
                }
            }
        }
        // Bytecode that has sat through enough whole major collections unrun, back to its stub. A
        // major in part is a short pause the walk over every code would lengthen by a tenth.
        if self.was_major && !self.was_part {
            self.flush_old_bytecode();
        }
        // The code of the patterns and the wasm functions the collection let go of, back.
        self.regexp_code.take_returned();
        if let Some(backend) = self.wasm.as_mut().and_then(|wasm| wasm.backend.as_mut()) {
            backend.take_returned();
        }
        self.gc_phases[9] += after.elapsed();
        self.incremental.collecting = false;
        #[cfg(any(unix, windows))]
        if self.profiler.is_some() {
            self.profile_collecting(false);
        }
        let held = Collected {
            started,
            before,
            old_before,
            used_before,
            phases_before,
            marked_before,
            remembered_before,
            cycle,
            allocated,
            counted,
        };
        // A cycle's sweep left for later (`Config::defer_sweep`), what follows a collection, the
        // pacer, the next threshold, the trace, follows its sweep, which weighs the heap.
        if let Some(deferred) = self.incremental.deferred_sweep.as_mut() {
            deferred.held = Some((held, started.elapsed()));
            return;
        }
        self.after_collection(&held, started.elapsed());
    }

    /// What follows a collection ([`Engine::collect_once`]), timing, pacing and the trace.
    ///
    /// After a deferred sweep, after that sweep ([`Engine::finish_deferred_sweep`]).
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub(super) fn after_collection(&mut self, held: &Collected, took: std::time::Duration) {
        let Collected {
            started,
            before,
            old_before,
            used_before,
            phases_before,
            marked_before,
            remembered_before,
            cycle,
            allocated,
            counted,
        } = *held;
        self.gc_time += took;
        if self.incremental.records.is_some() {
            let (kind, reason, promoted) = if self.was_major {
                (crate::host::memory::GcKind::Major, self.was_why, 0)
            } else {
                // The reasons for a minor collection, the young set spent, or a task the host gave
                // time.
                let reason = if self.incremental.in_idle {
                    "idle task"
                } else {
                    "allocation failure"
                };
                (
                    crate::host::memory::GcKind::Minor,
                    reason,
                    self.old_bytes().saturating_sub(old_before),
                )
            };
            let spent =
                std::array::from_fn(|at| self.gc_phases[at].saturating_sub(phases_before[at]));
            self.note_gc(
                kind,
                reason,
                started,
                used_before,
                promoted,
                spent,
                self.gc_marked - marked_before,
            );
        }
        // What of the pause grows with what was allocated, the marking, the sweep and what the dead
        // owned, and what does not, the roots, the remembered set, the layouts.
        let grows = [2, 4, 5]
            .iter()
            .map(|&phase| self.gc_phases[phase].saturating_sub(phases_before[phase]))
            .sum::<std::time::Duration>();
        let since = self
            .collected_last
            .replace(started)
            .map_or(std::time::Duration::ZERO, |last| {
                started.saturating_duration_since(last)
            });
        self.bound_young(allocated, took, grows);
        self.spread_young(allocated, since);
        // What the collection spent on what is not collecting, the check of the host's budget and
        // `ROCKJUMPER_GC_VERIFY_HEAP`'s marking, which no estimate of the next finish should count.
        let aside = std::mem::take(&mut self.incremental.aside);
        if self.was_major {
            // What the next idle period must fit, and the price of the next major, marking with
            // finish.
            let whole =
                took + cycle.map_or(std::time::Duration::ZERO, |(_, marking, _, _)| marking);
            self.last_major_pause = whole;
            self.pacer.major_done(before, self.old_bytes(), whole);
            // And what the next cycle's finish has to, the collection once its marking was done.
            if let Some(marked) = self.incremental.marked_at.take() {
                self.incremental.major_tail = marked.elapsed().saturating_sub(aside);
            }
        } else {
            // Kept is what survived, every survivor is promoted.
            self.pacer.minor_done(
                before.saturating_sub(old_before),
                self.heap_bytes().saturating_sub(old_before),
            );
        }
        // A futile minor is not run, decided here so no limit decides by a hair.
        let futile = self.gc_stress == 0 && self.pacer.minor_futile(&self.config);
        // Nor the minor whose room would take the old set past its most, where the major that
        // follows can be a cycle. A cold heap of young cells made old in its first pause cost as
        // much as the major, so the room is walked in flushes as a futile one's is.
        let near_most = !futile && self.nears_most();
        if futile || near_most {
            // The room shared between the counter and the strings' growth as the heap is, and no
            // more than the host lets a program allocate between two collections.
            let (heap, text) = (self.heap_bytes(), self.strings.cage_bytes());
            let room = self
                .pacer
                .most(&self.config)
                .saturating_sub(heap)
                .min(self.config.young_limit);
            let text_room = (room as f64 * text as f64 / heap.max(1) as f64) as usize;
            self.gc_threshold = self.gc_threshold.max(
                (room - text_room) / (ALLOCATION_GRANULES as usize * crate::heap::cage::GRANULE),
            );
            self.strings.allow_growth(text_room);
            // Not the helpers', since without a minor inside it the finish would mark every young
            // cell the window kept.
            self.force_major = true;
            self.major_why = if futile { MINORS_FUTILE } else { NEAR_MOST };
            self.pace_to_budget(self.heap_figure(), self.memory_budget());
            // Under `--flush-young` the room is walked a flush every [`FLUSH_EVERY`] allocations,
            // the cycle begun early, but not below [`FLUSH_FROM`] of old set.
            self.flushing =
                self.force_major && self.flushes() && (self.pacer.left >= FLUSH_FROM || near_most);
            if self.flushing {
                self.flush_left = self.gc_threshold.saturating_sub(self.cycle_made);
                self.gc_threshold = self.gc_threshold.min(FLUSH_EVERY);
            }
        } else {
            // The measuring minor measures on what a flush holds, not on all the young the pace
            // allows.
            if self.flushing && self.gc_stress == 0 && self.pacer.measures() {
                self.gc_threshold = self.gc_threshold.min(FLUSH_EVERY);
            }
            self.flushing = false;
        }
        // Ropes and views get a window of their own while flushes make them old, always under
        // `ROCKJUMPER_GC_STRESS_CONCURRENT`.
        self.keep_rope_window(
            self.flushing || self.flushes() && crate::switches::concurrent_stress(),
        );
        let mut stepped = String::new();
        if let Some((slices, marking, longest, began)) = cycle {
            let stats = &mut self.incremental.stats;
            stats.longest_finish = stats.longest_finish.max(took);
            if self.incremental.in_idle {
                stats.finished_idle += 1;
            } else {
                stats.finished_due += 1;
            }
            if crate::switches::trace_gc() {
                stepped = format!(
                    " (+ {:.1} ms in {slices} steps since start of marking, biggest step {:.1} ms, walltime since start of marking {:.0} ms)",
                    marking.as_secs_f64() * 1e3,
                    longest.as_secs_f64() * 1e3,
                    began.elapsed().as_secs_f64() * 1e3
                );
            }
        }
        self.say_root_census();
        if crate::switches::trace_gc() {
            // Once, where the trace's clock starts on the wall's, so a tab's collections can be
            // laid against the page's own times.
            static EPOCH: std::sync::Once = std::sync::Once::new();
            // As `--trace-gc` prints, each cage's bytes before and after, the old set and the time.
            let kind = if self.was_major {
                format!("Mark-sweep ({})", self.was_why)
            } else {
                "Scavenge".to_string()
            };
            EPOCH.call_once(|| {
                eprintln!(
                    "[{}:0x0] trace-gc: 0 ms is {:.0} ms since the Unix epoch",
                    std::process::id(),
                    crate::switches::start().1
                );
            });
            // And where the blocks are, a cage each, objects, runs, scopes, strings, as handed out,
            // free, and holding their memory, what a resident set is made of.
            let blocks = |[used, free, resident]: [usize; 3]| {
                format!("{}/{}/{}", used >> 20, free >> 20, resident >> 20)
            };
            // And how much of what a major marked two in a row left marked ([`Settled`]).
            let settled = self
                .incremental
                .settled
                .as_ref()
                .filter(|_| self.was_major)
                .map_or_else(String::new, |settled| {
                    format!(
                        "; settled {} of {} cells",
                        settled.cells[1], settled.cells[0]
                    )
                });
            let clock = match (counted, crate::host::profile::thread_counters()) {
                (Some((instructions, cycles)), Some((now_instructions, now_cycles))) => {
                    let (instructions, cycles) = (
                        (now_instructions - instructions) as f64,
                        (now_cycles - cycles) as f64,
                    );
                    format!(
                        "  this thread: {:.1} M cycles at {:.2} GHz, IPC {:.2}",
                        cycles / 1e6,
                        cycles / took.as_secs_f64() / 1e9,
                        instructions / cycles.max(1.0)
                    )
                }
                _ => String::new(),
            };
            // And where this collection's time went, by phase, and how many objects it marked.
            let phases: Vec<String> = GC_PHASES
                .iter()
                .zip(self.gc_phases.iter().zip(phases_before.iter()))
                .map(|(name, (now, then))| {
                    format!(
                        "{name} {:.2}",
                        now.saturating_sub(*then).as_secs_f64() * 1e3
                    )
                })
                .collect();
            eprintln!(
                "[{}:0x0] {:10.1} ms: {} {:.1} ({:.1}) -> {:.1} ({:.1}) MB, {:.2} / 0.00 ms{stepped}  blocks MB used/free/resident: objects {} runs {} scopes {} strings {}  phases ms: {}; {} objects marked; remembered objects/scopes/functions/codes/tables {}{settled}{clock}",
                std::process::id(),
                crate::switches::since_start(),
                kind,
                before as f64 / 1e6,
                old_before as f64 / 1e6,
                self.heap_bytes() as f64 / 1e6,
                self.old_bytes() as f64 / 1e6,
                took.as_secs_f64() * 1e3,
                blocks(self.objects.block_report()),
                blocks(self.runs.with(|runs| runs.block_report())),
                blocks(self.scopes.block_report()),
                blocks(self.strings.block_report()),
                phases.join(", "),
                self.gc_marked - marked_before,
                // What the minor collection walked of the old set because the barrier remembered
                // it.
                self.gc_remembered
                    .iter()
                    .zip(remembered_before)
                    .map(|(now, then)| (now - then).to_string())
                    .collect::<Vec<_>>()
                    .join("/"),
            );
            // And what the cycle it finished counted.
            if let Some(counts) = self.incremental.counted.take() {
                let spent =
                    std::array::from_fn(|at| self.gc_phases[at].saturating_sub(phases_before[at]));
                let wall = cycle.map_or(std::time::Duration::ZERO, |(.., began)| {
                    started.duration_since(began)
                });
                cycle::say(&counts, before, wall, took, &spent);
            }
        }
    }

    /// The bytecode body a function object runs, read before its cell is swept.
    ///
    /// [`Code::dead_callee_body`]: crate::bytecode::Code::dead_callee_body
    pub(super) fn body_of_function(&self, raw: u32) -> Option<u32> {
        let ObjectData::Function { state, .. } =
            *self.objects.try_get(ObjectId::from_raw(raw))?.data()
        else {
            return None;
        };
        match self.functions.try_get(state)?.kind {
            FunctionKind::Js { code, .. } => Some(code.raw()),
            _ => None,
        }
    }

    /// `ROCKJUMPER_GC_TRACE_ROOTS`, which root source first marked what, after each collection.
    ///
    /// Only the per-collection answer shows one source growing while every other stands still.
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub(super) fn say_root_census(&self) {
        if !crate::switches::root_report() {
            return;
        }
        let counts = crate::switches::root_counts();
        let times = crate::switches::root_times();
        let line: Vec<String> = counts
            .iter()
            .zip(times.iter().chain(std::iter::repeat(&0)))
            .map(
                |((what, count), &nanos)| match what.strip_prefix("  ... ") {
                    Some(part) => format!("({part} {count})"),
                    None => format!("{what} {count} {:.0}µs", nanos as f64 / 1e3),
                },
            )
            .collect();
        eprintln!(
            "[roots] collection {:>4}  {}",
            self.collections,
            line.join(", ")
        );
    }

    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub(super) fn collect_inner(&mut self) {
        // For `--prof`, every sample taken from here to the end of the collection says `GC`.
        let _marked = crate::atlas::Marked::new(crate::atlas::GC);
        let entered = crate::os::time::Instant::now();
        // A marking on the helpers stops before this pause touches anything they read.
        self.take_marking();
        // Bury what earlier sweeps left, at least half each time, so two collections' worth at most
        // remain.
        self.bury_some(BURIED_AT_A_TIME.max(self.graveyard.len() / 2));
        if crate::jit::reporting() {
            self.name_native_callers();
        }
        // Whether the program's own allocation or its helpers asked for this one, and not a host.
        let asked_by_program = self.gc_pending;
        self.collection_taken();
        self.collections += 1;
        // What was made since the last sweep, before this one makes the survivors old.
        self.bytes_made_before += self.allocated_since_sweep() as u64;
        let ticked = self.ticks();
        // The heap at a local maximum, only when asked, since `memory()` walks every live object.
        if self.heap_trace {
            let before = self.memory();
            self.peak_heap = self.peak_heap.max(before);
            eprintln!(
                "[heap] collection {:>4}  heap {:>8.1} MiB  resident {:>8.1} MiB  objects {} in {} granules  strings {}  codes {}",
                self.collections,
                before as f64 / (1024.0 * 1024.0),
                // The resident set beside the heap, which can differ from it many times over, so a
                // trace can say whether a peak is the engine's or the allocator's.
                Self::resident() as f64 / (1024.0 * 1024.0),
                self.objects.len(),
                self.objects.room_granules(),
                self.strings.len(),
                self.codes.len(),
            );
        }
        // Every call record at once, since a collection can hand an object id on.
        self.retire_call_records();
        self.enum_cache.clear();
        self.enum_nothing.clear();
        self.regexp_prefix = None;
        self.split_cache.clear();
        self.array_sites.clear();
        for &place in &std::mem::take(&mut self.shared_runs) {
            // SAFETY: a literal of a body, which the engine never frees.
            unsafe { (*place).store(0, std::sync::atomic::Ordering::Relaxed) };
        }
        self.json_expected.clear();
        self.json_plans.clear();
        self.json_answers.clear();
        self.date_cache.forget_parsed();

        // Most collections are minor, a major every [`major_every`], skipped where it could free
        // nothing but for one every `QUIET_MAJORS` periods ([`OldSetPacer`] adds the cost rule).
        let every = MAJOR_EVERY;
        let period = ticked && (self.major_clock - 1).is_multiple_of(every);
        let held = self.last_live
            <= self.major_settled
                + QUIET_GROWTH.max((self.major_settled as f64 * QUIET_SHARE) as usize);
        let dear = self.last_major_pause.as_nanos() as f64
            > self.config.old_overhead * self.pacer.ended.elapsed().as_nanos() as f64;
        let within = self.majors > 0 && self.major_clock - self.last_major < every * QUIET_MAJORS;
        // A period's end passed over for little growth alone is owed, and comes with the collection
        // that finds the old set grown, not a period later, by when it would have grown as much
        // again. Not one the rules before would have passed over too, which stays passed over.
        let little = self.pacer.grown_little(self.old_bytes());
        self.major_owed |= period && within && little && !held && !dear;
        let due = period || ticked && self.major_owed && !little;
        let quiet = due && within && (little || held || dear);
        // A cycle under way is finished by whatever collection comes next (`engine::cycle`), the
        // major collection it is, its marking done in this pause.
        let finishing = self.incremental.cycle.take();
        let forced = std::mem::take(&mut self.force_major);
        let why = std::mem::take(&mut self.major_why);
        let minor = finishing.is_none()
            && !crate::switches::major_only()
            && !forced
            && !self.made_old
            && (!due || quiet || self.defers_major());
        // Marks are kept for majors in part where they are asked for and the old set is large
        // enough for one to pay.
        let (from, share) = self
            .incremental
            .partial_rule
            .unwrap_or((PARTIAL_FROM, SETTLED_SHARE));
        let keeping = self.config.partial_majors > 0 && self.pacer.left >= from;
        // The counter's major marks only what came after the last one, where most of what the last
        // major marked is settled and nothing was made old unmarked.
        let part = !minor
            && finishing.is_none()
            && !forced
            && !self.made_old
            && !crate::switches::major_only()
            && keeping
            && self.incremental.settled.as_ref().is_some_and(|settled| {
                settled.ready
                    && settled.parts < self.config.partial_majors
                    && settled.cells[1] * 100 >= settled.cells[0] * share
            });
        // Number strings live through minors and are forgotten at majors.
        if !minor {
            self.number_strings.fill(rockjumper_jit::abi::NumberString {
                bits: 0,
                id: StringId::NONE.raw(),
            });
        }
        self.was_major = !minor;
        self.was_part = part;
        // This one's sweep marks the lines of what was made old where it stood.
        if !minor {
            self.made_old = false;
        }
        if self.incremental.heap_ids.is_some() {
            self.heap_ids_before_marking();
        }
        self.was_why = if minor {
            ""
        } else if finishing.is_some() {
            "a cycle's marking done"
        } else if forced {
            why
        } else if crate::switches::major_only() {
            "majors only"
        } else if part {
            "the counter, in part"
        } else {
            "the counter"
        };
        // `ROCKJUMPER_COUNTERS`, the rest of the collection is the collector's, minor or major.
        let _counted = crate::counters::enter(if minor {
            crate::counters::Phase::Minor
        } else {
            crate::counters::Phase::Major
        });
        // `new RegExp` patterns are roots through minors and aged at majors.
        if !minor && !part {
            self.age_regexp_cache();
        }
        if finishing.is_none() && census_wanted() {
            self.note_made();
            if census::wanted() {
                self.census_young(!minor);
            }
        }
        if !minor {
            self.majors += 1;
            self.last_major = self.major_clock;
            self.major_owed = false;
            // A cycle's marks are this collection's, so far as its marking went.
            if finishing.is_none() {
                if keeping && self.listing().is_some() {
                    self.before_major(part);
                }
                if !part {
                    self.clear_all_marks();
                }
            }
        } else if crate::switches::verify_cards() {
            self.objects.keep_old_marks();
        }

        let mut clock = crate::os::time::Instant::now();
        self.gc_phases[7] += clock - entered;
        crate::counters::lap(7, !minor);
        let mut lap = |phases: &mut [std::time::Duration; GC_PHASES.len()], which: usize| {
            let now = crate::os::time::Instant::now();
            phases[which] += now - clock;
            clock = now;
            // `ROCKJUMPER_COUNTERS`, the same parts in instructions.
            crate::counters::lap(which, !minor);
        };
        let tracking = self.gc_stress != 0 && !crate::switches::gc_share();
        let finished_cycle = finishing.is_some();
        let marking_done = finishing.as_ref().is_some_and(|cycle| cycle.done);
        let (mut tracer, mut counts) = match finishing {
            Some(cycle) => (cycle.tracer, cycle.counts),
            None => (
                Tracer {
                    tracking,
                    minor,
                    ..Tracer::default()
                },
                None,
            ),
        };
        if !minor && crate::switches::retaining_path() {
            tracer.tracking = true;
            tracer.parents = Some(std::collections::HashMap::new());
        }
        let walking = crate::os::time::Instant::now();
        if finished_cycle {
            self.finish_wasm_collection();
            // From here every cell is the finish's to mark, young ones too, what the program did
            // since the cycle's marking walked it, which no barrier saw, and the cells it left.
            tracer.deferring = false;
            let again = self.walk_again(&mut tracer);
            if let Some(counts) = counts.as_deref_mut() {
                counts.again = again;
            }
            self.walk_deferred(&mut tracer);
        } else {
            // In part the store is held whole, an old entry is not walked to reach another.
            self.begin_wasm_collection(!minor && !part);
        }
        self.mark_roots(&mut tracer);
        self.note_root_logs_read();
        // What finishing walked again (`engine::cycle`), to here where the cycle's marking was not
        // done, the rest of it being the drain's, to the marking's end where it was.
        if finished_cycle && !marking_done {
            self.incremental.again = walking.elapsed();
        }
        // What was made in the arenas since the last collection, for a major in part to walk.
        if minor
            && self.listing().is_some()
            && let Some(mut settled) = self.incremental.settled.take()
        {
            settled.note_made(self);
            self.incremental.settled = Some(settled);
        }
        // A fresh layout may name young prototypes and names, which a minor collection keeps.
        let fresh = self.shapes.take_fresh();
        tracer.from(12);
        if minor {
            for &(proto, key) in &fresh {
                tracer.object(proto);
                tracer.key(key);
            }
            // A symbol dies only at a major, and a stale word on the stack may name one nothing
            // holds there, so each new one keeps its description until then.
            let young = self.symbols.take_young();
            if let Some(settled) = self.listing() {
                settled.symbols_made.extend_from_slice(&young);
            }
            for symbol in young {
                tracer.symbol(symbol);
            }
        }
        lap(&mut self.gc_phases, 0);
        if minor {
            // The remembered set, its marks cleared so the walk, queued for every core, happens
            // again.
            tracer.from(13);
            let dirty = self.objects.old_dirty();
            self.gc_remembered[0] += dirty.len() as u64;
            if let Some(settled) = self.listing() {
                settled.objects_written.extend_from_slice(&dirty);
            }
            for id in dirty {
                self.objects.unmark(id);
                tracer.object(id);
            }
            tracer.from(14);
            let dirty = self.scopes.old_dirty();
            self.gc_remembered[1] += dirty.len() as u64;
            if let Some(settled) = self.listing() {
                settled.scopes_written.extend_from_slice(&dirty);
            }
            for id in dirty {
                self.scopes.unmark(id);
                tracer.scope(id);
            }
            if let Some(cells) = self.aggregates.as_deref_mut() {
                let dirty = cells.old_dirty();
                let listing = self.incremental.settled.as_deref_mut();
                if let Some(settled) = listing.filter(|settled| settled.armed) {
                    settled.aggregates_written.extend_from_slice(&dirty);
                }
                for id in dirty {
                    cells.unmark(id);
                    tracer.aggregate(id);
                }
            }
            tracer.from(15);
            let dirty = self.functions.old_dirty();
            self.gc_remembered[2] += dirty.len() as u64;
            if let Some(settled) = self.listing() {
                settled.functions_written.extend_from_slice(&dirty);
            }
            for id in dirty {
                self.functions.unmark(id);
                tracer.function(id);
            }
            // Every body, since `Code::source_text` is a `Cell` written without `Arena::get_mut`,
            // and bodies are few.
            tracer.from(16);
            let dirty = self.codes.old_dirty();
            self.gc_remembered[3] += dirty.len() as u64;
            if let Some(settled) = self.listing() {
                settled.codes_written.extend_from_slice(&dirty);
            }
            for id in dirty {
                self.codes.unmark(id);
                tracer.code(id);
            }
            // The ropes laid out since the last collection, each an old cell now holding a flat
            // string that may be young (`Strings::lay_out`).
            tracer.from(17);
            let dirty = self.strings.old_dirty();
            if let Some(settled) = self.listing() {
                settled.strings_written.extend_from_slice(&dirty);
            }
            for id in dirty {
                self.strings.unmark(id);
                tracer.string(id);
            }
            // And the side tables written since the last collection, which the barrier cannot see.
            tracer.from(18);
            let dirty: Vec<u32> = self.dirty_internals().collect();
            self.gc_remembered[4] += dirty.len() as u64;
            if let Some(settled) = self.listing() {
                settled.internals_written.extend_from_slice(&dirty);
            }
            for index in dirty {
                self.walk_internal(index, &mut tracer);
            }
        } else if part {
            tracer.from(13);
            tracer.in_part = true;
            self.trace_since_settled(&mut tracer);
        }
        lap(&mut self.gc_phases, 1);
        self.drain(&mut tracer);
        // The cycle's marks are the cages' own from here (`engine::cycle`), counted first, for
        // `--trace-gc`, while they still say which cells were young.
        if finished_cycle {
            if let Some(counts) = counts.as_deref_mut() {
                self.count_young_marked(counts);
            }
            self.incremental.counted = counts;
            self.each_cage(crate::heap::cage::Cage::end_cycle);
        }
        lap(&mut self.gc_phases, 2);
        if !minor {
            self.incremental.marked_at = Some(crate::os::time::Instant::now());
            self.incremental.major_heap = self.heap_bytes();
        }
        if marking_done {
            self.incremental.again = walking.elapsed();
        }
        if finished_cycle {
            tracer.dedup_weak();
        }
        self.settle_weak(&mut tracer, finished_cycle);
        if census::wanted() {
            self.census_kept();
        }
        // An atom whose string no one marked is forgotten (see `mark_roots`), the next program that
        // names it makes it again.
        if !minor {
            let strings = &self.strings;
            self.atom_strings.retain(|_, &mut id| strings.is_marked(id));
        }
        self.forget_dead_keys(minor);
        // What a collection marked is old, and a minor one walks it no more (`young_atoms`). What a
        // major one did not mark is gone.
        self.young_atoms.clear();
        self.young_templates.clear();
        if let Some(store) = self.wasm.as_deref_mut() {
            store.young_funcs.clear();
            // What the tables and globals hold is old now. The next write tells the next minor.
            for at in std::mem::take(&mut store.young_tables) {
                if let Some(table) = store.tables.get_mut(at as usize) {
                    table.young = false;
                }
            }
            store.written_globals.clear();
        }
        // Old cells keep their marks through minors, covering survivors before the sweep reuses
        // ids.
        let alive = |raw| self.objects.is_marked(ObjectId::from_raw(raw));
        // The body a dead callee ran, which its site keeps as a hint (`Code::dead_callee_body`),
        // read before the sweep frees the function.
        let body_of = |raw| self.body_of_function(raw);
        let epoch = minor.then_some(self.collections as u8);
        if let Some(epoch) = epoch {
            // A body can be in the list twice over an id a sweep freed and gave again, the second
            // asks it once more, and the epoch keeps it from counting down twice.
            let mut fresh = self.fresh_callees.take();
            fresh.retain(|&id| {
                self.codes.try_get(id).is_some_and(|code| {
                    code.forget_young_callees(alive, body_of, epoch);
                    code.has_young_callees()
                })
            });
            *self.fresh_callees.borrow_mut() = fresh;
            self.compilation_cache.forget_young_callees(alive, epoch);
        } else {
            self.each_body_on_every_core(|engine, id| {
                engine.codes.get(id).forget_callees(
                    |raw| engine.objects.is_marked(ObjectId::from_raw(raw)),
                    |raw| engine.body_of_function(raw),
                );
            });
            self.fresh_callees.borrow_mut().clear();
            self.compilation_cache.forget_callees(alive, None);
        }
        self.forget_dead_callees();
        // A dead function a body's compile last asked for is forgotten before its id is reused.
        let objects = &self.objects;
        self.jit.asked_for.retain(|_, &mut function| {
            objects.try_get(function).is_some() && objects.is_marked(function)
        });
        // A dead maker is forgotten before its id is reused.
        self.shapes.forget_dead_makers(|constructor| {
            objects.try_get(constructor).is_some() && objects.is_marked(constructor)
        });
        for entry in &self.eval_cache {
            if let Some(template) = &entry.template {
                template.forget_callees(
                    &mut |raw| self.objects.is_marked(ObjectId::from_raw(raw)),
                    epoch,
                );
            }
        }
        // Marking is over, weak tables settled and realms reached through them traced, so a realm
        // nothing reached is gone, with its modules, before the sweep frees what it held.
        if !minor {
            self.free_dead_realms(&tracer);
            self.free_dead_wasm();
        }
        if let Some(parents) = tracer.parents.take() {
            self.report_retaining_paths(&parents);
            self.report_realm_paths(&tracer.realm_reachers, &parents);
        }
        // The heap profiler's samples whose cells died, before a sweep can give their handles on,
        // and the ids of what died, for the same reason.
        if self.incremental.sampler.is_some() {
            self.forget_dead_heap_samples(minor);
        }
        if self.incremental.heap_ids.is_some() {
            self.heap_ids_after_marking(minor);
        }
        lap(&mut self.gc_phases, 3);
        // What a major weighs the heap with, at least what the heap holds where a cycle marked.
        // In part what the walk passed is not the heap, so the heap is weighed as after a minor.
        let marked = (!minor && !part).then_some(tracer.outside);
        self.gc_marked += tracer.counted as u64;
        if !minor {
            self.jit_major_marked();
        }
        // These marks are where the next major in part begins.
        if !minor && !finished_cycle && keeping {
            self.settle_now(part, share);
        } else if !minor {
            self.incremental.settled = None;
        }
        // While the written lists are kept, compiled code remembers every write into an old cell
        // as the engine's own writes do.
        let listed = self.listing().is_some();
        self.objects.cage_mut().set_keeping(listed);
        if minor {
            self.last_minor_marked = tracer.counted;
        } else {
            self.last_marked = tracer.counted;
        }
        if minor && crate::switches::verify_cards() {
            self.verify_cards();
            self.objects.forget_old_marks();
        }
        if crate::switches::verify_fields() {
            self.verify_fields();
        }

        // The sweep on every core, the five cages' blocks over the helpers while this thread sweeps
        // the arenas. A minor sweep looks only at blocks allocated since.
        if !minor && self.was_why == REALM_WENT {
            self.each_cage(crate::heap::cage::Cage::hold_free_blocks);
        }
        let mut plans = [
            self.objects.plan_sweep(minor),
            self.scopes.plan_sweep(minor),
            self.runs.with(|runs| runs.plan_sweep(minor)),
            self.bigints.plan_sweep(minor),
            self.strings.plan_sweep(minor),
        ];
        let mut aggregates_plan = self
            .aggregates
            .as_deref_mut()
            .map(|cells| cells.plan_sweep(minor));
        // A cycle's sweep is left to the next due collection, where allocation asked for it. Not
        // under collection stress, whose next is one allocation away and would find that one in a
        // free block of its own, the others held back until the sweep.
        let defer = !minor
            && finished_cycle
            && asked_by_program
            && !forced
            && !self.incremental.in_idle
            && self.gc_stress == 0
            && self.defers_sweep();
        let (symbols_died, codes_freed, closures) = if defer {
            self.each_cage(crate::heap::cage::Cage::defer_sweep);
            self.sweep_arenas(minor, part)
        } else {
            self.sweep_plans(&mut plans, aggregates_plan.as_mut(), |engine| {
                engine.sweep_arenas(minor, part)
            })
        };
        lap(&mut self.gc_phases, 4);
        let objects_died = if defer {
            self.strings.forget_dead_names();
            let strings = &self.strings;
            self.regexp_literals.retain(|&(pattern, letters), _| {
                strings.is_live(pattern) && strings.is_live(letters)
            });
            self.young_literals.clear();
            self.settle_root_logs();
            self.incremental.deferred_sweep = Some(DeferredSweep {
                plans,
                aggregates: aggregates_plan,
                marked,
                finished_cycle,
                held: None,
            });
            // Which objects died is the deferred sweep's to count, the caches below forget as where
            // some did, which after a cycle is all but certain.
            1
        } else {
            self.finish_cage_sweeps(minor, part, plans, aggregates_plan.as_ref())
        };
        if !closures.is_empty() {
            self.release_host_closures(&closures);
        }
        self.jit.codes_died |= codes_freed > 0;
        lap(&mut self.gc_phases, 5);
        // The compiled patterns no expression and no literal reached. A minor collection traces too
        // little to say, so only a major one sweeps the table.
        if !minor && !part {
            self.patterns.sweep();
            self.unswept_bytes = 0;
            self.shapes.forget_own_made();
            // A program the eval cache has not handed out since the last major goes, so a text
            // evaluated once is not held for ever.
            self.eval_cache
                .retain_mut(|entry| std::mem::take(&mut entry.used));
        }
        // Layout caches are weak, cleared after a major before their ids can be reused. A major in
        // part frees no layout.
        if !minor && !part {
            let shapes = &self.shapes;
            self.slack.retain(|_, slack| shapes.is_marked(slack.root));
            self.host_classes
                .forget_dead_layouts(|shape| shapes.is_marked(shape));
            for realm in std::iter::once(&mut self.realm).chain(self.realms.iter_mut().flatten()) {
                let closures = realm.closure_shapes.iter_mut();
                for shape in closures.chain([
                    &mut realm.arguments_shape,
                    &mut realm.arguments_shape_strict,
                    &mut realm.regexp_instance_shape,
                    &mut realm.regexp_last_index_ints,
                    &mut realm.regexp_result_shape,
                    &mut realm.regexp_result_fits,
                    &mut realm.iter_result_shape,
                    &mut realm.data_descriptor_shape,
                    &mut realm.accessor_descriptor_shape,
                    &mut realm.parts_shape,
                    &mut realm.parts_source_shape,
                    &mut realm.segment_shape,
                    &mut realm.segment_word_shape,
                    &mut realm.array_iterator_shape,
                    &mut realm.string_iterator_shape,
                    &mut realm.promise_shape,
                    &mut realm.async_object_shape,
                    &mut realm.proxy_shape,
                ]) {
                    if shape.is_some() && !self.shapes.is_marked(*shape) {
                        *shape = ShapeId::NONE;
                    }
                }
                for found in &realm.protected {
                    let shape = found.get().shape;
                    if shape.is_some() && !self.shapes.is_marked(shape) {
                        found.set(crate::realm::Found::NONE);
                    }
                }
                let absent = realm.then_absent_at.get();
                if absent.is_some() && !self.shapes.is_marked(absent) {
                    realm.then_absent_at.set(ShapeId::NONE);
                }
                for at in &realm.typed_species_at {
                    let found = at.get();
                    let shapes = [found.object, found.prototype, found.constructor, found.base];
                    if shapes
                        .into_iter()
                        .any(|shape| shape.is_some() && !self.shapes.is_marked(shape))
                    {
                        at.set(crate::realm::TypedSpeciesAt::NONE);
                    }
                }
            }
            self.jit_world_layouts_swept();
        }
        // A swept layout's or object's id goes to the next one made, so after a major that freed
        // either, every cache line proves what it knows. A minor frees neither.
        if !minor && ((!part && self.shapes.sweep() > 0) || objects_died > 0 || symbols_died > 0) {
            self.forget_layouts();
            self.chain_specials = crate::ops::property::ChainSpecials::NONE;
            // The shared table cannot tell which entries died, so it is emptied.
            if let Some(table) = &mut self.known {
                debug_assert!(
                    table.iter().all(|entry| [entry.shape, entry.next]
                        .into_iter()
                        .all(|shape| !self.shapes.holds(shape)
                            || !self.shapes.get(shape).unlearned_dictionary())),
                    "the shared table learned a dictionary's layout it did not mark"
                );
                table.fill(Known::EMPTY);
            }
            if let Some(table) = &mut self.instances {
                table.fill(Instance::EMPTY);
                self.instance_index.clear();
                self.instances_changed = self.instances_changed.wrapping_add(1);
                *self.instances_copy.get_mut() = None;
            }
            self.untagged.fill((ShapeId::NONE, 0));
            self.primitive_ways.fill(PrimitiveWay::EMPTY);
            if let Some(table) = &mut self.creations {
                table.fill(Creation::EMPTY);
            }
        } else if let Some(table) = &mut self.known {
            // Strings die in any collection, so entries keyed by a dead string are dropped, a minor
            // looking at `known_young` alone.
            let strings = &self.strings;
            let dead = |entry: &Known| {
                entry.key & !u64::from(u32::MAX) == rockjumper_jit::layout::KNOWN_NAME_KIND
                    && !strings.is_live(StringId::from_raw(entry.key as u32))
            };
            if minor && self.known_young.len() <= KNOWN_YOUNG_MOST {
                for &at in self.known_young.iter() {
                    let entry = &mut table[at as usize];
                    if dead(entry) {
                        *entry = Known::EMPTY;
                    }
                }
            } else {
                for entry in table.iter_mut() {
                    if dead(entry) {
                        *entry = Known::EMPTY;
                    }
                }
            }
        }
        self.known_young.clear();

        lap(&mut self.gc_phases, 6);
        // The deferred sweep weighs the heap, a little allocation later. The side tables written
        // since, which the next minor walks, are this collection's.
        self.dirty_internals.clear();
        if defer {
            self.take_allocations();
            if self.gc_stress == 0 {
                self.gc_threshold = DEFERRED_SWEEP_GAP;
            }
            lap(&mut self.gc_phases, 8);
            return;
        }
        self.settle_after_sweep(minor, marked, finished_cycle, part);
        lap(&mut self.gc_phases, 8);
    }

    /// The plans' blocks swept on every core ([`cage::sweep_planned`]).
    ///
    /// [`cage::sweep_planned`]: crate::heap::cage::sweep_planned
    pub(super) fn sweep_plans<R>(
        &mut self,
        plans: &mut [crate::heap::cage::SweepPlan; 5],
        aggregates: Option<&mut crate::heap::cage::SweepPlan>,
        mine: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let sweepers = [
            self.objects.sweeper(),
            self.scopes.sweeper(),
            self.runs.with(|runs| runs.sweeper()),
            self.bigints.sweeper(),
            self.strings.sweeper(),
        ];
        let aggregates_sweeper = self
            .aggregates
            .as_deref()
            .map(crate::heap::cells::Cells::sweeper);
        let [
            objects_plan,
            scopes_plan,
            runs_plan,
            bigints_plan,
            strings_plan,
        ] = plans;
        let mut planned = vec![
            (sweepers[0], objects_plan),
            (sweepers[1], scopes_plan),
            (sweepers[2], runs_plan),
            (sweepers[3], bigints_plan),
            (sweepers[4], strings_plan),
        ];
        if let (Some(sweeper), Some(plan)) = (aggregates_sweeper, aggregates) {
            planned.push((sweeper, plan));
        }
        crate::heap::cage::sweep_planned(&mut planned, || mine(self))
    }

    /// The cage sweeps finished here, strings first, every dead cell's owner told.
    pub(super) fn finish_cage_sweeps(
        &mut self,
        minor: bool,
        part: bool,
        plans: [crate::heap::cage::SweepPlan; 5],
        aggregates_plan: Option<&crate::heap::cage::SweepPlan>,
    ) -> u32 {
        let [
            objects_plan,
            scopes_plan,
            runs_plan,
            bigints_plan,
            strings_plan,
        ] = plans;
        // The strings first, so what names them weakly, the canonical table and the tables below,
        // is repaired before a freed handle can name another string.
        self.strings.finish_sweep(minor, part, &strings_plan);
        // A literal whose pattern or letters went, with the code that held them as constants, its
        // entry goes before either id is handed to another string.
        let strings = &self.strings;
        let lives = |&(pattern, letters): &(StringId, StringId)| {
            strings.is_live(pattern) && strings.is_live(letters)
        };
        if minor {
            for key in &self.young_literals {
                if !lives(key) {
                    self.regexp_literals.remove(key);
                }
            }
        } else {
            self.regexp_literals.retain(|key, _| lives(key));
        }
        self.young_literals.clear();
        self.settle_root_logs();
        // An object that did not survive gives its side-table slot back, or short-lived maps would
        // keep every one of their tables.
        let mut released = Vec::new();
        // A watched object that died, its handle may name another object next.
        let (mut unwatched, mut prototypes) = (Vec::new(), Vec::new());
        // A host object whose class asked to be told, its word, queued for the next checkpoint.
        let mut host_deaths = Vec::new();
        // An object with names waiting, its table entry goes before its id can be reused.
        let mut lazy_deaths = Vec::new();
        let objects_died = self
            .objects
            .finish_sweep(minor, &objects_plan, |id, object| {
                if object.watched() {
                    unwatched.push(id.raw());
                }
                if object.prototype() {
                    prototypes.push(id.raw());
                }
                if object.lazy() {
                    lazy_deaths.push(id);
                }
                match *object.data() {
                    ObjectData::Internal(index) => released.push(index),
                    ObjectData::Arguments { map } if map != u32::MAX => released.push(map),
                    ObjectData::Ordinary { class, word }
                    | ObjectData::HostExotic { class, word }
                        if class.notifies() =>
                    {
                        host_deaths.push((class, word));
                    }
                    _ => {}
                }
            });
        for (class, word) in host_deaths {
            self.host_classes.note_death(class, word);
        }
        if !lazy_deaths.is_empty() {
            self.lazies.forget(&lazy_deaths);
        }
        self.watches.with(|watches| {
            watches.forget_dead(&unwatched);
            if !unwatched.is_empty() {
                watches.forget_first_values_of_the_dead();
            }
            watches.forget_layouts(&prototypes);
        });
        // Only where many slots went at once is the free list scattered enough to pay for the walk.
        let tidy = !minor && released.len() * 8 >= self.internals.len();
        for index in released {
            // Before the slot is reused, a host's data is owed its finalizer, which has to be taken
            // out while the record is still there.
            if self.is_external(index) {
                self.release_external(index);
            }
            self.free_internal(index);
        }
        if tidy {
            self.tidy_internals();
        }
        self.scopes.finish_sweep(minor, &scopes_plan, |_, _| {});
        if let (Some(cells), Some(plan)) = (self.aggregates.as_deref_mut(), aggregates_plan) {
            cells.finish_sweep(minor, plan, |_, _| {});
        }
        self.runs.with(|runs| runs.finish_sweep(minor, &runs_plan));
        // Numbers are swept by minor collections too, since they die young as strings do.
        self.bigints.finish_sweep(minor, &bigints_plan);
        objects_died
    }

    /// Whether this engine leaves a cycle's sweep to a pause of its own (`Config::defer_sweep`).
    pub(super) fn defers_sweep(&self) -> bool {
        defer_sweep_asked().unwrap_or(self.config.defer_sweep)
    }

    /// The sweep a cycle's finish left (`Config::defer_sweep`), in a pause of its own.
    ///
    /// Called where a collection falls due, and before anything walks the heap.
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub(crate) fn finish_deferred_sweep(&mut self) {
        let Some(DeferredSweep {
            mut plans,
            mut aggregates,
            marked,
            finished_cycle,
            held,
        }) = self.incremental.deferred_sweep.take()
        else {
            return;
        };
        let began = crate::os::time::Instant::now();
        // Nothing the sweep frees is read by a graph's build meanwhile (`jit::view::Gate`).
        self.jit_stop_graphs();
        let _counted = crate::counters::enter(crate::counters::Phase::Major);
        self.sweep_plans(&mut plans, aggregates.as_mut(), |_| ());
        let swept = began.elapsed();
        self.finish_cage_sweeps(false, false, plans, aggregates.as_ref());
        self.collection_taken();
        self.settle_after_sweep(false, marked, finished_cycle, false);
        self.owe_between_jobs();
        let took = began.elapsed();
        self.gc_phases[4] += swept;
        self.gc_phases[5] += took
            .checked_sub(swept)
            .expect("the sweep is part of the collection");
        if crate::switches::trace_gc() {
            eprintln!(
                "[{}:0x0] {:10.1} ms: Sweep (deferred) {:.2} ms: blocks {:.2}, the rest {:.2}; the finish before it {:.2} ms",
                std::process::id(),
                crate::switches::since_start(),
                took.as_secs_f64() * 1e3,
                swept.as_secs_f64() * 1e3,
                took.checked_sub(swept)
                    .expect("the sweep is part of the collection")
                    .as_secs_f64()
                    * 1e3,
                held.as_ref()
                    .map_or(0.0, |(_, pause)| pause.as_secs_f64() * 1e3),
            );
        }
        // The two pauses are one collection to what follows it.
        if let Some((held, pause)) = held {
            self.after_collection(&held, pause + took);
        } else {
            self.gc_time += took;
        }
    }

    /// The heap weighed after a sweep, the next threshold and the budget check.
    pub(super) fn settle_after_sweep(
        &mut self,
        minor: bool,
        marked: Option<usize>,
        finished_cycle: bool,
        part: bool,
    ) {
        // The next collection waits until the heap has grown again, so the total cost stays
        // proportional to what is live rather than to how fast the program allocates.
        let live = self.objects.len() + self.strings.len() + self.scopes.len();
        let allocated_units = self.take_allocations();
        let settled = live + self.bigints.population();
        // Not capped, since a cap trades CPU for memory.
        if !minor {
            self.major_live = live;
            self.major_settled = settled;
            // Buffers made since the last major one, what is left of them is the new mark, and what
            // the counters' figure counts them from.
            let buffers = self.live_buffer_bytes();
            self.incremental.buffers_at_major = buffers;
            if self.buffer_bytes > 0 {
                self.buffer_bytes = 0;
                self.buffer_limit = BUFFER_SOFT_LIMIT.max(buffers);
            }
        }
        // What a minor collection found alive of what was allocated since the one before, the old
        // set's marks are sticky, so what the count grew by is the young set's survivors.
        if minor && allocated_units > 0 {
            let survived = settled.saturating_sub(self.last_live) as f64 / allocated_units as f64;
            self.young_died = 1.0 - survived.clamp(0.0, 1.0);
            self.follow_young(allocated_units, survived);
        }
        self.last_live = settled;
        self.gc_threshold = if self.gc_stress == 0 {
            let wanted = live * GC_GROWTH_FACTOR;
            // A minor may not push the next collection past `MINOR_REACH` times the last major's
            // live set.
            let wanted = if minor && live > CAP_ABOVE {
                wanted.min(self.major_live.saturating_mul(MINOR_REACH))
            } else {
                wanted
            };
            // And never more than the young generation's bound ([`YOUNG_LIMIT`]), a host's, which
            // is held to under the floor too.
            let bound = self.config.young_limit
                / (ALLOCATION_GRANULES as usize * crate::heap::cage::GRANULE);
            self.young_fixed = wanted.max(INITIAL_GC_THRESHOLD).min(bound.max(1));
            if self.config.young_start == 0 {
                wanted
                    .max(INITIAL_GC_THRESHOLD)
                    .max(self.young_room)
                    .min(bound.max(1))
            } else {
                // The room that follows what survives, and what spreads a minor's fixed costs so
                // far as the cache holds it, never past what the fixed rule gives.
                self.young_now
                    .max(self.young_room.min(young_cached()))
                    .min(self.young_fixed)
            }
        } else {
            self.gc_stress
        };
        // Whether what survived passes the host's budget, asked after a major alone and only where
        // it could be near ([`WALK_EVERY`], `Engine::might_pass_budget`, `Tracer::outside`).
        let figure = self.heap_figure();
        let budget = self.memory_budget();
        // A major in part weighs as a minor does, what it left old is the next whole one's to walk.
        let stale = !part && self.majors >= self.incremental.walked_major + WALK_EVERY;
        let light = minor || part;
        // A cycle's figure is taken within half the budget. Past it the walk decides.
        let weighed = marked
            .map(|outside| self.marked_memory(outside))
            .filter(|&memory| !finished_cycle || memory <= budget / 2);
        if let Some(mut memory) = weighed {
            self.incremental.walk_owed = false;
            self.walked_buffers = self.incremental.buffers_at_major;
            // The figure counts the bodies the sweeps leave to let go a portion at a time, which an
            // eval loop leaves many of, so a heap they would fill is let go of them instead.
            if self.past_budget(memory) && !self.graveyard.is_empty() {
                let buried: usize = self.graveyard.iter().map(|code| code.budget_bytes()).sum();
                self.bury_some(usize::MAX);
                memory = memory.saturating_sub(buried);
            }
            let walked = self.note_walked(memory);
            self.heap_full = self.past_budget_walked(walked);
        } else if (live > HEAP_CHECK_ENTRIES && (stale || self.might_pass_budget()))
            || figure > budget / 2
        {
            if self.incremental.in_idle {
                // No walk in an idle period, where it is owed and taken a collection late instead.
                if !light && self.might_pass_budget() {
                    self.incremental.walk_owed = true;
                }
            } else if light && !self.incremental.walk_owed && figure > budget {
                // A minor's bytes past the budget ask for a major, since only a major frees old
                // garbage.
                self.force_major = true;
                self.major_why = "the budget";
                self.gc_pending = true;
            } else if !light || self.incremental.walk_owed {
                // And a walk a period left owed is the next collection's outside one, of either
                // kind, and while it is owed no period collects, so one follows the period's.
                self.incremental.walk_owed = false;
                let walked = crate::os::time::Instant::now();
                let memory = self.walk_memory();
                let over = self.past_budget_walked(memory);
                self.incremental.last_walk = walked.elapsed();
                // Not part of what a finish costs.
                self.incremental.aside += self.incremental.last_walk;
                if over && light {
                    // A minor collection's figure counts the old set's garbage, so past the budget
                    // a major collection decides, at the next safe point.
                    self.force_major = true;
                    self.major_why = "past the budget after a minor";
                    self.gc_pending = true;
                } else {
                    self.heap_full = over;
                }
            }
        } else {
            self.incremental.walk_owed = false;
            self.heap_full = false;
        }
        self.pace_to_budget(
            if weighed.is_some() {
                self.heap_figure()
            } else {
                figure
            },
            budget,
        );
        // A compiled loop is told at its next back edge, where the interpreter's is at its own, and
        // a built-in's at its next counted step.
        if self.heap_full || self.gc_pending {
            self.jit.ring();
        }
        if self.heap_full {
            self.native_check_at = 0;
            self.owe_between_jobs();
        }
        // The sweep is done, so a smaller table is made as the program makes one, and counts
        // toward the next collection.
        self.shrink_sparse_weak();
    }

    /// The young generation held to what a minor collection of [`YOUNG_PAUSE`] pays for.
    ///
    /// Measured from the last minor's fixed and per-unit costs. Not under stress.
    pub(super) fn bound_young(
        &mut self,
        allocated: usize,
        took: std::time::Duration,
        grows: std::time::Duration,
    ) {
        if self.gc_stress != 0 {
            return;
        }
        if !self.was_major && allocated > 0 {
            let grows = grows.min(took);
            self.minor_nanos_per_unit = grows.as_nanos() as f64 / allocated as f64;
            self.minor_fixed_nanos = took.saturating_sub(grows).as_nanos() as f64;
        }
        let room = self.config.young_pause.as_nanos() as f64 - self.minor_fixed_nanos;
        if room > 0.0 && self.minor_nanos_per_unit > 0.0 {
            let bound = (room / self.minor_nanos_per_unit) as usize;
            self.gc_threshold = self.gc_threshold.min(bound.max(self.young_least()));
        }
        // And no more garbage than [`YOUNG_GARBAGE`], by the share that died last time.
        if self.config.young_garbage > 0 && self.young_died > 0.0 {
            let unit = ALLOCATION_GRANULES as usize * crate::heap::cage::GRANULE;
            let bound = (self.config.young_garbage as f64 / self.young_died) as usize / unit;
            self.gc_threshold = self.gc_threshold.min(bound.max(self.young_least()));
        }
    }

    /// The least the pause and the garbage rules leave between two collections.
    ///
    /// The fixed floor, or the room a young generation that follows what survives has now.
    fn young_least(&self) -> usize {
        if self.config.young_start == 0 {
            INITIAL_GC_THRESHOLD
        } else {
            self.young_now.min(self.young_fixed)
        }
    }

    /// Moves the room of a young generation that follows what survives (`Config::young_start`).
    ///
    /// A minor that kept [`YOUNG_GROWS`] of what was allocated says objects need longer to die,
    /// and the room doubles. One that kept [`YOUNG_SHRINKS`] or less halves it, down to the
    /// start. Between the two it stays. A minor that came early, half the room in, says nothing.
    pub(super) fn follow_young(&mut self, allocated: usize, survived: f64) {
        if self.config.young_start == 0 || self.gc_stress != 0 || allocated < self.young_now / 2 {
            return;
        }
        let unit = ALLOCATION_GRANULES as usize * crate::heap::cage::GRANULE;
        let start = (self.config.young_start / unit).max(1);
        if survived >= YOUNG_GROWS {
            self.young_now = self.young_now.saturating_mul(2);
        } else if survived <= YOUNG_SHRINKS {
            self.young_now /= 2;
        }
        self.young_now = self.young_now.clamp(start, self.young_fixed.max(start));
    }

    /// Whether this collection is one the counter's major counts, and counts it.
    ///
    /// Each one where the floor is fixed. Where the room follows what survives, collections come
    /// oftener than the fixed rule's, and a major every few of those would walk a large heap for
    /// a small room's allocation. So the count moves once the fixed rule's room is allocated.
    pub(super) fn ticks(&mut self) -> bool {
        if self.config.young_start == 0 || self.gc_stress != 0 {
            self.major_clock += 1;
            return true;
        }
        let room = self.young_fixed.max(1);
        self.young_owed = self.young_owed.saturating_add(self.allocations);
        if self.young_owed < room && self.major_clock != 0 {
            return false;
        }
        self.young_owed = self.young_owed.saturating_sub(room).min(room - 1);
        self.major_clock += 1;
        true
    }

    /// The room that spreads a minor's fixed costs over [`YOUNG_FIXED`] of the program's time.
    ///
    /// As much as the program allocates, at the rate it did since the last collection, in the time
    /// those costs are that share of. Two minors in a row have to ask for it, one burst is no
    /// rate, and it at most doubles what the minor went through. The next collection's threshold
    /// takes it, under every bound. Not under stress.
    pub(super) fn spread_young(&mut self, allocated: usize, since: std::time::Duration) {
        if self.gc_stress != 0 || self.was_major || allocated == 0 || since.is_zero() {
            return;
        }
        let share = self.config.young_fixed;
        let room = if share > 0.0 {
            let rate = allocated as f64 / since.as_nanos() as f64;
            (self.minor_fixed_nanos / share * rate) as usize
        } else {
            0
        };
        self.young_room = room
            .min(self.young_room_last)
            .min(allocated.saturating_mul(2));
        self.young_room_last = room;
    }

    /// The next collection no later than the budget's room, or an eighth of the budget.
    ///
    /// So a heap growing toward its budget is weighed before passing it (`host::HEAP_CEILING`).
    pub(super) fn pace_to_budget(&mut self, figure: usize, budget: usize) {
        // A stress run's threshold of one stays one. Its text is paced as any other run's.
        let room = budget.saturating_sub(figure).max(budget / 8).max(1);
        let unit = ALLOCATION_GRANULES as usize * crate::heap::cage::GRANULE;
        self.gc_threshold = self.gc_threshold.min((room / unit).max(1));
        self.strings.limit_growth(room);
    }

    /// The arenas' part of a sweep, on this thread while the helpers sweep the cages.
    ///
    /// Answers the symbols and bodies that died, and the dead function states' host closures.
    pub(super) fn sweep_arenas(&mut self, minor: bool, part: bool) -> (u32, u32, Vec<u32>) {
        // Symbols die only here, at a whole major collection. The shared table keys answers by
        // them.
        let symbols_died = if minor || part {
            0
        } else {
            self.symbols.sweep(|_, _| {})
        };
        // A dead host function gives its closure back, collected first since the arena is borrowed.
        let mut closures = Vec::new();
        let mut take_closure = |_: FunctionId, state: &FunctionState| {
            if let Some(at) = crate::host::native::slot_of(state) {
                closures.push(at);
            }
        };
        // The second tier holds each compiled body alive and compares pointers, since a freed
        // body's id goes to the next body compiled.
        let mut graveyard = std::mem::take(&mut self.graveyard);
        let mut dead_codes = Vec::new();
        let codes_freed = if minor {
            self.scope_infos_held.sweep_young(|_, _| {});
            self.functions.sweep_young(&mut take_closure);
            self.codes.sweep_young(|id, code| {
                dead_codes.push(id.raw());
                graveyard.push(std::rc::Rc::clone(code));
            })
        } else {
            // A major in part keeps every scope's names, as it keeps every layout and symbol.
            if part {
                self.scope_infos_held.sweep_young(|_, _| {});
            } else {
                self.scope_infos_held.sweep(|_, _| {});
            }
            self.functions.sweep(&mut take_closure);
            self.codes.sweep(|id, code| {
                dead_codes.push(id.raw());
                graveyard.push(std::rc::Rc::clone(code));
            })
        };
        // The template objects of a body that died, filed by its id ([`Engine::template_object`]),
        // so the next body to take the id is not handed the strings of a text that is gone.
        if !dead_codes.is_empty() && !self.template_objects.is_empty() {
            dead_codes.sort_unstable();
            self.template_objects
                .retain(|&(code, _), _| dead_codes.binary_search(&code).is_err());
        }
        self.graveyard = graveyard;
        let codes = &self.codes;
        self.dynamic_functions
            .forget_freed(|code| codes.try_get(code).is_some());
        (symbols_died, codes_freed, closures)
    }

    /// Lets go of up to `most` dead bodies, the longest dead first ([`Engine::graveyard`]).
    pub(crate) fn bury_some(&mut self, most: usize) {
        let most = most.min(self.graveyard.len());
        self.graveyard.drain(..most);
    }

    /// One side table to write, the write barrier for what an object keeps beside itself.
    ///
    /// The write is remembered as a write to the owner, so a dead owner's table dies with it.
    pub(crate) fn internal_mut(&mut self, index: u32) -> Option<&mut crate::heap::table::Internal> {
        match self.internal_owners.get(index as usize) {
            Some(&owner) if owner.is_some() => self.objects.remember(owner),
            _ => {
                let (word, bit) = (index as usize / 64, 1u64 << (index % 64));
                if self.dirty_internals.len() <= word {
                    self.dirty_internals
                        .resize(self.internals.len().div_ceil(64) + 1, 0);
                }
                self.dirty_internals[word] |= bit;
            }
        }
        self.internals.get_mut(index as usize)
    }

    /// A typed array over `view` with `proto`, made in the empty layout typed arrays with that
    /// prototype start from.
    ///
    /// What [`Engine::new_object`] and [`Engine::attach_internal`] come to, in one step and one
    /// layout lookup, where the two look one up each and move the object between them.
    pub(crate) fn new_view_object(
        &mut self,
        proto: ObjectId,
        view: crate::heap::table::View,
    ) -> ObjectId {
        debug_assert!(
            view.kind != crate::heap::table::ElementKind::Raw,
            "a data view keeps the ordinary layout"
        );
        self.new_view_object_in(proto, crate::heap::table::Internal::View(view))
    }

    /// The same for a slot that is a view, with its own bytes or over a buffer's.
    pub(crate) fn new_view_object_in(
        &mut self,
        proto: ObjectId,
        slot: crate::heap::table::Internal,
    ) -> ObjectId {
        let index = self.alloc_internal(slot);
        self.note_prototype(proto);
        let shape = self
            .shapes
            .view_root_for(proto, crate::heap::object::capacity::ORDINARY);
        let object = self.alloc_object(shape, ObjectData::Internal(index));
        self.internal_owners[index as usize] = object;
        object
    }

    /// Hands a side table to the object it belongs to.
    ///
    /// A typed array still in its prototype's empty layout moves to the empty layout typed arrays
    /// with that prototype start from ([`Shapes::view_root_for`]).
    pub(crate) fn attach_internal(&mut self, object: ObjectId, index: u32) {
        self.objects
            .get_mut(object)
            .set_data(ObjectData::Internal(index));
        self.internal_owners[index as usize] = object;
        if !self
            .view_slot(index)
            .is_some_and(|view| view.kind != crate::heap::table::ElementKind::Raw)
        {
            return;
        }
        let shape = self.objects.get(object).shape;
        let root = self.shapes.get(shape);
        if root.count == 0 && !root.unique() && !root.view() {
            let (proto, capacity) = (root.proto, root.capacity);
            let view = self.shapes.view_root_for(proto, capacity);
            self.objects.get_mut(object).shape = view;
        }
    }

    /// Every side table with no owner written to since the last collection.
    pub(super) fn dirty_internals(&self) -> impl Iterator<Item = u32> + '_ {
        self.dirty_internals
            .iter()
            .enumerate()
            .flat_map(|(word, &bits)| {
                let mut left = bits;
                std::iter::from_fn(move || {
                    if left == 0 {
                        return None;
                    }
                    let index = (word * 64 + left.trailing_zeros() as usize) as u32;
                    left &= left - 1;
                    Some(index)
                })
            })
    }

    /// Does `f` to every cage.
    pub(crate) fn each_cage(&mut self, mut f: impl FnMut(&mut crate::heap::cage::Cage)) {
        f(self.objects.cage_mut());
        f(self.scopes.cage_mut());
        f(self.strings.cage_mut());
        f(self.bigints.cage_mut());
        self.runs.with(|runs| f(runs.cage_mut()));
        if let Some(cells) = self.aggregates.as_deref_mut() {
            f(cells.cage_mut());
        }
    }

    /// The cage numbered `which` in [`Engine::each_cage`]'s order.
    pub(crate) fn cage_numbered<R>(
        &mut self,
        which: u8,
        f: impl FnOnce(&mut crate::heap::cage::Cage) -> R,
    ) -> R {
        match which {
            0 => f(self.objects.cage_mut()),
            1 => f(self.scopes.cage_mut()),
            2 => f(self.strings.cage_mut()),
            3 => f(self.bigints.cage_mut()),
            5 if self.aggregates.is_some() => {
                f(self.aggregates.as_deref_mut().expect("asked").cage_mut())
            }
            _ => self.runs.with(|runs| f(runs.cage_mut())),
        }
    }

    /// Forgets every mark, where a major collection begins.
    ///
    /// The marks are sticky so a minor collection's walk stops at anything older.
    /// Keeps this major's marks, and settles those the major before left marked too
    /// ([`Settled`]).
    fn settle_now(&mut self, part: bool, share: usize) {
        let mut settled = self.incremental.settled.take().unwrap_or_default();
        settled.parts = if part { settled.parts + 1 } else { 0 };
        let every = if settled.armed { 1 } else { SAMPLED };
        settled.cells = self.keep_all_marks(&mut settled, every);
        let mostly = settled.cells[1] * 100 >= settled.cells[0] * share;
        if settled.armed {
            let now = self.patterns.snapshot_marks();
            settled.patterns.clone_from(&now);
            for (at, word) in settled.patterns.iter_mut().enumerate() {
                *word &= settled.patterns_all.get(at).copied().unwrap_or(0);
            }
            settled.patterns_all = now;
            // The period before the last major has been walked for the last time. The one this
            // major ends is the next major's to walk again.
            let from = settled.from;
            settled.keep_from(from);
            settled.from = settled.lengths();
            settled.ready = settled.kept_twice;
            settled.kept_twice = true;
            // Far under the share, the heap is made anew between its majors again.
            if settled.cells[1] * 200 < settled.cells[0] * share {
                settled.begin(false);
                self.keep_all_marks(&mut settled, SAMPLED);
            }
        } else if mostly {
            // The sample says so. Everything is kept from here on, and settled by the next major.
            settled.begin(true);
            settled.cells = self.keep_all_marks(&mut settled, 1);
            settled.patterns_all = self.patterns.snapshot_marks();
        }
        self.incremental.settled = Some(settled);
    }

    /// Every cage's marks kept ([`Cage::keep_marks_twice`]), and how many cells are marked and
    /// settled in all.
    ///
    /// [`Cage::keep_marks_twice`]: crate::heap::cage::Cage::keep_marks_twice
    fn keep_all_marks(&mut self, settled: &mut Settled, every: u32) -> [usize; 2] {
        let mut counted = vec![
            self.objects.cage_mut().keep_marks_twice(
                &mut settled.objects_all,
                &mut settled.objects,
                every,
            ),
            self.scopes.cage_mut().keep_marks_twice(
                &mut settled.scopes_all,
                &mut settled.scopes,
                every,
            ),
            self.strings.cage_mut().keep_marks_twice(
                &mut settled.strings_all,
                &mut settled.strings,
                every,
            ),
            self.bigints.cage_mut().keep_marks_twice(
                &mut settled.bigints_all,
                &mut settled.bigints,
                every,
            ),
            self.runs.with(|runs| {
                runs.cage_mut()
                    .keep_marks_twice(&mut settled.runs_all, &mut settled.runs, every)
            }),
        ];
        if let Some(cells) = self.aggregates.as_deref_mut() {
            counted.push(cells.cage_mut().keep_marks_twice(
                settled.aggregates_all.get_or_insert_default(),
                settled.aggregates.get_or_insert_default(),
                every,
            ));
        } else {
            (settled.aggregates_all, settled.aggregates) = (None, None);
        }
        counted
            .iter()
            .fold([0, 0], |sum, cage| [sum[0] + cage[0], sum[1] + cage[1]])
    }

    /// The kept marks where the lists a major in part walks are kept with them ([`Settled`]).
    fn listing(&mut self) -> Option<&mut Settled> {
        self.incremental
            .settled
            .as_deref_mut()
            .filter(|settled| settled.armed)
    }

    /// What a major notes as it begins, where majors in part are asked for ([`Settled`]).
    ///
    /// The old cells written since the last collection and what the arenas made, with what the
    /// minors found. In part, every cage's marks are then put back to what is settled, and what was
    /// marked since is unmarked again, to be marked where it is still reached.
    fn before_major(&mut self, part: bool) {
        let mut settled = self.incremental.settled.take().unwrap_or_default();
        settled.objects_written.extend(self.objects.old_dirty());
        settled.scopes_written.extend(self.scopes.old_dirty());
        if let Some(cells) = self.aggregates.as_deref_mut() {
            settled.aggregates_written.extend(cells.old_dirty());
        }
        settled.functions_written.extend(self.functions.old_dirty());
        settled.codes_written.extend(self.codes.old_dirty());
        settled.strings_written.extend(self.strings.old_dirty());
        settled.internals_written.extend(self.dirty_internals());
        settled.note_made(self);
        settled.symbols_made.extend(self.symbols.take_young());
        if part {
            self.objects.cage_mut().settle_marks(&settled.objects);
            self.scopes.cage_mut().settle_marks(&settled.scopes);
            self.strings.settle_marks(&settled.strings);
            self.bigints.cage_mut().settle_marks(&settled.bigints);
            self.runs
                .with(|runs| runs.cage_mut().settle_marks(&settled.runs));
            if let Some(cells) = self.aggregates.as_deref_mut() {
                match &settled.aggregates {
                    Some(kept) => cells.cage_mut().settle_marks(kept),
                    None => cells.clear_marks(),
                }
            }
            // A function's state and a body made in the two periods are marked again where they
            // are reached, and freed where not, as the cells are.
            for &id in &settled.functions_made {
                if self.functions.holds(id) {
                    self.functions.unmark(id);
                }
            }
            for &id in &settled.codes_made {
                if self.codes.holds(id) {
                    self.codes.unmark(id);
                }
            }
            // A pattern not settled is marked again by who reaches it, with its two strings.
            self.patterns.clear_marks();
            self.patterns.restore_marks(&settled.patterns);
        }
        self.incremental.settled = Some(settled);
    }

    /// Keeps the layouts made since that no walk reached, with their names, once marking is over.
    ///
    /// A major in part frees no layout, so each has to name what lives. Not its prototype, which an
    /// object walked marked already, or which is settled for an old object not walked. A layout no
    /// object has would otherwise keep its prototype until the next whole major.
    fn keep_layouts_made(&mut self, tracer: &mut Tracer) {
        let Some(settled) = self.incremental.settled.take() else {
            return;
        };
        for &id in &settled.shapes_made {
            if self.shapes.holds(id)
                && let Some((_, _, key, _)) = self.shapes.mark(id)
            {
                tracer.key(key);
                for key in self.shapes.own_keys(id) {
                    tracer.key(key);
                }
            }
        }
        self.incremental.settled = Some(settled);
        self.drain(tracer);
    }

    /// Cuts off the layouts made since whose prototype died ([`Shapes::forget_dead_protos`]).
    ///
    /// [`Shapes::forget_dead_protos`]: crate::heap::shape::Shapes::forget_dead_protos
    fn forget_dead_protos(&mut self) {
        let Some(settled) = self.incremental.settled.as_deref() else {
            return;
        };
        let objects = &self.objects;
        let alive = |proto: ObjectId| objects.is_marked(proto);
        if self.shapes.forget_dead_protos(&settled.shapes_made, alive) > 0 {
            // What is learned by prototype is the next object's with that id otherwise.
            self.slack
                .retain(|&(proto, _), _| proto.is_none() || objects.is_marked(proto));
        }
    }

    /// The roots a major in part has beyond a whole one's ([`Settled`]).
    ///
    /// Every realm, since what holds one may be old and unwalked. The old cells written since the
    /// last major, walked again. And each layout, symbol and scope's names made since, which an old
    /// cell may have taken where no barrier saw it.
    fn trace_since_settled(&mut self, tracer: &mut Tracer) {
        let Some(settled) = self.incremental.settled.take() else {
            return;
        };
        tracer.realm(self.realm_index);
        for (index, realm) in self.realms.iter().enumerate() {
            if realm.is_some() {
                tracer.realm(u32::try_from(index).expect("a realm index"));
            }
        }
        self.walk_written_again(&settled, tracer);
        // A body installed since for an old code is reached through no walk of that code.
        self.trace_installed_since_major(tracer);
        // A layout made since is marked where an object of it is walked, its prototype with it.
        // One no walk reaches is kept without ([`Engine::keep_layouts_made`]).
        for &id in &settled.shapes_made {
            if self.shapes.holds(id) {
                self.shapes.arena_mut().unmark(id);
            }
        }
        for &id in &settled.symbols_made {
            if self.symbols.holds(id) {
                self.symbols.unmark(id);
                tracer.symbol(id);
            }
        }
        for &id in &settled.scope_infos_made {
            if self.scope_infos_held.holds(id) {
                self.scope_infos_held.mark(id);
                trace_scope_names(self.scope_infos_held.get(id), tracer);
            }
        }
        self.incremental.settled = Some(settled);
    }

    /// Walks again every old cell the minors since the last major found written.
    ///
    /// As a minor walks its remembered set. One that was not old at that major is unmarked
    /// already, and walked where it is reached.
    fn walk_written_again(&mut self, settled: &Settled, tracer: &mut Tracer) {
        use crate::heap::cage::Cage;
        for &id in &settled.objects_written {
            if Cage::was_kept(&settled.objects, id.raw()) {
                self.objects.unmark(id);
                tracer.object(id);
            }
        }
        for &id in &settled.scopes_written {
            if Cage::was_kept(&settled.scopes, id.raw()) {
                self.scopes.unmark(id);
                tracer.scope(id);
            }
        }
        if let (Some(cells), Some(kept)) = (self.aggregates.as_deref_mut(), &settled.aggregates) {
            for &id in &settled.aggregates_written {
                if Cage::was_kept(kept, id.raw()) {
                    cells.unmark(id);
                    tracer.aggregate(id);
                }
            }
        }
        for &id in &settled.strings_written {
            if Cage::was_kept(&settled.strings, id.raw()) {
                self.strings.unmark(id);
                tracer.string(id);
            }
        }
        for &id in &settled.functions_written {
            if self.functions.holds(id) && self.functions.is_marked(id) {
                self.functions.unmark(id);
                tracer.function(id);
            }
        }
        for &id in &settled.codes_written {
            if self.codes.holds(id) && self.codes.is_marked(id) {
                self.codes.unmark(id);
                tracer.code(id);
            }
        }
        for &index in &settled.internals_written {
            self.walk_internal(index, tracer);
        }
    }

    pub(super) fn clear_all_marks(&mut self) {
        self.objects.clear_marks();
        self.strings.clear_marks();
        self.shapes.clear_marks();
        self.symbols.clear_marks();
        self.bigints.clear_marks();
        self.scopes.clear_marks();
        if let Some(cells) = self.aggregates.as_deref_mut() {
            cells.clear_marks();
        }
        self.runs.with(crate::heap::runs::Runs::clear_marks);
        self.scope_infos_held.clear_marks();
        self.functions.clear_marks();
        self.codes.clear_marks();
        self.patterns.clear_marks();
    }

    /// A compiled pattern reached, marking its entry and its source and flag strings.
    pub(super) fn trace_pattern(&self, pattern: u32, tracer: &mut Tracer) {
        if self.patterns.mark(pattern) {
            let data = self.patterns.get(pattern);
            tracer.string(data.source);
            tracer.string(data.flag_text);
        }
    }

    /// Checks the write barrier's invariant.
    ///
    /// After a minor marking, no reachable old object may hold an unmarked young one. Enabled by
    /// `ROCKJUMPER_GC_VERIFY_CARDS=1` or `--verify-cards`.
    pub(super) fn verify_fields(&mut self) {
        use crate::heap::shape::Rep;
        let mut wrong = Vec::new();
        for id in self.objects.ids() {
            let object = self.objects.get(id);
            let shape = object.shape;
            if self
                .shapes
                .try_get(shape)
                .is_none_or(super::super::heap::shape::Shape::unique)
            {
                continue;
            }
            for (key, location) in self.shapes.properties_of(shape) {
                if !location.attributes.is_direct_data() {
                    continue;
                }
                let Some(owner) = self.shapes.owner(shape, key) else {
                    continue;
                };
                let fit = self.shapes.get(owner).fit();
                let value = object.slot(location.slot);
                // A field made before its value holds `undefined`, and a type holds only while
                // stable.
                let holds = match fit.rep {
                    _ if value.is_empty() => true,
                    Rep::None => value.is_undefined(),
                    rep => {
                        rep.fits(value)
                            && (fit.field_type.is_none()
                                || !value.is_object()
                                || !self
                                    .shapes
                                    .try_get(fit.field_type)
                                    .is_some_and(super::super::heap::shape::Shape::stable)
                                || self
                                    .objects
                                    .try_get(ObjectId::from_raw(value.as_handle()))
                                    .is_some_and(|held| held.shape == fit.field_type))
                    }
                };
                if !holds {
                    wrong.push((id, shape, key, location.slot, value, owner, fit));
                }
            }
        }
        if wrong.is_empty() {
            return;
        }
        let count = wrong.len();
        let lines: Vec<String> = wrong
            .into_iter()
            .take(20)
            .map(|(id, shape, key, slot, value, owner, fit)| {
                let name = match key {
                    PropertyKey::Name(name) => self.strings.to_rust_string(name),
                    other => format!("{other:?}"),
                };
                format!("object {id:?} layout {shape:?} `{name}` slot {slot} holds {value:?}, its owner {owner:?} holds {fit:?}")
            })
            .collect();
        panic!(
            "ROCKJUMPER_GC_VERIFY_FIELDS: {count} fields hold what their owners say they do not:\n{}",
            lines.join("\n")
        );
    }

    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub(super) fn verify_cards(&self) {
        let (mut found, mut old_marked, mut young_held, mut uncarded) =
            (0_usize, 0_usize, 0_usize, 0_usize);
        for id in self.objects.ids() {
            let (live, young, dirty, marked) = self.objects.probe(id);
            if !live || young || !marked {
                continue;
            }
            old_marked += 1;
            if !dirty {
                uncarded += 1;
            }
            for (element, at, value) in self.objects.get(id).held_values() {
                if !value.is_object() {
                    continue;
                }
                let held = ObjectId::from_raw(value.as_handle());
                let (held_live, held_young, _, held_marked) = self.objects.probe(held);
                if !held_live || !held_young {
                    continue;
                }
                young_held += 1;
                if held_marked {
                    continue;
                }
                found += 1;
                if found <= 20 {
                    let what = if element { "element" } else { "slot" };
                    eprintln!(
                        "[verify-cards] old object #{} holds young #{} at {what} {at}; its card is {}",
                        id.raw(),
                        held.raw(),
                        if dirty {
                            "set, so the remembered set should have reached it"
                        } else {
                            "CLEAR"
                        },
                    );
                }
            }
        }
        if found > 0 || crate::switches::verify_cards_loudly() {
            eprintln!(
                "[verify-cards] collection {}: {found} old-to-young references the remembered set did not reach, \
                 of {young_held} held by {old_marked} reachable old objects ({uncarded} of those holders have no card)",
                self.collections,
            );
        }
    }

    /// Decides what the weak collections and references hold, once the strong marking is done.
    ///
    /// A loop, since marking a `WeakMap` value can make another entry's key live, an ephemeron
    /// fixpoint. A cycle's finish keeps what compiled bodies of unreached code name before it ends.
    pub(super) fn settle_weak(&mut self, tracer: &mut Tracer, finished_cycle: bool) {
        let mut tables = self.mark_ephemerons(tracer);
        if finished_cycle && self.trace_unreached_layouts(tracer) {
            self.drain(tracer);
            tracer.weak_tables.extend(tables);
            tables = self.mark_ephemerons(tracer);
        }
        if tracer.in_part {
            self.keep_layouts_made(tracer);
        }
        // `ROCKJUMPER_GC_VERIFY_HEAP`, the marking is over and nothing has been decided from it yet.
        if crate::switches::verify_heap() {
            let verifying = crate::os::time::Instant::now();
            self.verify_marking(tracer.minor, tracer.read_stack.take());
            // Not part of what a finish costs.
            self.incremental.aside += verifying.elapsed();
        }
        if tracer.in_part {
            self.forget_dead_protos();
        }
        self.clear_dead_weak(tracer);
        // A minor reads the young tables only, so whether one is idle is a major's to say.
        if !tracer.minor {
            self.note_sparse_weak(&tables);
        }
    }

    /// Notes the weak tables to make smaller after the sweep, those three quarters empty now and
    /// at the major before with no entry given them between.
    ///
    /// Made smaller only after the sweep, where a run is made as the program makes one, since a run
    /// made now would be swept unmarked.
    fn note_sparse_weak(&mut self, tables: &[ObjectId]) {
        let mut seen = FxHashMap::default();
        for &object in tables {
            let Some((kind, Some(table))) = self.collection(object) else {
                continue;
            };
            if !kind.weak() || !table.sparse() {
                continue;
            }
            let given = table.used();
            if self.weak_seen_sparse.get(&object.raw()) == Some(&given) {
                self.sparse_weak.push(object.raw());
            } else {
                seen.insert(object.raw(), given);
            }
        }
        self.weak_seen_sparse = seen;
    }

    /// The weak tables' values marked where their keys are, which ends the marking.
    pub(super) fn mark_ephemerons(&mut self, tracer: &mut Tracer) -> Vec<ObjectId> {
        let mut tables = std::mem::take(&mut tracer.weak_tables);
        // Each table is read once. An entry whose key lives has its value marked then, and one whose
        // key does not waits, the only entries a later pass reads again, and what still waits at
        // the end is what the clearing takes out. So a large table that holds still costs a major
        // one pass. A set's entry waits with its key for its value, which marks nothing more.
        let (mut read, mut reached) = (0, Vec::new());
        let mut waiting: Vec<(u32, u32, Value, Value)> = Vec::new();
        // The same for the wasm wrappers, an ephemeron table of aggregates.
        let mut wrappers_waiting: Option<Vec<(u32, ObjectId)>> = None;
        loop {
            waiting.retain(|&(_, _, key, value)| {
                if !self.is_live(key) {
                    return true;
                }
                if !self.is_live(value) {
                    reached.push(value);
                }
                false
            });
            for &object in &tables[read..] {
                let Some((kind, Some(table))) = self.collection(object) else {
                    continue;
                };
                let set = kind.keys_only();
                for (entry, key, value) in table.entries() {
                    if !self.is_live(key) {
                        waiting.push((object.raw(), entry, key, if set { key } else { value }));
                    } else if !set && !self.is_live(value) {
                        reached.push(value);
                    }
                }
            }
            read = tables.len();
            let mut grew = !reached.is_empty();
            for value in std::mem::take(&mut reached) {
                if !self.is_live(value) {
                    tracer.value(value);
                }
            }
            // What the pass reached is one walk, which the helpers share, done before the wrappers
            // ask which cells live. What realms and wasm reached waits for the pass's end, since
            // that walks all.
            if grew {
                #[cfg(test)]
                {
                    self.weak_walks += 1;
                }
                self.drain_once_until(tracer, None);
            }
            // A compact cell's wrapper lives while its aggregate does.
            if let (Some(runtime), Some(cells)) = (self.wasm.as_deref(), self.aggregates.as_deref())
            {
                let objects = &self.objects;
                let lives =
                    |handle| cells.is_marked(crate::heap::aggregate::AggregateId::from_raw(handle));
                let mut wrapped = Vec::new();
                match &mut wrappers_waiting {
                    None => {
                        let mut later = Vec::new();
                        let mut sort = |handle, wrapper| {
                            if !lives(handle) {
                                later.push((handle, wrapper));
                            } else if !objects.is_marked(wrapper) {
                                wrapped.push(wrapper);
                            }
                        };
                        // A minor finds the older wrappers marked with their cells.
                        if tracer.minor {
                            for handle in &runtime.young_wrappers {
                                if let Some(&wrapper) = runtime.wrappers.get(handle) {
                                    sort(*handle, wrapper);
                                }
                            }
                        } else {
                            for (&handle, &wrapper) in &runtime.wrappers {
                                sort(handle, wrapper);
                            }
                        }
                        wrappers_waiting = Some(later);
                    }
                    Some(later) => later.retain(|&(handle, wrapper)| {
                        if !lives(handle) {
                            return true;
                        }
                        if !objects.is_marked(wrapper) {
                            wrapped.push(wrapper);
                        }
                        false
                    }),
                }
                grew |= !wrapped.is_empty();
                for wrapper in wrapped {
                    tracer.object(wrapper);
                }
            }
            if grew {
                self.drain(tracer);
            }
            // Marking a value can reach a weak table nothing named before, read in the next pass.
            let found = std::mem::take(&mut tracer.weak_tables);
            if !found.is_empty() {
                tables.extend(found);
                continue;
            }
            if !grew {
                break;
            }
        }
        tracer.dead_entries = waiting
            .into_iter()
            .map(|(table, entry, ..)| (table, entry))
            .collect();
        tracer.dead_wrappers =
            wrappers_waiting.map(|later| later.into_iter().map(|(handle, _)| handle).collect());
        tables
    }

    /// What the marking decided, done, dead weak entries cleared and unnamed sources let go.
    pub(super) fn clear_dead_weak(&mut self, tracer: &mut Tracer) {
        // A dead aggregate's wrapper died with it, the wrapper holds it. Only those the marking left
        // waiting can be dead.
        if let (Some(runtime), Some(cells)) = (self.wasm.as_deref_mut(), self.aggregates.as_deref())
        {
            let lives =
                |handle| cells.is_marked(crate::heap::aggregate::AggregateId::from_raw(handle));
            match tracer.dead_wrappers.take() {
                Some(waiting) => {
                    for handle in waiting {
                        if !lives(handle) {
                            runtime.wrappers.remove(&handle);
                        }
                    }
                }
                None => runtime.wrappers.retain(|&handle, _| lives(handle)),
            }
            runtime.young_wrappers.clear();
        }
        // What did not survive leaves the tables, so a weak map used as a side channel does not
        // grow for the life of the program. A hole is no reference, so no barrier. A table reached
        // twice was read twice, its entries taken out once.
        let mut dead = std::mem::take(&mut tracer.dead_entries);
        dead.sort_unstable();
        dead.dedup();
        for (object, entry) in dead {
            if let Some((_, Some(table))) = self.collection(ObjectId::from_raw(object)) {
                table.remove(entry);
            }
        }

        let refs = std::mem::take(&mut tracer.weak_refs);
        let mut owed = Vec::new();
        for index in refs {
            // Asked before the side table is borrowed, since deciding what survived needs the
            // arenas and clearing it needs the entry.
            let clear = match self.internals.get(index as usize) {
                Some(crate::heap::table::Internal::WeakRef(target)) => {
                    !target.is_empty() && !self.is_live(*target)
                }
                _ => false,
            };
            // The registry is taken out to be settled, since asking what survived needs the arenas.
            let mut registry = match self.internals.get_mut(index as usize) {
                Some(crate::heap::table::Internal::WeakRef(target)) if clear => {
                    *target = Value::EMPTY;
                    None
                }
                Some(crate::heap::table::Internal::Registry(state)) => Some(std::mem::replace(
                    state,
                    Box::new(crate::heap::table::RegistryState::new(Value::UNDEFINED, 0)),
                )),
                _ => None,
            };
            if let Some(state) = registry.as_mut() {
                if state.settle(|value| self.is_live(value)) {
                    owed.push(index);
                }
                if let Some(crate::heap::table::Internal::Registry(held)) =
                    self.internals.get_mut(index as usize)
                {
                    *held = registry.take().expect("taken above");
                }
            }
        }
        // A registry whose targets went away is owed a callback, which runs as a job rather than in
        // the middle of a collection.
        self.pending_cleanups.extend(owed);

        // And the host's own weak handles, settled the same way, a weak handle whose target did not
        // survive reads as nothing from here on.
        let handles = std::rc::Rc::clone(&self.handles);
        handles.settle(tracer.is_minor(), |value| self.is_live(value));

        // A source's entry outlives its text only once no body names it, checked before anything is
        // freed.
        let strings = &self.strings;
        self.sources.retain(|id| strings.is_marked(id));
    }

    /// Whether a value's heap slot survived the marking, values outside the heap always live.
    pub(super) fn is_live(&self, value: Value) -> bool {
        let handle = value.as_handle();
        if value.is_object() {
            return self.objects.is_marked(ObjectId::from_raw(handle));
        }
        if value.is_string() {
            return self.strings.is_marked(StringId::from_raw(handle));
        }
        if value.is_symbol() {
            return self.symbols.is_marked(SymbolId::from_raw(handle));
        }
        if value.is_bigint() {
            return self
                .bigints
                .is_marked(crate::heap::bigint::BigIntId::from_raw(handle));
        }
        true
    }

    /// One module's roots, its environment, its objects, its code, and what its evaluation holds.
    pub(super) fn trace_module(module: &crate::module::Module, tracer: &mut Tracer) {
        if module.is_vacant() {
            return;
        }
        tracer.scope(module.scope);
        tracer.object(module.namespace);
        tracer.object(module.deferred_namespace);
        tracer.object(module.meta_object);
        tracer.code(module.code);
        tracer.value(module.error);
        tracer.value(module.json);
        tracer.value(module.host);
        for (_, value) in &module.synthetic {
            tracer.value(*value);
        }
        // The promise a graph's evaluation answers with and its resolvers, held here alone.
        if let Some((promise, resolve, reject)) = module.capability {
            tracer.object(promise);
            tracer.value(resolve);
            tracer.value(reject);
        }
        // The object an `import source` hands over, which nothing else holds until a dynamic import
        // in the source phase resolves with it.
        tracer.value(module.source);
    }

    /// The realms a major collection starts from, traced at once (`crate::host::realm`).
    pub(super) fn seed_realms(&self, tracer: &mut Tracer) {
        tracer.realm(self.realm_index);
        for frame in &self.frames {
            tracer.realm(frame.realm);
        }
        for index in 0..self.realms.len() {
            let at = u32::try_from(index).expect("a realm index");
            if self.realms[index].is_some() && self.realm_lives.is_root(at) {
                tracer.realm(at);
            }
        }
        self.trace_reached_realms(tracer);
    }

    /// Traces the own roots of every reached, untraced realm, answering whether there was one.
    pub(super) fn trace_reached_realms(&self, tracer: &mut Tracer) -> bool {
        let fresh = tracer.take_untraced_realms();
        for &index in &fresh {
            self.trace_realm_roots(index, tracer);
        }
        !fresh.is_empty()
    }

    /// One realm's own roots, its intrinsics, its global's lexical bindings and its module map.
    pub(super) fn trace_realm_roots(&self, index: u32, tracer: &mut Tracer) {
        let Some(realm) = self.realm_at(index) else {
            return;
        };
        realm.trace(tracer);
        self.trace_own_jobs(index, tracer);
        for (&_, &(scope, _)) in realm.global_lexicals.iter() {
            tracer.scope(scope);
        }
        for &id in realm.modules.values().chain(realm.host_modules.values()) {
            if let Some(module) = self.modules.get(id as usize) {
                Self::trace_module(module, tracer);
            }
        }
    }

    /// What a realm's own queue of jobs holds, alive as long as the realm is.
    fn trace_own_jobs(&self, realm: u32, tracer: &mut Tracer) {
        let Some((_, queue)) = self.own_jobs.iter().find(|(own, _)| *own == realm) else {
            return;
        };
        for (job, context) in queue {
            for value in job.values() {
                tracer.value(value);
            }
            tracer.value(*context);
        }
    }

    /// Drops every realm a major's marking did not reach, and frees its modules.
    pub(super) fn free_dead_realms(&mut self, tracer: &Tracer) {
        for index in 0..self.realms.len() {
            let at = u32::try_from(index).expect("a realm index");
            if at == self.realm_index || self.realms[index].is_none() || tracer.traced_realm(at) {
                continue;
            }
            let Some(realm) = self.realms[index].take() else {
                continue;
            };
            self.live_realms.retain(|&live| live != at);
            self.dynamic_functions.forget_realm(at);
            // Its own queue goes with it, as a V8 context's does.
            self.own_jobs.retain(|&(own, _)| own != at);
            // A realm made later in its place must not run what this one's evals compiled.
            self.eval_cache.retain(|entry| entry.realm != at);
            for &id in realm.modules.values().chain(realm.host_modules.values()) {
                // A host-defined module is in both maps, vacated once.
                if !self.modules[id as usize].is_vacant() {
                    self.modules[id as usize] = crate::module::Module::vacant();
                    self.free_modules.push(id);
                }
            }
        }
        debug_assert_eq!(
            self.live_realms.len(),
            self.realms.iter().filter(|realm| realm.is_some()).count(),
            "the live list is the slots that hold a realm"
        );
    }

    /// Every root list read by the collection now sweeping, so a minor one reads only what comes
    /// after.
    fn settle_root_logs(&mut self) {
        self.pending_rejections.settle(false);
        self.settle_jobs();
        self.kept_fresh.settle(true);
        self.registered_fresh.settle(true);
    }

    /// Notes what of each root list the collection reads now, which its sweep settles, the
    /// program free to add more meanwhile where the sweep is deferred.
    fn note_root_logs_read(&mut self) {
        self.pending_rejections.note_read();
        self.note_jobs_read();
        self.kept_fresh.note_read();
        self.registered_fresh.note_read();
    }

    /// Everything that is reachable without going through the heap.
    #[expect(
        clippy::needless_collect,
        reason = "changes the collector's code, `mark_roots` without its two vectors is compiled anew"
    )]
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub(super) fn mark_roots(&mut self, tracer: &mut Tracer) {
        // With `ROCKJUMPER_GC_TRACE_ROOTS` each source's first marks are counted, the realms first.
        // Not where a cycle begins.
        let attributing = !tracer.deferring
            && (crate::switches::root_report()
                || (self.oom_census && crate::switches::env("ROCKJUMPER_GC_OOM_CENSUS").is_some()));
        if attributing {
            crate::switches::clear_root_counts();
        }
        let step = |engine: &mut Self, tracer: &mut Tracer, what: &'static str| {
            if attributing {
                let before = tracer.counted;
                engine.drain(tracer);
                crate::switches::note_root_count(what, tracer.counted - before);
            }
        };
        tracer.from(1);
        if tracer.minor {
            // A minor collection frees no realm, as it frees no old cell, every one is a root.
            self.realm.trace(tracer);
            for realm in self.realms.iter().flatten() {
                realm.trace(tracer);
            }
            for &(realm, _) in &self.own_jobs {
                self.trace_own_jobs(realm, tracer);
            }
            self.dynamic_functions.trace(tracer);
        } else if self.measuring_now() {
            // A measurement's, the same realms, marked one at a time (`engine::measure`).
            self.measure_realms(tracer);
        } else {
            // A major one starts from the realms something outside the heap holds, and reaches the
            // rest through what they made, `Engine::trace_reached_realms`.
            self.seed_realms(tracer);
        }
        step(self, tracer, "the realms");
        // With `ROCKJUMPER_GC_TRACE_ROOTS` compiled code goes last, so it is credited only with its
        // own.
        if !attributing {
            self.trace_jit(tracer);
        }
        tracer.from(2);
        // A WebAssembly call's answer among them, held across the collection it owed.
        for &value in &self.roots {
            tracer.wasm_value(value);
        }
        step(self, tracer, "the native roots");
        if attributing {
            crate::switches::note_root_count(
                "  ... of which entries in the list",
                self.roots.len(),
            );
        }
        // What every source the engine has compiled is called, a root, since a trace that named a
        // swept string would read a stranger.
        for name in self.sources.names().collect::<Vec<_>>() {
            tracer.string(name);
        }
        step(self, tracer, "the source names");
        // The names `bind` made and what they were made of, kept for the next `bind` of the name.
        for (name, joined) in self.bound_names {
            if joined.is_some() {
                tracer.string(name);
                tracer.string(joined);
            }
        }
        step(self, tracer, "the bound names");
        // What the compilation cache keeps for the next realm, the texts and what the kept bodies
        // name, which no realm may hold any more.
        self.compilation_cache.trace(tracer, self.gc_stress == 0);
        step(self, tracer, "the compilation cache");
        // The names waiting to be made (`host::lazy`), whose keys nothing else may hold.
        self.lazies.trace(tracer);
        step(self, tracer, "the lazy names");
        // The patterns literals compiled to are roots, dropped with their literal's code.
        if tracer.minor {
            for key in &self.young_literals {
                if let Some(&pattern) = self.regexp_literals.get(key) {
                    self.trace_pattern(pattern, tracer);
                }
            }
        } else {
            for &pattern in self.regexp_literals.values() {
                self.trace_pattern(pattern, tracer);
            }
        }
        for &(_, pattern) in self
            .regexp_cache
            .values()
            .chain(self.regexp_cache_old.values())
            .flatten()
        {
            self.trace_pattern(pattern, tracer);
        }
        step(self, tracer, "the regular expression literals");
        // The programs the eval cache holds, and the texts they were compiled from.
        let minor = tracer.is_minor();
        for entry in &mut self.eval_cache {
            tracer.code(entry.code);
            tracer.string(entry.source);
            // A template's strings are old after one collection, so a minor traces only new ones.
            if let Some(template) = &entry.template
                && (!minor || {
                    let fresh = entry.fresh > 0;
                    entry.fresh = entry.fresh.saturating_sub(1);
                    fresh
                })
            {
                template.trace(tracer);
            }
            if let Some((site, _)) = entry.site {
                tracer.code(site);
            }
        }
        step(self, tracer, "the eval cache");
        // What the host holds across turns, a root walked by every collection.
        let handles = std::rc::Rc::clone(&self.handles);
        handles.trace(tracer);
        step(self, tracer, "the host's handles");
        // A promise waiting to be reported as unhandled, which nothing else holds, that is what
        // unhandled means.
        for pending in self.pending_rejections.traced(tracer.minor) {
            tracer.object(pending.promise);
            tracer.value(pending.context);
            tracer.value(pending.frames);
            if let Some((source, _)) = pending.place {
                tracer.string(source);
            }
        }
        step(self, tracer, "the pending rejections");
        // Everything WebAssembly holds, wholly a root in a minor collection or while running, else
        // marked by reach (`crate::wasm::collect`).
        if let Some(store) = &self.wasm {
            tracer.from(19);
            for &value in &store.refs {
                self.offer_wasm_root(tracer, value);
            }
            // The layouts compiled code makes structs and arrays with.
            for &raw in store.gc_shapes.0.iter().filter(|&&raw| raw != u32::MAX) {
                tracer.shape(ShapeId::from_raw(raw));
            }
            // The runs a `WebAssembly.Suspending` import stopped hold references and a promise, and
            // so does the one that is stopping now (`crate::wasm::jspi`). Where the store is marked
            // by reach, a run is traced once a reaction that resumes it is reached.
            if self.wasm_store_is_root() {
                for parked in store.suspended.iter().flatten() {
                    tracer.object(parked.promise);
                    for &value in &parked.refs {
                        tracer.wasm_value(value);
                    }
                }
            }
            if let Some(pending) = &store.pending {
                tracer.value(pending.promise);
            }
        }
        // Not while a cycle marks beside the program, its finish takes the store whole or by reach.
        if let Some(store) = self.wasm.as_deref()
            && self.wasm_store_is_root()
            && !tracer.deferring
        {
            // Everything a reached entry holds, its object among them.
            use crate::wasm::collect::Kind;
            let held = &store.collected;
            let table = |tracer: &mut Tracer, at: u32| {
                let Some(table) = store.tables.get(at as usize) else {
                    return;
                };
                tracer.object(table.object);
                for slot in &table.entries {
                    self.offer_wasm_root(tracer, slot.value);
                }
            };
            let global = |tracer: &mut Tracer, at: u32| {
                let Some(global) = store.globals.get(at as usize) else {
                    return;
                };
                tracer.object(global.object);
                if global.kind.content.is_ref() {
                    self.offer_wasm_root(tracer, global.reference);
                }
            };
            // A minor walks only the tables and globals written since the last collection.
            if tracer.minor {
                for &at in &store.young_tables {
                    table(tracer, at);
                }
                for at in store.written_globals.written() {
                    global(tracer, at);
                }
            } else {
                for at in held.occupied(Kind::Table, store.tables.len()) {
                    table(tracer, at);
                }
                for at in held.occupied(Kind::Global, store.globals.len()) {
                    global(tracer, at);
                }
            }
            for at in held.occupied(Kind::Memory, store.memories.len()) {
                let memory = &store.memories[at as usize];
                tracer.object(memory.buffer);
                tracer.object(memory.object);
            }
            for at in held.occupied(Kind::Instance, store.instances.len()) {
                let instance = &store.instances[at as usize];
                tracer.object(instance.exports);
                for held in instance.elems.iter().flatten() {
                    for &value in held {
                        self.offer_wasm_root(tracer, value);
                    }
                }
            }
            // A minor collection, only the functions whose object or callable may be young.
            let minor = tracer.minor;
            let all = (!minor).then(|| held.occupied(Kind::Func, store.funcs.len()));
            for at in all
                .into_iter()
                .flatten()
                .chain(store.young_funcs.iter().copied().filter(|_| minor))
            {
                let Some(entry) = store.funcs.get(at as usize) else {
                    continue;
                };
                if entry.object.is_some() {
                    self.offer_root(tracer, Value::object(entry.object.raw()));
                }
                if let crate::wasm::runtime::FuncKind::Host { callable } = entry.kind {
                    self.offer_root(tracer, callable);
                }
            }
            for at in held.occupied(Kind::Tag, store.tags.len()) {
                tracer.object(store.tags[at as usize].object);
            }
            for at in held.occupied(Kind::Exception, store.exceptions.len()) {
                let exception = &store.exceptions[at as usize];
                tracer.value(exception.stack);
                for &value in &exception.refs {
                    tracer.wasm_value(value);
                }
            }
        }
        step(self, tracer, "the WebAssembly store");
        if attributing && let Some(store) = &self.wasm {
            let slots = store.funcs.len()
                + store
                    .tables
                    .iter()
                    .map(|table| table.entries.len())
                    .sum::<usize>()
                + store.globals.len()
                + store
                    .instances
                    .iter()
                    .map(|instance| instance.elems.iter().flatten().map(Vec::len).sum::<usize>())
                    .sum::<usize>()
                + store.exceptions.len()
                + store.tags.len()
                + store.memories.len();
            crate::switches::note_root_count("  ... of which slots in the store", slots);
            crate::switches::note_root_count("  ... of which functions", store.funcs.len());
            crate::switches::note_root_count(
                "  ... of which table slots",
                store
                    .tables
                    .iter()
                    .map(|table| table.entries.len())
                    .sum::<usize>(),
            );
            crate::switches::note_root_count(
                "  ... of which element slots",
                store
                    .instances
                    .iter()
                    .map(|instance| instance.elems.iter().flatten().map(Vec::len).sum::<usize>())
                    .sum::<usize>(),
            );
            crate::switches::note_root_count("  ... of which exceptions", store.exceptions.len());
            crate::switches::note_root_count("  ... of which globals", store.globals.len());
            let live = crate::wasm::runtime::store_counts(self);
            crate::switches::note_root_count("  ... of which live functions", live.functions);
            crate::switches::note_root_count("  ... of which live instances", live.instances);
        }
        tracer.from(3);
        tracer.value(self.native_new_target);
        tracer.value(self.native_this);
        for frame in &self.stacks.natives {
            tracer.object(frame.function);
            tracer.value(frame.this);
            tracer.value(frame.new_target);
        }
        // The job being run, the generator it resumes, and the promises an async trace begins from.
        let task = self.stacks.task;
        // Only the words its kind wrote, the others are from some job long gone and name what may
        // have been collected since.
        match task.what {
            crate::trace::Task::NONE => {}
            crate::trace::Task::ADOPT => tracer.object(task.target),
            crate::trace::Task::PLAIN => {
                tracer.value(task.resolve);
                tracer.object(task.target);
            }
            _ => tracer.value(task.handler),
        }
        // What an instruction decided and the next step has not picked up yet.
        tracer.value(self.pending.value);
        tracer.object(self.running_native);
        tracer.from(4);
        for (&_, &symbol) in &self.internal_slots {
            tracer.symbol(symbol);
        }
        self.host_classes.trace(tracer);
        if tracer.minor {
            for &symbol in self.registered_fresh.traced(true) {
                tracer.symbol(symbol);
            }
        } else {
            for (&_, &symbol) in &self.symbol_registry {
                tracer.symbol(symbol);
            }
        }
        for &symbol in &self.well_known {
            tracer.symbol(symbol);
        }
        // Eight strings held for the life of the engine. See `Engine::type_of_names`.
        if let Some(names) = self.type_of_names {
            for name in names {
                tracer.string(name);
            }
        }
        // And thirteen. See `Engine::trap_names`.
        if let Some(names) = self.trap_names.as_deref() {
            for &name in names {
                tracer.string(name);
            }
        }
        tracer.from(5);
        if tracer.minor {
            for &(value, _) in self.kept_fresh.traced(true) {
                tracer.value(value);
            }
        } else {
            for &(value, _) in &self.kept {
                tracer.value(value);
            }
        }
        step(self, tracer, "what the host kept");
        tracer.from(6);
        for waiter in &self.waiters {
            tracer.object(waiter.promise);
        }
        step(self, tracer, "the waiters");
        for timer in self.timers.iter() {
            tracer.value(timer.callback);
            for &argument in &timer.args {
                tracer.value(argument);
            }
        }
        step(self, tracer, "the timers");
        if attributing {
            let now = crate::os::time::Instant::now();
            crate::switches::note_root_count("  ... of which timers", self.timers.len());
            let latest = self
                .timers
                .iter()
                .map(|timer| timer.due.saturating_duration_since(now).as_millis() as usize)
                .max()
                .unwrap_or(0);
            crate::switches::note_root_count("  ... of which ms to the latest", latest);
            crate::switches::note_root_count(
                "  ... of which entries in the eval cache",
                self.eval_cache.len(),
            );
        }
        tracer.from(7);
        if tracer.minor {
            for (&_, &(scope, _)) in self.realm.global_lexicals.iter() {
                tracer.scope(scope);
            }
            for realm in self.realms.iter().flatten() {
                for (&_, &(scope, _)) in realm.global_lexicals.iter() {
                    tracer.scope(scope);
                }
            }
        }
        tracer.from(8);
        if tracer.tracking {
            // A dead handle from the queue is named by its job's function and slot.
            let queued: Vec<Job> = self.queued_jobs();
            for job in queued {
                let Job::Call(function, args) = job else {
                    for held in job.values() {
                        assert!(
                            self.handle_exists(held),
                            "a queued job holds something dead"
                        );
                    }
                    continue;
                };
                assert!(
                    self.handle_exists(function),
                    "a queued job's function is dead"
                );
                for (at, argument) in args.into_iter().enumerate() {
                    assert!(
                        self.handle_exists(argument),
                        "argument {at} of a queued job is dead"
                    );
                }
                if function.is_object() {
                    let id = ObjectId::from_raw(function.as_handle());
                    // Each property read where it lives, since a lookup could make a cell inside
                    // the marking.
                    let shape = self.objects.get(id).shape;
                    for (key, location) in self.shapes.properties_of(shape) {
                        if location
                            .attributes
                            .contains(crate::heap::shape::Attributes::LAZY_PROTOTYPE)
                        {
                            continue;
                        }
                        let held = self.objects.get(id).slot(location.slot);
                        if !self.handle_exists(held) {
                            let name = self.key_text(key);
                            panic!("a queued job's `{name}` is dead");
                        }
                    }
                }
            }
        }
        self.each_queued_value(tracer.minor, |held| tracer.value(held));
        // The host's context, which the next job made or the next rejection noted keeps.
        tracer.value(self.continuation_data());
        // A graph being fetched holds its promise and its realm until its last module arrives.
        self.loading.trace(tracer);
        step(self, tracer, "the job queue");
        tracer.from(2);
        for &id in &self.object_roots {
            tracer.object(id);
        }
        step(self, tracer, "the object roots");
        tracer.from(9);
        for n in 0..self.stack_top {
            // Under a stress run the slot number says how a dead handle came to be there.
            if tracer.tracking && !self.handle_exists(self.stack[n]) {
                let names: Vec<(usize, usize, StringId)> = self
                    .frames
                    .iter()
                    .map(|frame| {
                        let name = self
                            .codes
                            .try_get(frame.code)
                            .map_or(StringId::NONE, |code| code.name);
                        (frame.base, frame.stack_base, name)
                    })
                    .collect();
                let bases: Vec<String> = names
                    .into_iter()
                    .map(|(base, stack_base, name)| {
                        let name = if self.strings.is_live(name) {
                            self.strings.to_rust_string(name)
                        } else {
                            String::new()
                        };
                        format!("{base}..{stack_base} `{name}`")
                    })
                    .collect();
                panic!(
                    "stack slot {n} of {} is dead; frames hold {}",
                    self.stack_top,
                    bases.join(", ")
                );
            }
            tracer.value(self.stack[n]);
        }
        step(self, tracer, "the operand stack");
        tracer.value(self.jit.error);
        // Compiled code's frames and registers, word by word, see `heap::stack`. A word is a root
        // when it names a live slot, as a tagged value or as an address inside the object slab.
        if self.compiled_stack_top != 0 {
            tracer.from(20);
            // The scan reads from where it is called, so a verifier reads the words the collection
            // read.
            let naming = crate::switches::stack_roots().filter(|_| attributing && !tracer.minor);
            let mut places = Vec::new();
            let found = tracer.given_stack.take().unwrap_or_else(|| {
                let mut found = Vec::new();
                crate::heap::stack::scan(
                    self.compiled_stack_top,
                    &self.precise_frames,
                    |word, at| {
                        found.push(word);
                        if naming.is_some() {
                            places.push(at);
                        }
                    },
                );
                found
            });
            if crate::switches::verify_heap() {
                tracer.read_stack = Some(found.clone());
            }
            // Compiled code's fresh objects have no start bit yet, so their holes are walked once
            // here.
            let handles = found
                .iter()
                .map(|&word| Value::from_bits(word))
                .filter(|value| value.is_object())
                .map(Value::as_handle);
            let addresses = found
                .iter()
                .map(|&word| word as usize)
                .filter(|&word| !Value::from_bits(word as u64).is_heap());
            self.objects.note_holes_of(handles, addresses);
            // And the scopes it made, which it holds by their tagged handles alone.
            let scopes = found
                .iter()
                .filter_map(|&word| rockjumper_jit::layout::scope_of(word));
            self.scopes.note_holes_of(scopes, std::iter::empty());
            // And the compact cells compiled WebAssembly made, by value, bare handle or address
            // ([`stack_cell_of`], `rockjumper_jit::opt::ownership`).
            let cage = self
                .aggregates
                .as_deref()
                .map_or(0, |cells| cells.base() as usize);
            let wasm_on_stack = self
                .wasm
                .as_deref()
                .is_some_and(|store| store.running > 0 || store.instantiating > 0);
            let cell_of = |word: u64| stack_cell_of(word, cage, wasm_on_stack);
            if let Some(cells) = self.aggregates.as_deref_mut() {
                cells.note_holes_of(
                    found.iter().filter_map(|&word| cell_of(word)),
                    std::iter::empty(),
                );
            }
            // And the strings it made, pieces and joins, bumped from the strings' cage.
            let strings = found
                .iter()
                .map(|&word| Value::from_bits(word))
                .filter(|value| value.is_string())
                .map(Value::as_handle);
            self.strings.note_holes_of(strings);
            for (index, word) in found.into_iter().enumerate() {
                let before = tracer.counted;
                let value = Value::from_bits(word);
                if value.is_heap() {
                    if self.handle_exists(value) {
                        tracer.value(value);
                    }
                } else if let Some(handle) = cell_of(word) {
                    // An aggregate compiled WebAssembly holds.
                    if let Some(cells) = self.aggregates.as_deref()
                        && cells
                            .try_get(crate::heap::aggregate::AggregateId::from_raw(handle))
                            .is_some()
                    {
                        tracer.aggregate(crate::heap::aggregate::AggregateId::from_raw(handle));
                    }
                } else if word & rockjumper_jit::layout::TAG_MASK
                    == rockjumper_jit::layout::TAG_SCOPE
                {
                    // A scope compiled code holds, perhaps one it made that nothing else holds yet.
                    let id = ScopeId::from_raw(word as u32);
                    if self.scopes.try_get(id).is_some() {
                        tracer.scope(id);
                    }
                } else if let Some(id) = self.objects.containing(word as usize) {
                    tracer.object(id);
                }
                if let Some(most) = naming {
                    self.drain(tracer);
                    let marked = tracer.counted - before;
                    let at = places.get(index).copied().unwrap_or(0);
                    if marked > most {
                        let (owner, record) =
                            crate::heap::stack::owner_of(at, self.compiled_stack_top)
                                .unwrap_or((0, 0));
                        let memory: fn(&Self) -> usize = Self::memory;
                        let memory = memory as *const () as usize;
                        let under = record.saturating_sub(at);
                        // Under the record are the registers the owner's prologue saved, its
                        // caller's.
                        let caller = if record != 0 && record < self.compiled_stack_top {
                            // SAFETY: the owner's frame record, inside the live stack below
                            // `compiled_stack_top`.
                            unsafe { *((record + 8) as *const usize) }
                        } else {
                            0
                        };
                        eprintln!(
                            "[stack root] {word:#x} at {at:#x} in the frame returned to at {owner:#x} (itself called from {caller:#x}), {under} bytes under its record, marked {marked} (Engine::memory at {memory:#x})"
                        );
                    }
                }
            }
            step(self, tracer, "the machine stack");
        }
        tracer.from(10);
        for frame in &self.frames {
            tracer.value(frame.this);
            tracer.value(frame.new_target);
            tracer.value(frame.arguments);
            tracer.object(frame.function);
            // The running generator, reachable only from its frame while its body runs.
            tracer.object(frame.generator);
            tracer.scope(frame.scope);
            tracer.code(frame.code);
        }
        step(self, tracer, "the interpreter's frames");
        tracer.from(0);
        // The parser's atoms are weak at a major collection, so a page does not keep every name it
        // ran. Atoms made since the last collection stay roots (`Engine::atom_strings`).
        for &id in &self.young_atoms {
            tracer.string(id);
        }
        for &id in &self.printed {
            tracer.string(id);
        }
        if tracer.minor {
            for held in self
                .number_strings
                .iter()
                .filter(|held| held.id != StringId::NONE.raw())
            {
                tracer.string(StringId::from_raw(held.id));
            }
            // Old bodies are not walked at a minor collection, and a body can acquire a new
            // template object after promotion, so these edges are kept until the next major walk.
            for &id in &self.young_templates {
                tracer.object(id);
            }
        }
        step(self, tracer, "the atoms and template objects");
        // A module lives as long as its realm, whose module map names it, so a minor collection,
        // which frees no realm, keeps every one. A major one reaches them through their realms.
        tracer.from(11);
        if tracer.minor {
            for module in &self.modules {
                Self::trace_module(module, tracer);
            }
        }
        step(self, tracer, "the modules");
        if attributing {
            // Everything else has been drained, so what is marked from here is what nothing but
            // compiled code holds.
            self.drain(tracer);
            let before = tracer.counted;
            self.trace_jit(tracer);
            self.drain(tracer);
            crate::switches::note_root_count("the compiled code", tracer.counted - before);
        }
    }

    /// A root, offered only where a minor collection has something to do with it.
    ///
    /// [`Engine::offer_root`] of a place WebAssembly writes ([`Tracer::wasm_value`]).
    #[inline]
    pub(super) fn offer_wasm_root(&self, tracer: &mut Tracer, value: Value) {
        match value.as_aggregate() {
            Some(handle) => {
                let id = crate::heap::aggregate::AggregateId::from_raw(handle);
                // As [`Engine::offer_root`] turns an old object away at its bit, since a minor
                // collection walks every table slot and global of the store, nearly all old.
                if tracer.minor
                    && !tracer.tracking
                    && self
                        .aggregates
                        .as_deref()
                        .is_some_and(|cells| cells.is_marked(id))
                {
                    return;
                }
                tracer.aggregate(id);
            }
            None => self.offer_root(tracer, value),
        }
    }

    pub(super) fn offer_root(&self, tracer: &mut Tracer, value: Value) {
        if tracer.minor && !tracer.tracking {
            if value.is_object()
                && self
                    .objects
                    .is_marked(ObjectId::from_raw(value.as_handle()))
            {
                return;
            }
            if value.is_string()
                && self
                    .strings
                    .is_marked(StringId::from_raw(value.as_handle()))
            {
                return;
            }
        }
        tracer.value(value);
    }

    /// Walks everything the roots led to, on as many cores as it is worth.
    ///
    /// Threads write only atomic marks and read what nobody writes meanwhile ([`Marking`]).
    pub(super) fn drain(&mut self, tracer: &mut Tracer) {
        self.drain_until(tracer, None);
    }

    /// The walk to its end or to `deadline`, answering whether nothing is left.
    ///
    /// What is left stays on `tracer`'s worklist for the next slice (`engine::cycle`).
    pub(super) fn drain_until(
        &mut self,
        tracer: &mut Tracer,
        deadline: Option<crate::os::time::Instant>,
    ) -> bool {
        if !self.drain_once_until(tracer, deadline) {
            return false;
        }
        // A realm's or a wasm entry's roots are traced once reached, so the walk repeats.
        if !tracer.minor {
            loop {
                #[cfg(test)]
                {
                    self.reached_rounds += 1;
                }
                let realms = self.trace_reached_realms(tracer);
                let wasm = self.trace_reached_wasm(tracer);
                let templates = self.trace_reached_templates(tracer);
                if !realms && !wasm && !templates {
                    break;
                }
                if !self.drain_once_until(tracer, deadline) {
                    return false;
                }
            }
        }
        true
    }

    /// Template identity lives with a reachable site, so this repeats with the realm fixed point.
    pub(super) fn trace_reached_templates(&self, tracer: &mut Tracer) -> bool {
        let mut found = false;
        for (&(code, _), &object) in &self.template_objects {
            let code = CodeId::from_raw(code);
            if self.codes.is_marked(code) && !self.objects.is_marked(object) {
                if tracer.tracking {
                    tracer.current = Item::Code(code);
                }
                tracer.object(object);
                found = true;
            }
        }
        found
    }

    /// One walk of the worklist to its end or `deadline`, on several cores.
    ///
    /// What each thread had left goes back on `tracer`'s worklist.
    pub(super) fn drain_once_until(
        &mut self,
        tracer: &mut Tracer,
        deadline: Option<crate::os::time::Instant>,
    ) -> bool {
        let helpers = crate::heap::helper_threads::helpers();
        // A stress run names what held each item it walks, which is one worklist's story. And a
        // small walk is walked where it is, since waking helpers costs more than it does.
        let alone = tracer.tracking || crate::heap::helper_threads::threads() == 0;
        let budget = match (alone, crate::switches::gc_share()) {
            (true, _) => usize::MAX,
            (false, true) => 0,
            // Only after a minor that walked little, since parse trees want helpers early.
            (false, false) if tracer.minor && self.last_minor_marked < WALKED_ALONE_MINOR / 2 => {
                WALKED_ALONE_MINOR
            }
            (false, false) => WALKED_ALONE,
        };
        if let Err((parent, dead)) = self.walk(tracer, None, budget, deadline) {
            self.dead_item(parent, dead);
        }
        if tracer.work.is_empty() {
            return true;
        }
        if deadline.is_some_and(|deadline| crate::os::time::Instant::now() >= deadline) {
            return false;
        }
        let wanted = walk_helpers(
            if tracer.minor {
                self.last_minor_marked
            } else {
                // A major walks what the minors since the last made old as well.
                self.last_marked.max(self.last_minor_marked)
            },
            crate::heap::helper_threads::fastest_threads(),
            crate::heap::helper_threads::threads(),
        );
        let pool = Pool::new();
        let helped = std::sync::Mutex::new(Vec::new());
        let (engine, minor, deferring) = (Marking(&*self), tracer.minor, tracer.deferring);
        let help = |_: usize| {
            if !pool.join() {
                return;
            }
            let mut mine = Tracer {
                minor,
                deferring,
                ..Tracer::default()
            };
            // Nothing is tracked here, so nothing can be found dead.
            #[expect(
                clippy::let_underscore_must_use,
                reason = "nothing is tracked here, so the walk finds nothing dead to report"
            )]
            let _ = engine
                .engine()
                .walk(&mut mine, Some(&pool), usize::MAX, deadline);
            helped
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(mine);
        };
        helpers.run(wanted, &help, || {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "nothing is tracked here, so the walk finds nothing dead to report"
            )]
            let _ = engine
                .engine()
                .walk(tracer, Some(&pool), usize::MAX, deadline);
        });
        for mine in helped
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            // What a helper had left when the deadline came, nothing, where there was none.
            tracer.work.extend(mine.work);
            tracer.deferred.extend(mine.deferred);
            tracer.weak_tables.extend(mine.weak_tables);
            tracer.weak_refs.extend(mine.weak_refs);
            tracer.counted += mine.counted;
            tracer.outside += mine.outside;
            tracer.join_realms(&mine.realms_reached);
            tracer.wasm_reached.extend(mine.wasm_reached);
        }
        // And the chunks no thread took once the deadline had stopped them.
        tracer.work.extend(pool.leftover());
        tracer.work.is_empty()
    }

    /// One worklist walked, up to `budget` items or `deadline`, trading with `pool`.
    ///
    /// Answers the first item a stress run finds dead, with what held it.
    pub(super) fn walk(
        &self,
        tracer: &mut Tracer,
        pool: Option<&Pool>,
        budget: usize,
        deadline: Option<crate::os::time::Instant>,
    ) -> Result<(), (Item, Item)> {
        let mut left = budget;
        let mut clock = CLOCK_EVERY;
        let from = if tracer.minor {
            SHARED_FROM_MINOR
        } else {
            SHARED_FROM
        };
        let mut since_given = 0usize;
        loop {
            while left > 0
                && let Some(item) = tracer.pop()
            {
                left -= 1;
                if tracer.tracking && !self.item_is_live(item) {
                    return Err((tracer.parent, item));
                }
                self.mark_item(item, tracer);
                if let Some(deadline) = deadline {
                    clock -= 1;
                    if clock == 0 {
                        clock = CLOCK_EVERY;
                        if crate::os::time::Instant::now() >= deadline {
                            if let Some(pool) = pool {
                                pool.stop();
                            }
                            return Ok(());
                        }
                    }
                }
                // The oldest half, where a thread waits ([`SHARED_FROM`]), and not again before
                // [`GIVEN_EVERY`] more items are walked here, unless there are [`GIVEN_AT_ONCE`].
                since_given += 1;
                if let Some(pool) = pool
                    && (since_given >= GIVEN_EVERY || tracer.work.len() >= GIVEN_AT_ONCE)
                    && tracer.work.len() >= from
                    && pool.wanted()
                {
                    since_given = 0;
                    let given = (tracer.work.len() / 2).min(SHARED_MOST);
                    pool.give(tracer.work.drain(..given).collect());
                }
            }
            if left == 0 {
                return Ok(());
            }
            match pool.and_then(Pool::take) {
                Some(chunk) => tracer.work = chunk.into(),
                None => return Ok(()),
            }
        }
    }

    /// Marks one item and puts what it points at on the worklist.
    pub(super) fn mark_item(&self, item: Item, tracer: &mut Tracer) {
        match item {
            Item::Root(_) => {}
            Item::Object(id) => self.mark_object(id, tracer),
            Item::Marked(id) => self.trace_object(id, tracer),
            Item::String(id) => self.mark_string(id, tracer),
            Item::BigInt(id) => {
                // Nothing points out of a number, so marking one is the end of that walk.
                self.bigints.mark(id);
            }
            Item::Symbol(id) => {
                if id.is_some()
                    && !self.symbols.mark(id)
                    && let Some(description) = self.symbols.get(id).description
                {
                    tracer.string(description);
                }
            }
            Item::Scope(id) => self.mark_scope(id, tracer),
            Item::Aggregate(id) => self.mark_aggregate(id, tracer),
            Item::Shape(id) => {
                if let Some((parent, proto, key, field_type)) = self.shapes.mark(id) {
                    tracer.shape(parent);
                    tracer.object(proto);
                    tracer.key(key);
                    tracer.shape(field_type);
                    for key in self.shapes.own_keys(id) {
                        tracer.key(key);
                    }
                }
            }
            Item::Function(id) => self.mark_function(id, tracer),
            Item::Code(id) => self.mark_code(id, tracer),
        }
    }

    /// A dangling handle named, `dead` gone while `held` pointed at it.
    pub(super) fn dead_item(&mut self, held: Item, dead: Item) -> ! {
        let held_item = held;
        let held = self.describe_item(held);
        let state = match dead {
            Item::String(id) => format!(
                "string {id:?} live/young/dirty/marked {:?}",
                self.strings.gen_probe(id)
            ),
            Item::Object(id) | Item::Marked(id) => {
                format!("object {id:?} {:?}", self.objects.probe(id))
            }
            Item::Scope(id) => format!("scope {id:?} {:?}", self.scopes.probe(id)),
            _ => String::from("other"),
        };
        let lines = |engine: &Self, item: Item| match item {
            Item::Object(id) | Item::Marked(id) => format!("{:?}", engine.objects.probe(id)),
            Item::Scope(id) => format!("{:?}", engine.scopes.probe(id)),
            _ => String::new(),
        };
        let (held_lines, dead_lines) = (lines(self, held_item), lines(self, dead));
        let dead = self.describe_item(dead);
        panic!(
            "{dead} is dead and {held} still points at it (collection {}, {state}); holder {held_lines}; dead {dead_lines}",
            self.collections
        );
    }

    /// Whether what a value points at is still in its arena.
    pub(super) fn handle_exists(&self, value: Value) -> bool {
        if !value.is_heap() {
            return true;
        }
        let handle = value.as_handle();
        if value.is_object() {
            return self.objects.try_get(ObjectId::from_raw(handle)).is_some();
        }
        if value.is_string() {
            return self.strings.is_live(StringId::from_raw(handle));
        }
        if value.is_symbol() {
            return self.symbols.try_get(SymbolId::from_raw(handle)).is_some();
        }
        if value.is_bigint() {
            return self
                .bigints
                .try_get(crate::heap::bigint::BigIntId::from_raw(handle))
                .is_some();
        }
        true
    }

    /// Whether what an item names is still there.
    pub(super) fn item_is_live(&self, item: Item) -> bool {
        match item {
            Item::Root(_) => true,
            Item::Object(id) | Item::Marked(id) => self.objects.try_get(id).is_some(),
            Item::String(id) => self.strings.is_live(id),
            Item::Symbol(id) => self.symbols.try_get(id).is_some(),
            Item::Scope(id) => self.scopes.try_get(id).is_some(),
            Item::Function(id) => self.functions.try_get(id).is_some(),
            Item::Code(id) => self.codes.try_get(id).is_some(),
            Item::BigInt(id) => self.bigints.try_get(id).is_some(),
            Item::Shape(id) => self.shapes.try_get(id).is_some(),
            Item::Aggregate(id) => self
                .aggregates
                .as_deref()
                .is_some_and(|cells| cells.try_get(id).is_some()),
        }
    }

    /// What an item is, in enough detail to name the bug it is part of.
    pub(super) fn describe_item(&mut self, item: Item) -> String {
        match item {
            Item::Root(which) => WHENCE
                .get(which as usize)
                .copied()
                .unwrap_or("somewhere in the engine")
                .to_string(),
            Item::Object(id) | Item::Marked(id) => {
                let Some(object) = self.objects.try_get(id) else {
                    return format!("dead object #{}", id.raw());
                };
                let shape = object.shape;
                let kind = match *object.data() {
                    ObjectData::Function { .. } => "a function",
                    ObjectData::Internal(_) => "a side table",
                    ObjectData::Primitive(_) => "a wrapper",
                    ObjectData::Arguments { .. } => "an `arguments` object",
                    ObjectData::Array { .. } => "an array",
                    ObjectData::Date(_) => "a `Date`",
                    ObjectData::Error => "an error",
                    ObjectData::Promise { .. } => "a promise",
                    ObjectData::Generator { .. } => "a generator",
                    ObjectData::Table { .. } => "a collection",
                    ObjectData::TableIterator { .. } => "a collection's iterator",
                    _ => "an object",
                };
                let keys = self.shape_key_text(shape);
                format!("object #{} ({kind} with {keys})", id.raw())
            }
            Item::String(id) => {
                if self.strings.is_live(id) {
                    let text = self.strings.to_rust_string(id);
                    format!("string #{} `{text}`", id.raw())
                } else {
                    format!("dead string #{}", id.raw())
                }
            }
            Item::Symbol(id) => format!("symbol #{}", id.raw()),
            Item::Scope(id) => format!("scope #{}", id.raw()),
            Item::Aggregate(id) => format!("WebAssembly aggregate #{}", id.raw()),
            Item::Shape(id) => format!("shape #{}", id.raw()),
            Item::Function(id) => format!("function state #{}", id.raw()),
            Item::Code(id) => {
                // Its name, and whether a compiled body is installed for it, since what it holds
                // may be what that body baked in (`Engine::trace_installed`).
                let Some(code) = self.codes.try_get(id) else {
                    return format!("dead code #{}", id.raw());
                };
                let name = if code.name.is_some() {
                    self.strings.to_rust_string(code.name)
                } else {
                    String::new()
                };
                let body = match self.jit_installed(id) {
                    Some(Some(realm)) => format!(", compiled in realm {realm}"),
                    Some(None) => ", compiled".to_owned(),
                    None => String::new(),
                };
                format!("code #{} `{name}`{body}", id.raw())
            }
            Item::BigInt(id) => format!("bigint #{}", id.raw()),
        }
    }

    /// `ROCKJUMPER_GC_TRACE_RETAINING`, each program whose tree lazy compilation keeps alive.
    ///
    /// With its uncompiled bodies, its text and the path from a root.
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub(super) fn report_retaining_paths(
        &mut self,
        parents: &std::collections::HashMap<u64, Item>,
    ) {
        let mut programs: Vec<(usize, CodeId, usize, usize)> = Vec::new();
        let ids: Vec<CodeId> = self.codes.ids().collect();
        for id in ids {
            if !self.codes.is_marked(id) {
                continue;
            }
            let Some(lazy) = &self.codes.get(id).lazy else {
                continue;
            };
            let program = std::rc::Rc::as_ptr(&lazy.program) as usize;
            if let Some(entry) = programs.iter_mut().find(|(held, ..)| *held == program) {
                entry.2 += 1;
            } else {
                let source = lazy.program.source;
                programs.push((program, id, 1, self.source_len(source) as usize));
            }
        }
        eprintln!(
            "[retaining] collection {}: {} programs kept by bodies not yet compiled",
            self.collections,
            programs.len()
        );
        for (_, body, count, text) in programs {
            let mut path = vec![Item::Code(body)];
            while path.len() < 64
                && let Some(&parent) = path.last().and_then(|item| parents.get(&item.key()))
            {
                path.push(parent);
                if matches!(parent, Item::Root(_)) {
                    break;
                }
            }
            let steps: Vec<String> = path
                .into_iter()
                .map(|item| self.describe_item(item))
                .collect();
            eprintln!(
                "[retaining]   {count} bodies, {text} units of text: {}",
                steps.join(" <- ")
            );
        }
    }

    /// Why each realm a major collection kept is alive, the path from a root.
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub(super) fn report_realm_paths(
        &mut self,
        reachers: &[(u32, Item)],
        parents: &std::collections::HashMap<u64, Item>,
    ) {
        eprintln!(
            "[retaining] collection {}: {} realms reached",
            self.collections,
            reachers.len()
        );
        for &(realm, first) in reachers {
            let mut path = vec![first];
            while path.len() < 64
                && let Some(&parent) = path.last().and_then(|item| parents.get(&item.key()))
            {
                path.push(parent);
                if matches!(parent, Item::Root(_)) {
                    break;
                }
            }
            let steps: Vec<String> = path
                .into_iter()
                .map(|item| self.describe_item(item))
                .collect();
            eprintln!("[retaining]   realm {realm}: {}", steps.join(" <- "));
        }
    }

    /// A layout as a deopt trace names it, its number, constructor and property names.
    pub(crate) fn layout_text(&mut self, shape: ShapeId) -> String {
        let Some(proto) = self.shapes.try_get(shape).map(|held| held.proto) else {
            return format!("#{} (gone)", shape.raw());
        };
        let maker = if proto.is_none() {
            "null".to_string()
        } else {
            self.constructor_name(ObjectId::NONE, proto)
        };
        format!("#{} {maker} {}", shape.raw(), self.shape_key_text(shape))
    }

    /// The property names a shape holds, for [`Engine::describe_item`].
    pub(super) fn shape_key_text(&mut self, shape: ShapeId) -> String {
        let mut names = Vec::new();
        let mut at = shape;
        while at.is_some() && names.len() < 8 {
            let Some(entry) = self.shapes.try_get(at) else {
                break;
            };
            let (key, parent) = (entry.key, entry.parent);
            if parent.is_some() {
                names.push(match key {
                    PropertyKey::Index(index) => index.to_string(),
                    PropertyKey::Name(id) if self.strings.is_live(id) => {
                        self.strings.to_rust_string(id)
                    }
                    PropertyKey::Name(id) => format!("<dead string #{}>", id.raw()),
                    PropertyKey::Symbol(id) | PropertyKey::Private(id) => {
                        match self
                            .symbols
                            .try_get(id)
                            .and_then(|symbol| symbol.description)
                        {
                            Some(text) if self.strings.is_live(text) => {
                                format!("@{}", self.strings.to_rust_string(text))
                            }
                            _ => format!("@{}", id.raw()),
                        }
                    }
                });
            }
            at = parent;
        }
        if names.is_empty() {
            return "no properties".to_string();
        }
        names.reverse();
        format!("properties {}", names.join(", "))
    }

    /// Everything a side table holds, walked without going through its owner.
    ///
    /// A minor collection walks every one, since `m.set` writes the table without the barrier
    /// seeing the owner. A freed slot traces nothing.
    pub(super) fn walk_internal(&self, index: u32, tracer: &mut Tracer) {
        match self.internals.get(index as usize) {
            // An object standing for a WebAssembly store entry reaches the entry.
            Some(crate::heap::table::Internal::WasmTable(index)) => {
                tracer.wasm(crate::wasm::collect::Kind::Table.note(*index));
            }
            Some(crate::heap::table::Internal::WasmGlobal(index)) => {
                tracer.wasm(crate::wasm::collect::Kind::Global.note(*index));
            }
            Some(crate::heap::table::Internal::WasmMemory(index)) => {
                tracer.wasm(crate::wasm::collect::Kind::Memory.note(*index));
            }
            Some(crate::heap::table::Internal::WasmInstance(index)) => {
                tracer.wasm(crate::wasm::collect::Kind::Instance.note(*index));
            }
            Some(crate::heap::table::Internal::WasmException(index)) => {
                tracer.wasm(crate::wasm::collect::Kind::Exception.note(*index));
            }
            Some(crate::heap::table::Internal::WasmModule(index)) => {
                tracer.wasm(crate::wasm::collect::Kind::Module.note(*index));
            }
            Some(crate::heap::table::Internal::WasmTag(index)) => {
                tracer.wasm(crate::wasm::collect::Kind::Tag.note(*index));
            }
            Some(crate::heap::table::Internal::WasmHost(held)) => tracer.value(*held),
            Some(crate::heap::table::Internal::Members(members)) => {
                for &member in members {
                    tracer.object(member);
                }
            }
            // A pending disposal holds its resources and their methods for as long as the block
            // that opened it is running.
            Some(crate::heap::table::Internal::Disposal(state)) => {
                for entry in &state.resources {
                    tracer.value(entry.value);
                    tracer.value(entry.method);
                }
                if let Some(error) = state.pending {
                    tracer.value(error);
                }
            }
            // A `WeakRef` holds nothing. A contextified global's sandbox is reachable only from
            // here.
            Some(crate::heap::table::Internal::Sandbox(sandbox)) => tracer.object(*sandbox),
            Some(crate::heap::table::Internal::WeakRef(_)) => tracer.weak_ref(index),
            // A registry's callback and the values it will hand back are held strongly, the targets
            // and the unregister tokens are not.
            Some(crate::heap::table::Internal::Registry(state)) => {
                tracer.value(state.cleanup);
                for cell in state.cells() {
                    tracer.value(cell.held);
                }
                tracer.weak_ref(index);
            }
            // A view names its buffer by index, so its `ArrayBuffer` object is kept alive here, or
            // where it has none yet, what its own bytes hold and the realm that object will be of.
            Some(crate::heap::table::Internal::View(view)) => match self.buffer(view.buffer) {
                Some(buffer) if buffer.owner.is_some() => tracer.object(buffer.owner),
                Some(buffer) => {
                    tracer.value(buffer.detach_key);
                    tracer.realm(buffer.realm);
                }
                None => {}
            },
            Some(crate::heap::table::Internal::OwnView(buffer)) => {
                tracer.value(buffer.detach_key);
                tracer.realm(buffer.realm);
            }
            // The key a detach has to name, which may be any value a host chose.
            Some(crate::heap::table::Internal::Buffer(buffer)) => tracer.value(buffer.detach_key),
            // The copy the iterator steps belongs to it alone, the original expression is left
            // where it was.
            Some(crate::heap::table::Internal::MatchIterator(state)) => {
                let (regexp, subject) = (state.regexp, state.subject);
                tracer.object(regexp);
                tracer.string(subject);
            }
            // A namespace holds its module by index, and its module is its realm's, so reaching one
            // reaches the realm, whose module map traces the module.
            Some(crate::heap::table::Internal::Namespace(state)) => {
                if let Some(module) = self.modules.get(state.module as usize) {
                    tracer.realm(module.realm);
                }
            }
            // A `ShadowRealm` is its realm's one owner from the outside.
            Some(crate::heap::table::Internal::ShadowRealm(realm)) => tracer.realm(*realm),
            _ => {}
        }
    }

    pub(super) fn mark_object(&self, id: ObjectId, tracer: &mut Tracer) {
        if id.is_none() || tracer.deferring && !self.objects.is_old(id) || self.objects.mark(id) {
            return;
        }
        self.trace_object(id, tracer);
    }

    /// [`Engine::mark_object`] of an object whose mark is set, what it points at, on the worklist.
    pub(super) fn trace_object(&self, id: ObjectId, tracer: &mut Tracer) {
        tracer.counted += 1;
        // Marked where found rather than pushed, so marked cells cost a bit test. A stress run
        // pushes everything, to name what held a dangling handle.
        let (objects, strings, shapes) = (&self.objects, &self.strings, &self.shapes);
        let object = objects.get(id);
        // Each asked once, both look at the record's form.
        let (data, slots) = (object.data(), object.slots());
        if !tracer.minor {
            tracer.outside += object.memory_outside();
        }
        // Every slot its layout counts is there, and the record is its layout's size.
        debug_assert!(
            !shapes.holds(object.shape)
                || object.slots().len() >= shapes.get(object.shape).slot_count as usize,
            "an object with fewer slots than its layout counts"
        );
        #[cfg(any(debug_assertions, feature = "arena-guard"))]
        assert!(
            !shapes.holds(object.shape) || shapes.get(object.shape).capacity == object.capacity(),
            "{id:?}: a record of {} slots under a layout of {}",
            object.capacity(),
            shapes.get(object.shape).capacity
        );
        // Its runs live as long as it does, marked here, never read by a sweep.
        self.runs.mark(slots.spilled_values());
        self.runs.mark(object.elements.first_value());
        let direct = !tracer.tracking;
        // Written into each of its uses, a call per slot would be a large part of each object's
        // walk.
        let offer = #[inline(always)]
        |tracer: &mut Tracer, strings: &Strings, value: Value| {
            // A number, `undefined` or a boolean is nothing to mark, and needs no call to
            // `Tracer::value`, which this function is too large to inline.
            if !value.is_heap() {
                return;
            }
            if !direct {
                tracer.value(value);
            } else if value.is_object() {
                let child = ObjectId::from_raw(value.as_handle());
                if tracer.deferring {
                    if !objects.is_marked(child) {
                        tracer.push(Item::Object(child));
                    }
                } else if !objects.mark(child) {
                    tracer.push(Item::Marked(child));
                }
            } else if value.is_string() {
                let id = StringId::from_raw(value.as_handle());
                if (!tracer.deferring || strings.is_old(id))
                    && let Some((left, right)) = strings.mark(id)
                {
                    tracer.string(left);
                    tracer.string(right);
                }
            } else {
                tracer.value(value);
            }
        };
        if direct {
            if !tracer.minor
                && let Some((parent, proto, key, field_type)) = shapes.mark(object.shape)
            {
                tracer.shape(parent);
                tracer.object(proto);
                tracer.key(key);
                tracer.shape(field_type);
                for key in shapes.own_keys(object.shape) {
                    tracer.key(key);
                }
            }
        } else {
            tracer.shape(object.shape);
        }
        let (inline, spilled) = slots.halves();
        for &value in inline {
            offer(tracer, strings, value);
        }
        for &value in spilled {
            offer(tracer, strings, value);
        }
        match object.elements.traced() {
            // Doubles are no references, the run is never walked.
            ElementsRef::None | ElementsRef::Doubles(_) => {}
            ElementsRef::Dense(values) => {
                for &value in values {
                    offer(tracer, strings, value);
                }
            }
            ElementsRef::Sparse(map) => {
                for element in map.values() {
                    offer(tracer, strings, element.value);
                    offer(tracer, strings, element.setter);
                }
            }
        }
        match data {
            // Closures share their state and their scope, so the marked are not pushed again. A
            // helper's walk leaves functions to the pause, their table may be growing meanwhile.
            ObjectData::Function { state, scope, .. } => {
                let found = direct && !tracer.deferring;
                if !found || state.is_some() && !self.functions.is_marked(*state) {
                    tracer.function(*state);
                }
                if !found || scope.is_some() && !self.scopes.is_marked(*scope) {
                    tracer.scope(*scope);
                }
            }
            ObjectData::RegExp(pattern) => self.trace_pattern(*pattern, tracer),
            ObjectData::Primitive(value) => tracer.value(*value),
            // A collection's contents are marked through it, so a dead map's table can be freed.
            ObjectData::Arguments { map } if *map != u32::MAX => {
                if let Some(crate::heap::table::Internal::Arguments(held)) =
                    self.internals.get(*map as usize)
                {
                    tracer.scope(held.scope);
                }
            }
            ObjectData::Internal(index) => self.walk_internal(*index, tracer),
            // A proxy's two halves are reachable only through it, and a revoked one holds neither.
            ObjectData::Proxy {
                target, handler, ..
            } => {
                tracer.object(*target);
                tracer.object(*handler);
            }
            // What a promise settled with, or its reactions, reachable only from here.
            ObjectData::Promise { flags, word } => {
                if !crate::builtins::promise::pending(*flags) {
                    offer(tracer, strings, Value::from_bits(*word));
                } else if *word != 0 {
                    self.runs.mark(*word as *const Value);
                    // SAFETY: a pending promise's word is its live run, read while it is marked.
                    for &value in unsafe { crate::builtins::promise::run_values(*word) } {
                        offer(tracer, strings, value);
                    }
                }
            }
            // A generator's frame is reachable only through its object.
            ObjectData::Generator { frame, .. } => {
                let frame = crate::generator::GeneratorFrame::at(*frame);
                let queue = frame.queue();
                self.runs.mark(frame.first());
                if !queue.is_null() {
                    self.runs.mark(queue.cast_const());
                }
                tracer.code(frame.code());
                tracer.scope(frame.scope());
                tracer.scope(frame.base());
                for value in [
                    frame.function(),
                    frame.this(),
                    frame.arguments(),
                    frame.promise(),
                ] {
                    offer(tracer, strings, value);
                }
                // SAFETY: read while the collector runs, which writes no frame.
                let queued = unsafe { frame.queued() };
                // SAFETY: as above.
                let live = unsafe { frame.live() };
                for &value in queued.iter().chain(live) {
                    offer(tracer, strings, value);
                }
            }
            // A collection's entries are reachable through it, a weak one's settled after the
            // marking.
            ObjectData::Table { kind, table } => {
                if let Some(table) = crate::heap::ordered::Table::at(*table) {
                    self.runs.mark(table.first());
                    if crate::heap::ordered::TableKind::from_bits(*kind).weak() {
                        tracer.weak_table(id);
                    } else {
                        Self::mark_entries(table, tracer, strings, &offer);
                    }
                }
            }
            // An iterator walks its table and every table it was rebuilt into.
            ObjectData::TableIterator { table, .. } => {
                let mut held = crate::heap::ordered::Table::at(*table);
                while let Some(table) = held {
                    self.runs.mark(table.first());
                    held = table.next();
                    if held.is_none() {
                        Self::mark_entries(table, tracer, strings, &offer);
                    }
                }
            }
            // A compact WebAssembly cell's wrapper keeps its aggregate.
            ObjectData::HostExotic { class, word }
                if self
                    .wasm
                    .as_deref()
                    .is_some_and(|runtime| runtime.wrapper_class == Some(*class)) =>
            {
                tracer.aggregate(crate::heap::aggregate::AggregateId::from_raw(*word as u32));
            }
            _ => {}
        }
    }

    /// The keys and values of a table's entries.
    pub(super) fn mark_entries(
        table: crate::heap::ordered::Table,
        tracer: &mut Tracer,
        strings: &Strings,
        offer: &impl Fn(&mut Tracer, &Strings, Value),
    ) {
        let keys_only = table.kind().keys_only();
        for (_, key, value) in table.entries() {
            offer(tracer, strings, key);
            if !keys_only {
                offer(tracer, strings, value);
            }
        }
    }

    /// Marks a string and what a rope or view points at.
    pub(super) fn mark_string(&self, id: StringId, tracer: &mut Tracer) {
        if tracer.deferring && !self.strings.is_old(id) {
            return;
        }
        if let Some((left, right)) = self.strings.mark(id) {
            tracer.string(left);
            tracer.string(right);
        }
    }

    /// Marks a WebAssembly aggregate and offers its references.
    pub(super) fn mark_aggregate(
        &self,
        id: crate::heap::aggregate::AggregateId,
        tracer: &mut Tracer,
    ) {
        use crate::wasm::runtime::CellPlace;
        let Some(cells) = self.aggregates.as_deref() else {
            return;
        };
        if tracer.deferring && !cells.is_old(id) || cells.mark(id) {
            return;
        }
        tracer.counted += 1;
        let aggregate = cells.get(id);
        let Some(refs) = self
            .wasm
            .as_deref()
            .and_then(|runtime| runtime.gc_cells.get(aggregate.canonical as usize)?.as_ref())
        else {
            return;
        };
        let bytes = &aggregate.bytes;
        let direct = !tracer.tracking;
        let handle = |tracer: &mut Tracer, at: usize| {
            let mut word = [0u8; 4];
            word.copy_from_slice(&bytes[at..at + 4]);
            // Null's low word is one. A marked cell goes no further than its bit.
            let raw = u32::from_le_bytes(word);
            if raw >= rockjumper_jit::layout::AGGREGATE_FIRST {
                let child = crate::heap::aggregate::AggregateId::from_raw(raw);
                if !direct || !cells.is_marked(child) {
                    tracer.aggregate(child);
                }
            }
        };
        let value = |tracer: &mut Tracer, at: usize| {
            let mut word = [0u8; 8];
            word.copy_from_slice(&bytes[at..at + 8]);
            tracer.wasm_value(Value::from_bits(u64::from_le_bytes(word)));
        };
        if refs.array {
            let length = aggregate.length() as usize;
            match refs.places.first() {
                Some(&CellPlace::Handle(at)) => {
                    (0..length).for_each(|index| handle(tracer, at as usize + 4 * index));
                }
                Some(&CellPlace::Value(at)) => {
                    (0..length).for_each(|index| value(tracer, at as usize + 8 * index));
                }
                _ => {}
            }
        } else {
            for &place in &refs.places {
                match place {
                    CellPlace::Handle(at) => handle(tracer, at as usize),
                    CellPlace::Value(at) => value(tracer, at as usize),
                    CellPlace::Num(_) => {}
                }
            }
        }
    }

    pub(super) fn mark_scope(&self, id: ScopeId, tracer: &mut Tracer) {
        if id.is_none() || tracer.deferring && !self.scopes.is_old(id) || self.scopes.mark(id) {
            return;
        }
        let scope = self.scopes.get(id);
        if !tracer.minor {
            tracer.outside += scope.memory_outside();
        }
        // The description the scope reads names from, kept alive with it, and its names, which
        // nothing else holds, since the parser's atoms are not roots of a major collection.
        if scope.info_id.is_some() && !self.scope_infos_held.mark(scope.info_id) {
            trace_scope_names(self.scope_infos_held.get(scope.info_id), tracer);
        }
        if tracer.tracking || scope.parent.is_some() && !self.scopes.is_marked(scope.parent) {
            tracer.scope(scope.parent);
        }
        // The object a `with` opened, and the bindings a direct `eval` added, neither of which is
        // in `values`, both reachable only from here. An added binding's name is in no description
        // of the scope, so it is held here too, the next `eval` reading it.
        tracer.object(scope.object);
        if tracer.tracking {
            for &value in &scope.values {
                tracer.value(value);
            }
        } else {
            for &value in &scope.values {
                self.offer(tracer, value);
            }
        }
        for &(name, value) in scope.extra() {
            tracer.string(name);
            tracer.value(value);
        }
        // The environments its bindings are read through, a module's imports, forwarded to the
        // module that exports them, which reading them needs as much as their own.
        for link in scope.links() {
            tracer.scope(link.scope);
        }
    }

    /// A value a cell holds, an object or a string marked where found rather than pushed, so a
    /// marked one costs a bit test.
    ///
    /// [`Engine::trace_object`] keeps a copy of its own over the cages it already holds.
    #[inline(always)]
    fn offer(&self, tracer: &mut Tracer, value: Value) {
        if !value.is_heap() {
            return;
        }
        if value.is_object() {
            let child = ObjectId::from_raw(value.as_handle());
            if tracer.deferring {
                if !self.objects.is_marked(child) {
                    tracer.push(Item::Object(child));
                }
            } else if !self.objects.mark(child) {
                tracer.push(Item::Marked(child));
            }
        } else if value.is_string() {
            let id = StringId::from_raw(value.as_handle());
            if (!tracer.deferring || self.strings.is_old(id))
                && let Some((left, right)) = self.strings.mark(id)
            {
                tracer.string(left);
                tracer.string(right);
            }
        } else {
            tracer.value(value);
        }
    }

    pub(super) fn mark_function(&self, id: FunctionId, tracer: &mut Tracer) {
        if id.is_none() || self.functions.mark(id) {
            return;
        }
        if !tracer.minor {
            tracer.outside += self.functions.get(id).memory_outside();
        }
        // A function that can still be called keeps the realm it runs in.
        tracer.realm(self.functions.get(id).realm);
        tracer.object(self.functions.get(id).fields);
        tracer.object(self.functions.get(id).initializer);

        match &self.functions.get(id).kind {
            FunctionKind::Js { code, home } => {
                tracer.code(*code);
                tracer.object(*home);
            }
            // What a native closes over is its object's scope, traced with the object, and its name
            // as it was made the state's alone once `name` is redefined.
            FunctionKind::Native { .. } => tracer.string(self.functions.get(id).initial_name),
            FunctionKind::Bound { target, this, args } => {
                tracer.object(*target);
                tracer.value(*this);
                for &value in args {
                    tracer.value(value);
                }
            }
        }
    }

    /// Empties the keyed site lines whose name or symbol this collection did not mark.
    ///
    /// A line learns the key it is used with, which no constant of the body holds, and a freed
    /// key's id goes to the next one made. A minor frees names alone, since symbols die only in a
    /// major, which an old name does not in either.
    fn forget_dead_keys(&mut self, minor: bool) {
        let (strings, symbols) = (&self.strings, &self.symbols);
        let codes = &self.codes;
        self.keyed_names.retain(|&(id, line)| {
            let Some(code) = codes.try_get(id) else {
                return false;
            };
            let Some(cell) = code.caches.get(line as usize) else {
                return false;
            };
            let dead = match cell.get().key {
                PropertyKey::Name(name) => !strings.is_marked(name),
                PropertyKey::Symbol(symbol) => !minor && !symbols.is_marked(symbol),
                // A second key froze the line, which holds none.
                _ => return false,
            };
            if dead {
                cell.set(Cache::EMPTY);
                code.forget_seen(line);
            }
            !dead
        });
    }

    /// Empties the cache lines that name a layout no longer there.
    #[expect(
        clippy::needless_pass_by_ref_mut,
        reason = "changes the collector's code, `collect_inner`, which this is written into, is compiled anew"
    )]
    pub(super) fn forget_layouts(&mut self) {
        self.each_body_on_every_core(Self::forget_layouts_of);
    }

    /// `forget(engine, body)` for every body, on every core ([`Forgetting`]).
    ///
    /// Each body is one thread's, and `forget` writes only that body's lines.
    pub(super) fn each_body_on_every_core(&self, forget: fn(&Self, CodeId)) {
        let ids: Vec<CodeId> = self.codes.ids().collect();
        let next = std::sync::atomic::AtomicUsize::new(0);
        let engine = Forgetting(self);
        let work = |_: usize| {
            loop {
                let from = next.fetch_add(FORGOTTEN_TOGETHER, std::sync::atomic::Ordering::Relaxed);
                let Some(chunk) = ids.get(from..ids.len().min(from + FORGOTTEN_TOGETHER)) else {
                    return;
                };
                for &id in chunk {
                    forget(engine.engine(), id);
                }
            }
        };
        let wanted = if ids.len() < FORGOTTEN_ALONE {
            0
        } else {
            crate::heap::helper_threads::threads()
        };
        crate::heap::helper_threads::helpers().run(wanted, &work, || work(0));
    }

    /// Empties the lines of body `id` that name a gone layout or holder.
    pub(super) fn forget_layouts_of(&self, id: CodeId) {
        let code = self.codes.get(id);
        for line in code.caches.iter() {
            let entry = line.get();
            // Nothing learns a dictionary's layout without marking it ([`Engine::learnable`]).
            debug_assert!(
                [entry.shape, entry.next]
                    .into_iter()
                    .all(|shape| !self.shapes.holds(shape)
                        || !self.shapes.get(shape).unlearned_dictionary()),
                "a line learned a dictionary's layout it did not mark"
            );
            let stale = (entry.shape.is_some() && !self.shapes.holds(entry.shape))
                || (entry.next.is_some() && !self.shapes.holds(entry.next))
                || (entry.holder.is_some() && self.objects.try_get(entry.holder).is_none());
            if stale {
                // The key it interned is kept, that one is safe across a collection, since the
                // constant it came from is in the code being walked and holds the string.
                line.set(Cache {
                    key: entry.key,
                    polymorphic: entry.polymorphic,
                    ..Cache::EMPTY
                });
            }
        }
        // What a line moved on from names layouts and holders the same way, and is dropped the same
        // way.
        let Some(profile) = code.profile() else {
            return;
        };
        let mut seen = profile.seen.borrow_mut();
        // A remembered transition whose target layout has gone is dropped too.
        if !seen.is_empty() {
            seen.retain(|entry| {
                !((entry.shape.is_some() && !self.shapes.holds(entry.shape))
                    || (entry.next.is_some() && !self.shapes.holds(entry.next))
                    || (entry.holder.is_some() && self.objects.try_get(entry.holder).is_none()))
            });
        }
    }

    pub(super) fn mark_code(&self, id: CodeId, tracer: &mut Tracer) {
        if id.is_none() || self.codes.mark(id) {
            return;
        }
        // Borrowed, so a `Code`'s vectors are not copied, and in a major its installed body too
        // (`Engine::trace_jit`).
        if !tracer.is_minor() {
            self.trace_installed(id, tracer);
        }
        let code = self.codes.get(id);
        if !tracer.is_minor() {
            tracer.outside += code.budget_bytes();
        }
        // What its scopes call their slots, held by nothing else once the atoms are not roots.
        for shape in &code.scope_names {
            trace_scope_names(&shape.info, tracer);
        }
        // Its texts are mostly the program's names, old and marked by the time a minor gets here.
        let strings = &self.strings;
        tracer.string_unmarked(strings, code.name);
        tracer.string_unmarked(strings, code.inferred);
        tracer.string_unmarked(strings, code.source);
        tracer.string_unmarked(strings, code.source_text.get());
        tracer.function(code.shared_state.get());
        for constant in &code.constants {
            match constant {
                Constant::String(id) => tracer.string_unmarked(strings, *id),
                Constant::BigInt(id) => tracer.value(Value::bigint(id.raw())),
                Constant::Array(array) => {
                    for &value in &array.values {
                        tracer.value(value);
                    }
                }
                Constant::Object { keys } => {
                    for &key in keys {
                        tracer.string_unmarked(strings, key);
                    }
                }
                Constant::RegExp { pattern, flags, .. } => {
                    tracer.string_unmarked(strings, *pattern);
                    tracer.string_unmarked(strings, *flags);
                }
                Constant::TemplateStrings(parts) => {
                    for &id in parts.cooked.iter().chain(&parts.raw) {
                        tracer.string_unmarked(strings, id);
                    }
                }
                // A nested function is reachable only from this constant pool until its closure is
                // made.
                Constant::Function(nested) => tracer.code(*nested),
                Constant::Number(_) | Constant::Symbol(_) => {}
            }
        }
        // A stub its body was flushed from keeps the functions that body made, for the body
        // compiled again to make again (`crate::flush`).
        for &child in code.relazy().map_or(&[][..], |relazy| &relazy.children) {
            tracer.code(child);
        }
    }

    /// `ROCKJUMPER_GC_MEMORY_REPORT=1`, what [`Engine::memory`] is made of, largest first.
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub fn report_memory(&self) {
        if crate::switches::env("ROCKJUMPER_GC_MEMORY_REPORT").is_none() {
            return;
        }
        // What one of each costs, a slab's size divided by its slots, which every allocation writes
        // one of.
        eprintln!(
            "\n  one of each, in bytes: object {} and 8 a slot, its elements {}, its data {}, value {}, shape id {}",
            rockjumper_jit::layout::OBJECT_INLINE,
            size_of::<crate::heap::object::Elements>(),
            size_of::<ObjectData>(),
            size_of::<Value>(),
            size_of::<ShapeId>()
        );
        let objects_own: usize = self
            .objects
            .ids()
            .map(|id| self.objects.get(id).memory_outside())
            .sum();
        let scopes_own: usize = self
            .scopes
            .ids()
            .map(|id| self.scopes.get(id).memory_outside())
            .sum();
        let codes_own = self.bytecode_ledger().total();
        // What the bodies compiled at their first call keep of the code around them, to be turned
        // back into their stubs (`crate::flush`).
        let (mut kept_lazy, mut kept_bodies) = (0, 0);
        for id in self.codes.ids() {
            let code = self.codes.get(id);
            if code.lazy.is_none()
                && let Some(relazy) = code.relazy()
            {
                kept_lazy += relazy.from.memory();
                kept_bodies += 1;
            }
        }
        let mut rows: Vec<(&'static str, usize, String)> = vec![
            ("objects: what they point at", objects_own, String::new()),
            (
                "objects: the slabs",
                self.objects.memory(),
                format!(
                    "{} live in {} granules",
                    self.objects.live(),
                    self.objects.room_granules()
                ),
            ),
            ("strings", self.strings.memory(), String::new()),
            ("shapes", self.shapes.memory(), String::new()),
            (
                "codes: the bytecode",
                codes_own,
                format!(
                    "{} bodies flushed, {} of them compiled again",
                    self.bytecode_flushed, self.bytecode_recompiled
                ),
            ),
            (
                "codes: what a body keeps to be flushed",
                kept_lazy,
                format!("{kept_bodies} bodies"),
            ),
            ("codes: the slabs", self.codes.memory(), String::new()),
            ("scopes: what they hold", scopes_own, String::new()),
            ("scopes: the slabs", self.scopes.memory(), String::new()),
            ("functions", self.functions.memory(), String::new()),
            ("bigints", self.bigints.memory(), String::new()),
            ("symbols", self.symbols.memory(), String::new()),
            (
                "the operand stack",
                self.stack.capacity() * size_of::<Value>(),
                String::new(),
            ),
            (
                "the frame stack",
                self.frames.capacity() * size_of::<Frame>(),
                String::new(),
            ),
            (
                "the shared tables",
                self.known
                    .as_ref()
                    .map_or(0, |_| size_of::<[Known; KNOWN_SIZE]>())
                    + self
                        .instances
                        .as_ref()
                        .map_or(0, |_| size_of::<[Instance; INSTANCES_SIZE]>())
                    + self
                        .creations
                        .as_ref()
                        .map_or(0, |_| size_of::<[Creation; CREATIONS_SIZE]>()),
                String::new(),
            ),
            ("what the host holds", self.external_bytes, String::new()),
            (
                "the native root list",
                self.roots.capacity() * size_of::<Value>(),
                format!("{} rooted now", self.roots.len()),
            ),
        ];
        let root_counts = crate::switches::root_counts();
        if !root_counts.is_empty() {
            eprintln!("\n  what each root source was the first to mark, at the last collection");
            eprintln!("         objects  root");
            for &(what, count) in &root_counts {
                eprintln!("    {count:>12}  {what}");
            }
            for (at, &value) in self
                .roots
                .iter()
                .enumerate()
                .filter(|(at, _)| *at < 16 || *at + 16 >= self.roots.len())
            {
                if value.is_object() {
                    let object = self.objects.get(ObjectId::from_raw(value.as_handle()));
                    eprintln!("[root-value] {at} {value:?} {:?}", object.data());
                } else {
                    eprintln!("[root-value] {at} {value:?}");
                }
            }
        }
        rows.sort_by_key(|&(_, bytes, _)| std::cmp::Reverse(bytes));
        let total: usize = rows.iter().map(|&(_, bytes, _)| bytes).sum();
        eprintln!(
            "\n  what the engine is holding: {:.1} MB in all",
            total as f64 / 1e6
        );
        eprintln!("              MB   share  what");
        for (name, bytes, note) in rows {
            if bytes == 0 {
                continue;
            }
            let note = if note.is_empty() {
                String::new()
            } else {
                format!("  ({note})")
            };
            eprintln!(
                "    {:>12.1} {:>6.1}%  {name}{note}",
                bytes as f64 / 1e6,
                bytes as f64 * 100.0 / total as f64
            );
        }
        // What the memory cost, `mutator` the share not collecting.
        let ran = crate::switches::since_start() / 1e3;
        let collecting = self.gc_time.as_secs_f64();
        eprintln!(
            "\n  what it cost to hold that: {} collections ({} major, {} minor), {:.0} ms in all, \
             {:.1}% of a {:.1} s run; mutator {:.4}",
            self.collections,
            self.majors,
            self.collections - self.majors,
            collecting * 1e3,
            if ran > 0.0 {
                collecting * 100.0 / ran
            } else {
                0.0
            },
            ran,
            if ran > 0.0 {
                1.0 - collecting / ran
            } else {
                1.0
            },
        );
    }

    /// `ROCKJUMPER_GC_HEAP_CENSUS=1`, the objects by kind and owner at the largest heap a major left.
    ///
    /// `ROCKJUMPER_GC_HEAP_CENSUS=kinds` adds each cage's cells by size.
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub fn report_census(&mut self) {
        if crate::switches::env("ROCKJUMPER_GC_HEAP_CENSUS").is_none() {
            return;
        }
        self.note_census();
        if let Some((_, text)) = self.census_peak.take() {
            eprint!("{text}");
        }
        let mut made: Vec<(&'static str, (u64, u64))> = self.made.drain().collect();
        made.sort_by_key(|&(_, (_, bytes))| std::cmp::Reverse(bytes));
        let total: u64 = made.iter().map(|&(_, (_, bytes))| bytes).sum();
        eprintln!(
            "\n  the objects made between collections, by what they are: {:.1} MB\n       objects        MB  B/object  what",
            total as f64 / 1e6
        );
        for (kind, (count, bytes)) in made {
            eprintln!(
                "    {count:>10} {:>9.1} {:>9.0}  {kind}",
                bytes as f64 / 1e6,
                bytes as f64 / count as f64
            );
        }
        if census::wanted() {
            self.report_kinds();
        }
    }

    /// The objects made since the last collection, by kind.
    pub(super) fn note_made(&mut self) {
        for id in self.objects.ids() {
            if self.objects.is_marked(id) {
                continue;
            }
            let object = self.objects.get(id);
            let kind = object.data().name();
            let bytes = object.capacity().inline_at()
                + 8 * object.slots().capacity()
                + object.slots().memory()
                + object.elements.memory();
            let row = self.made.entry(kind).or_default();
            row.0 += 1;
            row.1 += bytes as u64;
        }
    }

    /// The census of the heap as it stands, kept where it is the largest yet.
    pub(crate) fn note_census(&mut self) {
        #[derive(Default)]
        struct Row {
            count: usize,
            record: usize,
            spilled: usize,
            elements: usize,
            held: usize,
            used: usize,
        }
        let mut rows: FxHashMap<(&'static str, ObjectId), Row> = FxHashMap::default();
        for id in self.objects.ids() {
            let object = self.objects.get(id);
            let (proto, used) = if object.shape.is_some() {
                let shape = self.shapes.get(object.shape);
                (shape.proto, shape.slot_count as usize)
            } else {
                (ObjectId::NONE, 0)
            };
            let row = rows.entry((object.data().name(), proto)).or_default();
            row.count += 1;
            row.record += object.capacity().inline_at() + 8 * object.slots().capacity();
            row.spilled += object.slots().memory();
            row.elements += object.elements.memory();
            row.held += object.slots().capacity() + object.slots().spilled_len();
            row.used += used;
        }
        let bytes = |row: &Row| row.record + row.spilled + row.elements;
        let total: usize = rows.values().map(bytes).sum();
        if self
            .census_peak
            .as_ref()
            .is_some_and(|&(peak, _)| peak >= total)
        {
            return;
        }
        let mut rows: Vec<((&'static str, ObjectId), Row)> = rows.into_iter().collect();
        rows.sort_by_key(|(_, row)| std::cmp::Reverse(bytes(row)));
        let count: usize = rows.iter().map(|(_, row)| row.count).sum();
        let mut text = format!(
            "\n  the objects by what they are and whose prototype, at the largest heap a major collection left: {count} objects, {:.1} MB\n       objects   records   spilled  elements  B/object  slots used  what\n",
            total as f64 / 1e6
        );
        for ((kind, proto), row) in rows.iter().take(30) {
            let name = self.census_name(*proto);
            let used = if row.held > 0 {
                row.used as f64 * 100.0 / row.held as f64
            } else {
                0.0
            };
            writeln!(
                text,
                "    {:>10} {:>8.2}M {:>8.2}M {:>8.2}M {:>9.0} {:>10.0}%  {kind} of {name}",
                row.count,
                row.record as f64 / 1e6,
                row.spilled as f64 / 1e6,
                row.elements as f64 / 1e6,
                bytes(row) as f64 / row.count as f64,
                used,
            )
            .expect("a String takes every write");
        }
        self.census_peak = Some((total, text));
    }

    /// What the census calls the instances of `proto`, its `constructor` by name.
    pub(super) fn census_name(&mut self, proto: ObjectId) -> String {
        if proto.is_none() {
            return "no prototype".to_string();
        }
        let held = self.objects.get(proto);
        let constructor = self
            .shapes
            .lookup(held.shape, self.realm.keys.constructor)
            .map(|at| held.slot(at.slot));
        match constructor.filter(|value| value.is_object()) {
            Some(constructor) => {
                let name = self.name_of_function(ObjectId::from_raw(constructor.as_handle()));
                if name.is_empty() {
                    format!("#{}", proto.raw())
                } else {
                    format!("{name}.prototype")
                }
            }
            None => format!("#{}", proto.raw()),
        }
    }

    /// Roughly how many bytes the heap occupies.
    #[must_use]
    pub fn memory(&self) -> usize {
        // What each object holds outside its record, the record is a cell, counted with its cage's.
        let objects: usize = self
            .objects
            .ids()
            .map(|id| self.objects.get(id).memory_outside())
            .sum();
        let scopes: usize = self
            .scopes
            .ids()
            .map(|id| self.scopes.get(id).memory_outside())
            .sum();
        let functions: usize = self
            .functions
            .ids()
            .map(|id| self.functions.get(id).memory_outside())
            .sum();
        self.memory_beside(
            objects + scopes + functions + self.bytecode_ledger().total(),
            self.live_buffer_bytes(),
        )
    }

    /// [`Engine::memory`] as a major collection's marking found it, read after the sweep.
    pub(super) fn marked_memory(&self, outside: usize) -> usize {
        self.memory_beside(
            outside + self.cached_bytes(),
            self.incremental.buffers_at_major,
        )
    }

    /// The bodies only the caches hold, and the dead ones not let go of yet.
    pub(crate) fn cached_bytes(&self) -> usize {
        self.compilation_cache.budget_bytes()
            + self
                .eval_cache
                .iter()
                .filter_map(|entry| entry.template.as_ref())
                .map(crate::compilation_cache::Template::budget_bytes)
                .sum::<usize>()
            + self
                .graveyard
                .iter()
                .map(|code| code.budget_bytes())
                .sum::<usize>()
    }

    /// The engine's own tables, its stacks, its roots, the jobs waiting, the inline caches' shared
    /// tables and the names its programs were written with.
    ///
    /// A built-in's loop may queue jobs or root values with no end, so these count too, and so does
    /// the compiler's interner, which keeps every name a program evaluated ever wrote.
    pub(crate) fn table_bytes(&self) -> usize {
        self.waits_bytes()
            + self.interner.memory()
            + self.stack.capacity() * size_of::<Value>()
            + self.frames.capacity() * size_of::<Frame>()
            + self.roots.capacity() * size_of::<Value>()
            + self.jit.jobs_memory()
            + self
                .known
                .as_ref()
                .map_or(0, |_| size_of::<[Known; KNOWN_SIZE]>())
            + self
                .instances
                .as_ref()
                .map_or(0, |_| size_of::<[Instance; INSTANCES_SIZE]>())
            + self
                .creations
                .as_ref()
                .map_or(0, |_| size_of::<[Creation; CREATIONS_SIZE]>())
    }

    /// What [`Engine::memory`] adds beyond cells and buffers.
    pub(super) fn memory_beside(&self, walked: usize, buffers: usize) -> usize {
        walked
            // The slabs themselves, since an arena never gives back its high-water mark.
            + self.objects.memory()
            + self.bigints.memory()
            + self.scopes.memory()
            + self.codes.memory()
            + self.strings.memory()
            + self.shapes.memory()
            + self.symbols.memory()
            + self.functions.memory()
            + self.table_bytes()
            // The records of objects with internal slots, and what a registry's cells hold.
            + self.internals.capacity() * size_of::<crate::heap::table::Internal>()
            + self
                .internals
                .iter()
                .map(|internal| match internal {
                    crate::heap::table::Internal::Registry(state) => state.memory(),
                    crate::heap::table::Internal::DateTimeFormat(format) => format.memory(),
                    _ => 0,
                })
                .sum::<usize>()
            // And what the host holds for the engine (`Engine::adjust_external_memory`).
            + self.external_bytes
            // And the buffers' bytes, behind one object each as well.
            + buffers
    }

    /// What is still alive, grouped by layout, the retention report.
    ///
    /// An object's layout names its properties, so the grouping names the type being kept.
    #[must_use]
    pub fn retention_report(&mut self, top: usize) -> String {
        let mut counts: FxHashMap<u32, (u64, usize)> = FxHashMap::default();
        for id in self.objects.ids() {
            let held = self.objects.get(id);
            let row = counts.entry(held.shape.raw()).or_default();
            row.0 += 1;
            row.1 += held.memory();
        }
        let mut rows: Vec<(u32, (u64, usize))> = counts.into_iter().collect();
        rows.sort_by_key(|&(shape, (count, bytes))| {
            (std::cmp::Reverse(bytes), std::cmp::Reverse(count), shape)
        });
        let mut out = String::from("live objects by layout, most memory first:\n");
        let live: u64 = rows.iter().map(|(_, (count, _))| count).sum();
        for (shape, (count, bytes)) in rows.iter().take(top) {
            let id = ShapeId::from_raw(*shape);
            let keys: Vec<PropertyKey> = self
                .shapes
                .properties_of(id)
                .iter()
                .take(6)
                .map(|(key, _)| *key)
                .collect();
            let names: Vec<String> = keys
                .iter()
                .map(|key| match key {
                    PropertyKey::Index(index) => index.to_string(),
                    PropertyKey::Name(name) => self.strings.to_rust_string(*name),
                    _ => "[a symbol or a private name]".to_string(),
                })
                .collect();
            let shown = if names.is_empty() {
                "no properties".to_string()
            } else {
                names.join(", ")
            };
            writeln!(
                out,
                "    {count:>10} live {:>8.1} KiB  shape {shape}: {shown}",
                *bytes as f64 / 1024.0
            )
            .expect("a String takes every write");
        }
        write!(out, "    {live} live objects in all").expect("a String takes every write");
        out
    }

    pub(super) fn resident() -> usize {
        let held = RESIDENT_PROBE.load(std::sync::atomic::Ordering::Relaxed);
        if held == 0 {
            return 0;
        }
        // SAFETY: the only value ever stored is a `fn() -> usize` from `set_resident_probe`.
        let probe: fn() -> usize = unsafe { std::mem::transmute::<usize, fn() -> usize>(held) };
        probe()
    }

    /// Whether the heap trace was asked for.
    pub(crate) fn heap_tracing(&self) -> bool {
        self.heap_trace
    }

    /// The syntax tree's arenas, for the next trace line.
    pub(crate) fn set_tree_parts(&mut self, parts: [usize; 9]) {
        self.tree_parts = Some(parts);
    }

    /// The same, with what the syntax tree costs beside it.
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub(crate) fn heap_note_tree(&mut self, what: &str, source: usize, tree: usize, nodes: usize) {
        if !self.heap_trace {
            return;
        }
        self.heap_note(what, source);
        eprintln!(
            "[heap] {:>14}  tree {:>8.1} MiB over {nodes} nodes, {} bytes each, {:.1}x its source",
            "",
            tree as f64 / (1024.0 * 1024.0),
            tree.checked_div(nodes).unwrap_or(0),
            if source == 0 {
                0.0
            } else {
                tree as f64 / source as f64
            },
        );
        if let Some(parts) = self.tree_parts.take() {
            let mut row = String::new();
            for (bytes, name) in parts
                .into_iter()
                .zip(rockjumper_syntax::ast::Ast::PART_NAMES)
            {
                if bytes > 0 {
                    write!(row, " {name} {:.1}", bytes as f64 / (1024.0 * 1024.0))
                        .expect("a String takes every write");
                }
            }
            eprintln!("[heap] {:>14}  of which:{row}", "");
        }
    }

    /// A line of the heap trace at a named point, where `ROCKJUMPER_GC_TRACE_PEAKS` asks.
    ///
    /// Printed at each loading phase, it says which phase the peak resident set belongs to.
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub(crate) fn heap_note(&mut self, what: &str, source: usize) {
        if !self.heap_trace {
            return;
        }
        let heap = self.memory();
        self.peak_heap = self.peak_heap.max(heap);
        eprintln!(
            "[heap] {what:>14}  heap {:>8.1} MiB   resident so far {:>8.1} MiB   of {:.1} MiB of source, {} bodies",
            heap as f64 / (1024.0 * 1024.0),
            Self::resident() as f64 / (1024.0 * 1024.0),
            source as f64 / (1024.0 * 1024.0),
            self.codes.len(),
        );
    }

    /// What the engine's own structures have grown to, for a statistics line.
    #[must_use]
    pub fn sizes(&self) -> String {
        let (holes, granules) = self.objects.holes_taken();
        format!(
            "stack {} slots ({} KB)   frames {}   roots {}   objects {} (windows refilled {} times, {} granules each)   shapes {}   strings {}   bodies {}   prototype generation {}",
            self.stack.len(),
            self.stack.len() * 8 / 1024,
            self.frames.capacity(),
            self.roots.capacity(),
            self.objects.len(),
            holes,
            granules.checked_div(holes).unwrap_or(0),
            self.shapes.len(),
            self.strings.len(),
            self.codes.len(),
            self.protos,
        )
    }

    /// Count arena holders before cache holders, so `cache_only_records` is independent of order.
    pub(crate) fn bytecode_ledger(&self) -> crate::bytecode::MemoryLedger {
        let mut ledger = crate::bytecode::MemoryLedger::default();
        for id in self.codes.ids() {
            ledger.include(self.codes.get(id), false);
        }
        self.compilation_cache.account(&mut ledger);
        for template in self
            .eval_cache
            .iter()
            .filter_map(|entry| entry.template.as_ref())
        {
            template.account(&mut ledger);
        }
        ledger
    }

    /// How the bytecode's parts are shared between code records, for a memory report.
    #[must_use]
    pub fn code_report(&self) -> String {
        let ledger = self.bytecode_ledger();
        let parts = ledger.parts;
        let bodies = ledger.storage.records as u64;
        let total: usize = parts.iter().sum();
        let names = [
            "the record",
            "instructions",
            "spans",
            "constants",
            "cache lines",
            "the call table",
            "scope names",
            "the rest",
        ];
        let mut out = format!(
            "bytecode {:.1} MiB over {bodies} bodies, {} bytes each:",
            total as f64 / (1024.0 * 1024.0),
            (total as u64).checked_div(bodies).unwrap_or(0)
        );
        let mut rows: Vec<(usize, &str)> = parts.iter().copied().zip(names).collect();
        rows.sort_by_key(|&(bytes, _)| std::cmp::Reverse(bytes));
        for (bytes, name) in rows {
            if bytes > 0 {
                write!(
                    out,
                    " {name} {:.1} ({}%)",
                    bytes as f64 / (1024.0 * 1024.0),
                    (bytes * 100).checked_div(total).unwrap_or(0)
                )
                .expect("a String takes every write");
            }
        }
        // How many of them ran, what feedback made at compile time holds in bodies entered fewer
        // than eight times.
        let (mut stubs, mut idle, mut few, mut many, mut few_feedback) =
            (0u64, 0u64, 0u64, 0u64, 0usize);
        for id in self.codes.ids() {
            let code = self.codes.get(id);
            if code.flags.contains(crate::bytecode::CodeFlags::LAZY) {
                stubs += 1;
                continue;
            }
            match code.invoked.get() {
                0 => idle += 1,
                1..8 => few += 1,
                _ => {
                    many += 1;
                    continue;
                }
            }
            let parts = code.memory_parts();
            few_feedback += parts[4] + parts[5];
        }
        write!(
            out,
            "; {stubs} stubs, {idle} never entered, {few} entered 1-7 times (cache lines and call table {:.1} MiB), {many} more",
            few_feedback as f64 / (1024.0 * 1024.0)
        ).expect("a String takes every write");
        out
    }

    /// What the layouts are, for a memory report.
    pub fn shape_report(&mut self) -> String {
        let (mut total, mut unique) = (0usize, 0usize);
        let mut by_proto: FxHashMap<ObjectId, usize> = FxHashMap::default();
        // By how many properties each has, up to 8, 32, 128, 1020, and more.
        let mut by_count = [0usize; 5];
        for id in self.shapes.ids() {
            let held = self.shapes.get(id);
            total += 1;
            unique += usize::from(held.unique());
            *by_proto.entry(held.proto).or_default() += 1;
            by_count[[8, 32, 128, 1020]
                .iter()
                .position(|&most| held.count <= most)
                .unwrap_or(4)] += 1;
        }
        let protos = by_proto.len();
        let mut rows: Vec<(ObjectId, usize)> = by_proto.into_iter().collect();
        rows.sort_by_key(|&(_, count)| std::cmp::Reverse(count));
        let top: Vec<String> = rows
            .into_iter()
            .take(12)
            .map(|(proto, count)| {
                let name = if proto.is_none() {
                    "null".to_string()
                } else {
                    self.constructor_name(ObjectId::NONE, proto)
                };
                format!("{count} {name}")
            })
            .collect();
        format!(
            "layouts {total} ({unique} an object's own, {} bytes a record; by properties ≤8 {}, ≤32 {}, ≤128 {}, ≤1020 {}, more {}) under {protos} prototypes, most: {}",
            size_of::<crate::heap::shape::Shape>(),
            by_count[0],
            by_count[1],
            by_count[2],
            by_count[3],
            by_count[4],
            top.join(", ")
        )
    }

    /// What the function states are, for the memory report.
    pub(crate) fn function_report(&self) -> String {
        let (mut shared, mut own, mut native, mut host, mut bound) =
            (0usize, 0usize, 0usize, 0usize, 0usize);
        for id in self.functions.ids() {
            match &self.functions.get(id).kind {
                FunctionKind::Js { code, .. } => {
                    if self
                        .codes
                        .try_get(*code)
                        .is_some_and(|body| body.shared_state.get() == id)
                    {
                        shared += 1;
                    } else {
                        own += 1;
                    }
                }
                FunctionKind::Native { host: Some(_), .. } => host += 1,
                FunctionKind::Native { .. } => native += 1,
                FunctionKind::Bound { .. } => bound += 1,
            }
        }
        format!(
            "function states: {shared} a body's closures share, {own} a closure's own, {native} natives, {host} the host's, {bound} bound ({} bytes each)",
            size_of::<FunctionState>()
        )
    }

    /// A report of what the heap holds, in words, for a shell's diagnostics.
    pub fn heap_report(&self) -> String {
        let mib = |bytes: usize| bytes as f64 / (1024.0 * 1024.0);
        let contents: usize = self
            .objects
            .ids()
            .map(|id| self.objects.get(id).memory())
            .sum();
        let scopes: usize = self
            .scopes
            .ids()
            .map(|id| self.scopes.get(id).memory())
            .sum();
        let codes = self.bytecode_ledger().total();
        format!(
            "heap {:.1} MiB = objects {:.1} slab + {:.1} contents (live {} in {} granules)  \
functions {:.1} (live {} of {})  codes {:.1} slab + {:.1}  strings {:.1}  shapes {:.1} ({})  \
scopes {:.1} slab + {:.1}  symbols {:.1}  bigints {:.1}  stack {:.1}  frames {:.1}",
            mib(self.memory()),
            mib(self.objects.memory()),
            mib(contents),
            self.objects.len(),
            self.objects.room_granules(),
            mib(self.functions.memory()),
            self.functions.len(),
            self.functions.capacity(),
            mib(self.codes.memory()),
            mib(codes),
            mib(self.strings.memory()),
            mib(self.shapes.memory()),
            self.shapes.len(),
            mib(self.scopes.memory()),
            mib(scopes),
            mib(self.symbols.memory()),
            mib(self.bigints.memory()),
            mib(self.stack.capacity() * size_of::<Value>()),
            mib(self.frames.capacity() * size_of::<Frame>()),
        )
    }
}

/// One piece of [`Engine::concat_texts`], literal text or a program's string.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Piece<'a> {
    Text(&'a str),
    String(StringId),
}

/// A depth in the native root stack.
///
/// Returned by [`Api::root`] and handed back to [`Engine::unroot`]. Not `Drop`, since
/// dropping it would need a borrow of the engine the caller is using.
///
/// [`Api::root`]: crate::Api::root
#[derive(Clone, Copy, Debug)]
pub struct RootGuard {
    pub(super) depth: usize,
}

/// The compact cell a word of a compiled frame may name.
///
/// By value, or by a bare handle the optimizing tier has not tagged again.
pub(super) fn compact_cell_of(word: u64) -> Option<u32> {
    rockjumper_jit::layout::aggregate_of(word).or_else(|| {
        (word >> 32 == 0 && word as u32 >= rockjumper_jit::layout::AGGREGATE_FIRST)
            .then_some(word as u32)
    })
}

/// The compact cell a word of the machine stack names, in the cage at `base`.
///
/// Compiled WebAssembly also holds a cell by its bare handle or its address ([`compact_cell_of`],
/// [`cell_at`]), in its own frames and in the calls they make, all while a call into wasm runs.
/// With `wasm_on_stack` false only a tagged reference names one. A bare word is then an integer,
/// or what a gone body left in a slot a later frame never wrote, which would keep a gone program
/// alive.
pub(super) fn stack_cell_of(word: u64, base: usize, wasm_on_stack: bool) -> Option<u32> {
    if wasm_on_stack {
        compact_cell_of(word).or_else(|| cell_at(word, base))
    } else {
        rockjumper_jit::layout::aggregate_of(word)
    }
}

/// The handle of the cell whose first granule `word` addresses, in the cage at `base`.
pub(super) fn cell_at(word: u64, base: usize) -> Option<u32> {
    let offset = (word as usize).wrapping_sub(base);
    (base != 0
        && offset < crate::heap::cage::CAGE
        && offset.is_multiple_of(crate::heap::cage::GRANULE))
    .then_some((offset / crate::heap::cage::GRANULE) as u32)
}

/// One thing left to mark.
#[derive(Clone, Copy)]
pub(super) enum Item {
    /// One of the places a walk starts, named by [`WHENCE`].
    Root(u8),
    Object(ObjectId),
    /// An object marked where found, to be walked.
    ///
    /// Never while a cycle runs (`Tracer::deferring`).
    Marked(ObjectId),
    String(StringId),
    Symbol(SymbolId),
    Scope(ScopeId),
    Shape(ShapeId),
    Function(FunctionId),
    Code(CodeId),
    BigInt(crate::heap::bigint::BigIntId),
    Aggregate(crate::heap::aggregate::AggregateId),
}

impl Item {
    /// The item as one word, for a table keyed by items (`ROCKJUMPER_GC_TRACE_RETAINING`).
    pub(super) fn key(self) -> u64 {
        let (kind, raw) = match self {
            Self::Root(which) => (0u64, u32::from(which)),
            Self::Object(id) | Self::Marked(id) => (1, id.raw()),
            Self::String(id) => (2, id.raw()),
            Self::Symbol(id) => (3, id.raw()),
            Self::Scope(id) => (4, id.raw()),
            Self::Shape(id) => (5, id.raw()),
            Self::Function(id) => (6, id.raw()),
            Self::Code(id) => (7, id.raw()),
            Self::BigInt(id) => (8, id.raw()),
            Self::Aggregate(id) => (9, id.raw()),
        };
        kind << 32 | u64::from(raw)
    }
}

impl Default for Item {
    fn default() -> Self {
        Self::Root(0)
    }
}

// The worklist is as long as the live heap is wide, so an item stays eight bytes.
const _: () = assert!(
    size_of::<Item>() == 8,
    "compiled code lays `Item` out in 8 bytes"
);

/// Where a walk can start, what [`Item::Root`] names.
pub(super) const WHENCE: [&str; 23] = [
    "the engine",
    "a realm's intrinsics",
    "the roots a built-in took",
    "the value an instruction is holding",
    "the interned symbols and well-known names",
    "the values held to the end of the turn",
    "a pending timer or waiter",
    "a global lexical binding",
    "a queued job",
    "the operand stack",
    "a call frame",
    "a loaded module",
    "a layout made since the last collection",
    "an old object the barrier remembered",
    "an old scope the barrier remembered",
    "an old function the barrier remembered",
    "a body, every one of which a minor collection walks",
    "a rope laid out since the last collection",
    "a side table written to since the last collection",
    "the WebAssembly store",
    "a word on the machine stack",
    "a young cell a cycle reached",
    "a compiled body still running or newly installed",
];

/// [`WHENCE`]'s name for what compiled bodies hold (`Engine::trace_jit`).
pub(crate) const COMPILED_BODIES: u8 = 22;
const _: () = assert!(
    WHENCE.len() == COMPILED_BODIES as usize + 1,
    "the compiled bodies' name is the last of the root names"
);

/// How many items a marking thread walks between looks at the clock.
pub(super) const CLOCK_EVERY: u32 = 256;

/// How many items a marking walks on the collector's thread before calling helpers in.
pub(super) const WALKED_ALONE: usize = 4096;

/// The same in a minor collection after one that walked fewer than half as many.
///
/// Waking helpers for a few thousand survivors costs more than it saves.
pub(super) const WALKED_ALONE_MINOR: usize = 32_768;

/// How many objects the last collection of a kind marked from which its next walk is lent to
/// every helper, slower cores too ([`walk_helpers`]).
pub(super) const SPREAD_FROM: usize = 1 << 18;

/// The helpers of a walk after one of its kind that marked `last` objects.
///
/// `fastest`, the helpers on the fastest cores alone, under [`SPREAD_FROM`], else `all`. A short walk
/// is over before a helper on a slower core has walked its share, and waits for it. A long one gains
/// more from that core than the wait at its end costs.
pub(super) fn walk_helpers(last: usize, fastest: usize, all: usize) -> usize {
    if last < SPREAD_FROM { fastest } else { all }
}

/// How many items a thread holds before giving the oldest half to one waiting.
///
/// Low enough that a depth-first tree walk shares its subtrees, high enough to avoid ping-pong.
pub(super) const SHARED_FROM: usize = 16;

/// The same in a minor collection, which one thread marks fast.
pub(super) const SHARED_FROM_MINOR: usize = 64;

/// The most items a thread gives away at once, half of what it has.
pub(super) const SHARED_MOST: usize = 4096;

/// How many items a thread walks between gives.
pub(super) const GIVEN_EVERY: usize = 512;

/// How many held items let a thread give some away at once.
pub(super) const GIVEN_AT_ONCE: usize = 64;

/// The engine, lent to the marking threads.
///
/// They only read the engine's thread-local parts, and every write is an atomic mark or line byte
/// (`heap::arena::claim`). The engine's thread marks alongside and joins them at the end.
pub(super) struct Marking<'a>(pub(super) &'a Engine);

/// The names a scope description gives its slots, marked.
pub(crate) fn trace_scope_names(info: &crate::heap::scope::ScopeInfo, tracer: &mut Tracer) {
    for &name in info
        .names
        .iter()
        .chain(info.lexical.iter())
        .chain(info.immutable.iter().map(|(name, _)| name))
        .chain(std::iter::once(&info.function))
    {
        tracer.string(name);
    }
}

/// The engine lent to the threads that empty stale cache lines.
///
/// Each body is one thread's ([`Engine::each_body_on_every_core`]).
pub(super) struct Forgetting<'a>(pub(super) &'a Engine);

// SAFETY: see the type's paragraph.
unsafe impl Sync for Forgetting<'_> {}

impl Forgetting<'_> {
    pub(super) const fn engine(&self) -> &Engine {
        self.0
    }
}

/// Bodies a thread takes at a time, and below which the collector walks them alone.
///
/// A program of a few thousand bodies has tens of thousands of lines, which one thread walks in
/// several times what calling the helpers costs.
pub(super) const FORGOTTEN_TOGETHER: usize = 256;
pub(super) const FORGOTTEN_ALONE: usize = 1024;

// SAFETY: see the type's paragraph, while it is lent, every thread holding it only reads the heap
// and writes marks atomically, and the lender does the same until every helper has been joined.
unsafe impl Sync for Marking<'_> {}

impl Marking<'_> {
    /// The engine lent. A method, so that a closure borrows the loan and not the engine inside it.
    pub(super) const fn engine(&self) -> &Engine {
        self.0
    }
}

/// The work the marking threads share, cut down.
///
/// The marking is over when no thread is working and no chunk is left ([`Pool::join`]).
pub(super) struct Pool {
    pub(super) state: std::sync::Mutex<Pooled>,
    pub(super) wake: std::sync::Condvar,
    /// How many threads are waiting for work, read without the lock.
    pub(super) waiting: std::sync::atomic::AtomicUsize,
    /// How many chunks the pool holds, read without the lock.
    pub(super) held: std::sync::atomic::AtomicUsize,
    /// Whether a round holds the marking ([`Pool::hold`]), read without the lock.
    pub(super) holding: std::sync::atomic::AtomicBool,
}

pub(super) struct Pooled {
    pub(super) chunks: Vec<Vec<Item>>,
    pub(super) working: usize,
    /// How many of the working threads a round has parked ([`Pool::park`]).
    pub(super) parked: usize,
    pub(super) over: bool,
    /// Whether a slice's deadline stopped the marking ([`Pool::leftover`]).
    pub(super) stopped: bool,
}

impl Pool {
    pub(super) fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(Pooled {
                chunks: Vec::new(),
                working: 1,
                parked: 0,
                over: false,
                stopped: false,
            }),
            wake: std::sync::Condvar::new(),
            waiting: std::sync::atomic::AtomicUsize::new(0),
            held: std::sync::atomic::AtomicUsize::new(0),
            holding: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// A helper arriving, counted as working unless the marking is over.
    pub(super) fn join(&self) -> bool {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.over || state.stopped {
            return false;
        }
        state.working += 1;
        true
    }

    /// A slice's deadline is past, so every thread stops.
    pub(super) fn stop(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.stopped = true;
        drop(state);
        self.wake.notify_all();
    }

    /// A pool no thread walks yet, a marking lent to the helpers (`engine::concurrent`).
    pub(super) fn background(chunks: Vec<Vec<Item>>) -> Self {
        let held = chunks.len();
        Self {
            state: std::sync::Mutex::new(Pooled {
                chunks,
                working: 0,
                parked: 0,
                over: false,
                stopped: false,
            }),
            wake: std::sync::Condvar::new(),
            waiting: std::sync::atomic::AtomicUsize::new(0),
            held: std::sync::atomic::AtomicUsize::new(held),
            holding: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// A round holds the marking (`engine::cycle`), every walking thread parking between items.
    ///
    /// Answers once all have, so the round reads both the program's and the helpers' writes.
    pub(super) fn hold(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.holding
            .store(true, std::sync::atomic::Ordering::Relaxed);
        while state.working > state.parked {
            state = self
                .wake
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    /// Whether a round holds the marking, asked by a walking thread before it parks.
    pub(super) fn held(&self) -> bool {
        self.holding.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// A walking thread parked until the round that holds the marking lets it go.
    pub(super) fn park(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self.held() {
            return;
        }
        state.parked += 1;
        self.wake.notify_all();
        while self.held() {
            state = self
                .wake
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        state.parked -= 1;
    }

    /// The round lets the marking go, with `chunks` more to walk.
    pub(super) fn release(&self, chunks: Vec<Vec<Item>>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.over = state.over && chunks.is_empty();
        state.chunks.extend(chunks);
        self.held
            .store(state.chunks.len(), std::sync::atomic::Ordering::Relaxed);
        self.holding
            .store(false, std::sync::atomic::Ordering::Relaxed);
        drop(state);
        self.wake.notify_all();
    }

    /// Whether every thread has run out of work.
    pub(super) fn over(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .over
    }

    /// A thread leaving at a slice's end, giving what it had left to the pool.
    pub(super) fn leave(&self, chunk: Vec<Item>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !chunk.is_empty() {
            state.chunks.push(chunk);
            self.held
                .store(state.chunks.len(), std::sync::atomic::Ordering::Relaxed);
        }
        state.working -= 1;
        drop(state);
        self.wake.notify_all();
    }

    /// The chunks no thread took, taken out of a pool that stays shared.
    pub(super) fn take_leftover(&self) -> Vec<Item> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.held.store(0, std::sync::atomic::Ordering::Relaxed);
        std::mem::take(&mut state.chunks)
            .into_iter()
            .flatten()
            .collect()
    }

    /// The chunks no thread took, once every thread has stopped.
    pub(super) fn leftover(self) -> Vec<Item> {
        self.state
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .chunks
            .into_iter()
            .flatten()
            .collect()
    }

    /// Whether a thread waits for work no chunk in the pool is there for.
    pub(super) fn wanted(&self) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        self.waiting.load(Relaxed) > self.held.load(Relaxed)
    }

    /// Hands a chunk to a waiting thread.
    pub(super) fn give(&self, chunk: Vec<Item>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.chunks.push(chunk);
        self.held
            .store(state.chunks.len(), std::sync::atomic::Ordering::Relaxed);
        drop(state);
        self.wake.notify_one();
    }

    /// More work, or `None` at the end of the marking.
    pub(super) fn take(&self) -> Option<Vec<Item>> {
        use std::sync::atomic::Ordering::Relaxed;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.working -= 1;
        // One walking thread fewer for a round that waits for them to park.
        if self.held() {
            self.wake.notify_all();
        }
        self.waiting.fetch_add(1, Relaxed);
        loop {
            // Stopped by a deadline, the chunks are the lender's.
            if state.stopped {
                self.waiting.fetch_sub(1, Relaxed);
                return None;
            }
            // Held by a round, nothing is taken, and the marking is not over, until it lets go.
            if self.held() {
                state = self
                    .wake
                    .wait(state)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                continue;
            }
            if let Some(chunk) = state.chunks.pop() {
                self.held.store(state.chunks.len(), Relaxed);
                state.working += 1;
                self.waiting.fetch_sub(1, Relaxed);
                return Some(chunk);
            }
            if state.working == 0 || state.over {
                state.over = true;
                self.waiting.fetch_sub(1, Relaxed);
                drop(state);
                self.wake.notify_all();
                return None;
            }
            state = self
                .wake
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

/// The worklist of the marking phase.
///
/// Explicit rather than recursive, since an object graph is as deep as the program made it. A
/// deque, walked at its back and given away from its front ([`Engine::walk`]).
#[derive(Default)]
pub(crate) struct Tracer {
    pub(super) work: std::collections::VecDeque<Item>,
    /// Weak collections, found while marking and settled afterwards.
    pub(super) weak_tables: Vec<ObjectId>,
    /// Their entries whose keys the marking did not reach, by table and entry, for the clearing.
    pub(super) dead_entries: Vec<(u32, u32)>,
    /// The cells whose wasm wrappers the marking did not reach, `None` where nothing was looked at.
    pub(super) dead_wrappers: Option<Vec<u32>>,
    /// Side tables holding a `WeakRef`'s target or a registry's cells, likewise.
    pub(super) weak_refs: Vec<u32>,
    /// What put each item on the worklist, kept only when the engine explains itself.
    ///
    /// Under a stress run a dead handle is reported with the object that still held it.
    pub(super) whence: Vec<Item>,
    /// The item being walked now, which is what everything pushed from here came from.
    pub(super) current: Item,
    /// What pushed the item being walked now.
    pub(super) parent: Item,
    /// Whether to keep [`Tracer::whence`] at all.
    pub(super) tracking: bool,
    /// The item each item was first reached from (`ROCKJUMPER_GC_TRACE_RETAINING`).
    pub(super) parents: Option<std::collections::HashMap<u64, Item>>,
    /// Whether this is a minor collection ([`Shapes`]).
    pub(super) minor: bool,
    /// Whether this is a major in part ([`Settled`]).
    pub(super) in_part: bool,
    /// Whether cells not old when the cycle began are passed over (`engine::cycle`).
    ///
    /// The barrier remembers writes into old cells only, so the finish reaches young ones from the
    /// roots.
    pub(super) deferring: bool,
    /// Old cells marked and left for the finish (`engine::concurrent`).
    pub(super) deferred: Vec<Item>,
    /// The realms reached, a bit each, which a major traces once reached.
    pub(super) realms_reached: Vec<u64>,
    /// The realms whose own roots a major collection has traced.
    pub(super) realms_traced: Vec<u64>,
    /// The WebAssembly store entries reached (`crate::wasm::collect`).
    pub(super) wasm_reached: Vec<u64>,
    /// What first reached each realm (`ROCKJUMPER_GC_TRACE_RETAINING`).
    pub(super) realm_reachers: Vec<(u32, Item)>,
    /// How many objects this trace was the first to mark (`ROCKJUMPER_GC_TRACE_ROOTS`).
    pub(super) counted: usize,
    /// What the marked objects hold outside their cells, so no walk counts it again.
    pub(super) outside: usize,
    /// The machine stack's words as this trace read them, for the verifier.
    pub(super) read_stack: Option<Vec<u64>>,
    pub(super) given_stack: Option<Vec<u64>>,
}

impl std::fmt::Debug for Tracer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tracer")
            .field("pending", &self.work.len())
            .finish_non_exhaustive()
    }
}

impl Tracer {
    /// How many items wait to be walked.
    #[cfg(test)]
    #[cfg_attr(
        miri,
        expect(
            dead_code,
            reason = "read only where code is compiled, which Miri leaves out"
        )
    )]
    pub(crate) fn pending(&self) -> usize {
        self.work.len()
    }

    /// A minor collection's.
    #[cfg(test)]
    #[cfg_attr(
        miri,
        expect(
            dead_code,
            reason = "read only where code is compiled, which Miri leaves out"
        )
    )]
    pub(crate) fn of_a_minor() -> Self {
        Self {
            minor: true,
            ..Self::default()
        }
    }

    pub(super) fn pop(&mut self) -> Option<Item> {
        let item = self.work.pop_back()?;
        if self.tracking {
            // Two different things, what pushed *this* item, which is who to blame when it turns
            // out to be dead, and this item itself, which is what its own children came from.
            self.parent = self.whence.pop().unwrap_or_default();
            self.current = item;
            if let Some(parents) = &mut self.parents {
                parents.entry(item.key()).or_insert(self.parent);
            }
        }
        Some(item)
    }

    /// Says where the items pushed from here on came from.
    #[inline]
    pub(crate) fn from(&mut self, which: u8) {
        if self.tracking {
            self.current = Item::Root(which);
        }
    }

    /// Adds one item, remembering what it came from when asked to.
    #[inline]
    pub(super) fn push(&mut self, item: Item) {
        self.work.push_back(item);
        if self.tracking {
            self.whence.push(self.current);
        }
    }

    /// Notes a weak collection whose entries are decided after the marking.
    pub(crate) fn weak_table(&mut self, object: ObjectId) {
        self.weak_tables.push(object);
    }

    /// Notes a `WeakRef` or a `FinalizationRegistry`, for the same reason.
    pub(crate) fn weak_ref(&mut self, index: u32) {
        self.weak_refs.push(index);
    }

    /// Each weak collection and side table noted once, in the order found.
    ///
    /// A cycle notes a rewritten cell again (`engine::cycle`), which this undoes.
    pub(super) fn dedup_weak(&mut self) {
        self.weak_tables.sort_unstable();
        self.weak_tables.dedup();
        let mut seen = rustc_hash::FxHashSet::default();
        self.weak_refs.retain(|&index| seen.insert(index));
    }

    /// Marks whatever a value points at, if it points at anything.
    #[inline]
    pub(crate) fn value(&mut self, value: Value) {
        if !value.is_heap() {
            return;
        }
        let handle = value.as_handle();
        if value.is_object() {
            self.push(Item::Object(ObjectId::from_raw(handle)));
        } else if value.is_string() {
            self.push(Item::String(StringId::from_raw(handle)));
        } else if value.is_symbol() {
            self.push(Item::Symbol(SymbolId::from_raw(handle)));
        } else if value.is_bigint() {
            self.push(Item::BigInt(crate::heap::bigint::BigIntId::from_raw(
                handle,
            )));
        }
    }

    /// Marks an object.
    #[inline]
    pub(crate) fn object(&mut self, id: ObjectId) {
        if id.is_some() {
            self.push(Item::Object(id));
        }
    }

    /// Whether this is a minor collection's trace.
    #[inline]
    pub(crate) fn is_minor(&self) -> bool {
        self.minor
    }

    /// Notes that a realm is reached, what can run in it is alive.
    #[inline]
    pub(crate) fn realm(&mut self, index: u32) {
        let (word, bit) = (index as usize / 64, index % 64);
        if word >= self.realms_reached.len() {
            self.realms_reached.resize(word + 1, 0);
        }
        if self.parents.is_some() && self.realms_reached[word] & (1 << bit) == 0 {
            self.realm_reachers.push((index, self.current));
        }
        self.realms_reached[word] |= 1 << bit;
    }

    /// Notes a WebAssembly store entry reached, for a major collection to mark.
    #[inline]
    pub(crate) fn wasm(&mut self, noted: u64) {
        if !self.minor {
            self.wasm_reached.push(noted);
        }
    }

    /// The store entries reached since the last time this was asked.
    pub(crate) fn take_wasm(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.wasm_reached)
    }

    /// Joins the realms another tracer reached.
    pub(super) fn join_realms(&mut self, reached: &[u64]) {
        if self.realms_reached.len() < reached.len() {
            self.realms_reached.resize(reached.len(), 0);
        }
        for (mine, &theirs) in self.realms_reached.iter_mut().zip(reached) {
            *mine |= theirs;
        }
    }

    /// The first reached realm not yet traced, noted traced (`engine::measure`).
    pub(super) fn take_untraced_realm(&mut self) -> Option<u32> {
        if self.realms_traced.len() < self.realms_reached.len() {
            self.realms_traced.resize(self.realms_reached.len(), 0);
        }
        for (word, (&reached, traced)) in self
            .realms_reached
            .iter()
            .zip(self.realms_traced.iter_mut())
            .enumerate()
        {
            let new = reached & !*traced;
            if new != 0 {
                let bit = new.trailing_zeros();
                *traced |= 1 << bit;
                return Some((word * 64) as u32 + bit);
            }
        }
        None
    }

    /// The reached realms not yet traced, now counted as traced.
    pub(super) fn take_untraced_realms(&mut self) -> Vec<u32> {
        if self.realms_traced.len() < self.realms_reached.len() {
            self.realms_traced.resize(self.realms_reached.len(), 0);
        }
        let mut fresh = Vec::new();
        for (word, (&reached, traced)) in self
            .realms_reached
            .iter()
            .zip(self.realms_traced.iter_mut())
            .enumerate()
        {
            let mut new = reached & !*traced;
            *traced |= reached;
            while new != 0 {
                fresh.push((word * 64) as u32 + new.trailing_zeros());
                new &= new - 1;
            }
        }
        fresh
    }

    /// Whether a major collection traced a realm.
    pub(super) fn traced_realm(&self, index: u32) -> bool {
        self.realms_traced
            .get(index as usize / 64)
            .is_some_and(|&word| word & (1 << (index % 64)) != 0)
    }

    /// Marks a string.
    #[inline]
    pub(crate) fn string(&mut self, id: StringId) {
        if id.is_some() {
            self.push(Item::String(id));
        }
    }

    /// Marks a string unless it is marked, as whatever marked it pushed what it points at.
    ///
    /// A trace that keeps a trail pushes it all the same, to say where it came from.
    #[inline]
    pub(crate) fn string_unmarked(&mut self, strings: &Strings, id: StringId) {
        if id.is_some() && (self.tracking || !strings.is_marked(id)) {
            self.push(Item::String(id));
        }
    }

    /// Marks a symbol.
    #[inline]
    pub(crate) fn symbol(&mut self, id: SymbolId) {
        if id.is_some() {
            self.push(Item::Symbol(id));
        }
    }

    /// Marks a scope.
    #[inline]
    pub(crate) fn scope(&mut self, id: ScopeId) {
        if id.is_some() {
            self.push(Item::Scope(id));
        }
    }

    /// Marks a WebAssembly aggregate of the compact cells.
    pub(crate) fn aggregate(&mut self, id: crate::heap::aggregate::AggregateId) {
        self.push(Item::Aggregate(id));
    }

    /// [`Tracer::value`] of a place WebAssembly writes, which may hold a compact cell.
    pub(crate) fn wasm_value(&mut self, value: Value) {
        match value.as_aggregate() {
            Some(handle) => self.aggregate(crate::heap::aggregate::AggregateId::from_raw(handle)),
            None => self.value(value),
        }
    }

    /// Marks a shape.
    #[inline]
    pub(crate) fn shape(&mut self, id: ShapeId) {
        if id.is_some() && !self.minor {
            self.push(Item::Shape(id));
        }
    }

    /// Marks a function's state.
    #[inline]
    pub(crate) fn function(&mut self, id: FunctionId) {
        if id.is_some() {
            self.push(Item::Function(id));
        }
    }

    /// Marks a compiled body.
    #[inline]
    pub(crate) fn code(&mut self, id: CodeId) {
        if id.is_some() {
            self.push(Item::Code(id));
        }
    }

    /// Marks whatever a property key names.
    #[inline]
    pub(crate) fn key(&mut self, key: PropertyKey) {
        match key {
            PropertyKey::Index(_) => {}
            PropertyKey::Name(id) => self.string(id),
            PropertyKey::Symbol(id) | PropertyKey::Private(id) => self.symbol(id),
        }
    }
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("objects", &self.objects.len())
            .field("strings", &self.strings.len())
            .field("shapes", &self.shapes.len())
            .field("frames", &self.frames.len())
            .finish_non_exhaustive()
    }
}

/// Whether a unit is an ASCII digit, for the array index check.
pub(super) trait AsciiDigitUnit {
    fn ascii_digit(self) -> bool;
}

impl AsciiDigitUnit for u16 {
    #[inline]
    fn ascii_digit(self) -> bool {
        (u16::from(b'0')..=u16::from(b'9')).contains(&self)
    }
}

/// The array index a piece of text spells, by [`Engine::string_as_index`]'s rule.
pub(super) fn text_as_index(text: &str) -> Option<u32> {
    let bytes = text.as_bytes();
    if bytes.is_empty() || bytes.len() > 10 {
        return None;
    }
    if bytes[0] == b'0' {
        return (bytes.len() == 1).then_some(0);
    }
    let mut value: u64 = 0;
    for &byte in bytes {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value * 10 + u64::from(byte - b'0');
    }
    // `2 ** 32 - 1` is a name and not an index, since an array's length would have to be one
    // larger.
    if value >= u64::from(u32::MAX) {
        None
    } else {
        Some(value as u32)
    }
}

#[cfg(test)]
mod walk_helper_tests {
    use super::{SPREAD_FROM, walk_helpers};

    #[test]
    fn a_walk_after_a_short_one_keeps_to_the_fastest_cores() {
        assert_eq!(walk_helpers(0, 5, 7), 5);
        assert_eq!(walk_helpers(SPREAD_FROM - 1, 5, 7), 5);
        assert_eq!(walk_helpers(SPREAD_FROM, 5, 7), 7);
        assert_eq!(walk_helpers(usize::MAX, 5, 7), 7);
    }
}

#[cfg(test)]
mod stack_cell_tests {
    use super::stack_cell_of;
    use rockjumper_jit::layout::{AGGREGATE_FIRST, TAG_AGGREGATE};

    #[test]
    fn a_bare_cell_word_on_the_stack_names_a_cell_only_while_wasm_runs() {
        let handle = AGGREGATE_FIRST + 5;
        let cage = 1usize << 40;
        let address = (cage + 5 * crate::heap::cage::GRANULE) as u64;
        let tagged = (TAG_AGGREGATE >> 32 << 32) | u64::from(handle);
        assert_eq!(stack_cell_of(tagged, cage, true), Some(handle));
        assert_eq!(stack_cell_of(u64::from(handle), cage, true), Some(handle));
        assert_eq!(stack_cell_of(address, cage, true), Some(5));
        // A tagged reference is one wherever it lies, a bare word only where wasm put it.
        assert_eq!(stack_cell_of(tagged, cage, false), Some(handle));
        assert_eq!(stack_cell_of(u64::from(handle), cage, false), None);
        assert_eq!(stack_cell_of(address, cage, false), None);
    }
}

#[cfg(test)]
mod heap_budget_tests {
    #[test]
    #[cfg_attr(miri, ignore = "the system is asked, which Miri does not do")]
    fn the_default_budget_is_a_quarter_of_the_machine_within_its_bounds() {
        const GB: u64 = 1 << 30;
        let least = super::LEAST_HEAP_BUDGET;
        assert_eq!(super::heap_budget_for(None), least, "unknown");
        assert_eq!(
            super::heap_budget_for(Some(4 * GB)),
            least,
            "a small machine"
        );
        assert_eq!(super::heap_budget_for(Some(12 * GB)), 3 * GB as usize);
        assert_eq!(super::heap_budget_for(Some(16 * GB)), 4 * GB as usize);
        assert_eq!(
            super::heap_budget_for(Some(64 * GB)),
            crate::host::HEAP_CEILING,
            "a large machine"
        );
        let expected = super::heap_budget_for(crate::os::memory::physical());
        assert_eq!(super::default_heap_budget(), expected);
        assert_eq!(
            crate::Engine::new().memory_budget(),
            expected,
            "an engine starts with it"
        );
    }
}

#[cfg(test)]
mod root_replacement_tests {
    use super::Engine;
    use crate::heap::object::ObjectId;
    use crate::value::Value;

    #[test]
    fn replace_root_retains_later_slots_and_releases_the_old_value() {
        let mut engine = Engine::new();
        let old = engine.new_object(ObjectId::NONE);
        let guard = engine.root_object(old);
        let replacement = engine.new_object(ObjectId::NONE);
        let later = engine.new_object(ObjectId::NONE);
        engine.root_object(later);
        let count = engine.roots.len();
        engine.replace_root(guard, Value::object(replacement.raw()));
        assert_eq!(engine.roots.len(), count);
        assert_eq!(
            engine.roots[guard.depth - 1],
            Value::object(replacement.raw())
        );
        assert_eq!(engine.roots[guard.depth], Value::object(later.raw()));
        engine.collect_major();
        assert!(engine.objects.try_get(old).is_none());
        assert!(engine.objects.try_get(replacement).is_some());
        assert!(engine.objects.try_get(later).is_some());
        engine.unroot(guard);
        engine.collect_major();
        assert!(engine.objects.try_get(replacement).is_none());
        assert!(engine.objects.try_get(later).is_none());
    }
}

#[cfg(test)]
mod scope_marking_tests {
    use super::Engine;

    #[test]
    fn a_scope_reached_only_as_another_scopes_parent_lives_through_a_major() {
        let mut engine = Engine::new();
        // `outer`'s scope is reached only as the parent of `mid`'s, which `inner` closes over.
        engine
            .eval(
                "var inner = (function outer() {
                     let held = { v: 40 };
                     return (function mid() { let y = 2; return function inner() { return held.v + y; }; })();
                 })();",
            )
            .expect("it runs");
        engine.collect_major();
        // Scopes made anew take the cells a lost one left.
        engine
            .eval(
                "var made = []; for (let i = 0; i < 5000; i++) { made.push((function () { let held = { v: i }; return () => held; })()); }",
            )
            .expect("it runs");
        engine.collect_major();
        assert_eq!(
            engine.eval_to_string("inner()").expect("it runs").trim(),
            "42"
        );
    }
}

#[cfg(test)]
mod code_marking_tests {
    use super::{Constant, Engine, Item, ObjectData, ObjectId, Tracer};

    #[test]
    fn a_minor_passes_over_the_marked_texts_a_young_body_names() {
        let mut engine = Engine::new();
        // Its premise is that nothing collects between the second program and the walk.
        if engine.stressing_gc()
            || crate::switches::incremental_stress() != 0
            || crate::switches::concurrent_stress()
        {
            return;
        }
        engine
            .eval("var held = ['an old name', 'another old name'];")
            .expect("it runs");
        engine.collect_major();
        engine
            .eval(
                "function young(x) { return x ? 'an old name' : x === 0 ? 'another old name' : 'a new name'; }
                 young(1);",
            )
            .expect("it runs");
        let function = engine.eval("young").expect("the function");
        let ObjectData::Function { code, .. } = *engine
            .objects
            .get(ObjectId::from_raw(function.as_handle()))
            .data()
        else {
            panic!("young is a function");
        };
        let texts: Vec<_> = engine
            .codes
            .get(code)
            .constants
            .iter()
            .filter_map(|constant| match constant {
                Constant::String(id) => Some(*id),
                _ => None,
            })
            .collect();
        let marked = |id| engine.strings.is_marked(id);
        assert_eq!(
            texts.iter().filter(|&&id| marked(id)).count(),
            2,
            "two of its texts are old"
        );
        let mut tracer = Tracer::of_a_minor();
        engine.mark_code(code, &mut tracer);
        let pushed: Vec<_> = tracer
            .work
            .iter()
            .filter_map(|item| match item {
                Item::String(id) => Some(*id),
                _ => None,
            })
            .collect();
        assert!(
            pushed.iter().all(|&id| !marked(id)),
            "the old texts are passed over"
        );
        assert!(
            texts.iter().any(|id| !marked(*id) && pushed.contains(id)),
            "the new one is walked"
        );
    }
}

#[cfg(test)]
mod weak_tests {
    use super::Engine;

    #[test]
    fn names_a_marked_dictionary_takes_during_a_cycle_live_through_its_finish() {
        let mut engine = Engine::new();
        // Its premise is a cycle of its own, which the stress switches replace.
        if crate::switches::incremental_stress() != 0
            || crate::switches::concurrent_stress()
            || engine.gc_stress != 0
        {
            return;
        }
        engine
            .eval("var d = {}; for (var i = 0; i < 1100; i++) d['p' + i] = i; delete d.p0; 0")
            .expect("the dictionary");
        engine.collect_major();
        // A cycle marked through on this thread, the dictionary's layout reached by then.
        engine.begin_cycle();
        while engine
            .incremental
            .cycle
            .as_ref()
            .is_some_and(|cycle| !cycle.done)
        {
            engine.stress_slice();
        }
        assert!(engine.cycling(), "the cycle ended early");
        // Names made since, one kept in the table, one added and deleted again.
        engine
            .eval(
                "var kept = 'kept' + (Math.random() * 1e9 | 0), gone = 'gone' + (Math.random() * 1e9 | 0); \
                 d[kept] = 1; d[gone] = 2; delete d[gone]; kept = gone = null; 0",
            )
            .expect("the edits");
        let d = engine.eval("d").expect("the object");
        let shape = engine
            .objects
            .get(crate::heap::object::ObjectId::from_raw(d.as_handle()))
            .shape;
        let crate::heap::object::PropertyKey::Name(last) = engine.shapes.get(shape).key else {
            panic!("the last added is a name");
        };
        let names: Vec<_> = engine.shapes.own_keys(shape).collect();
        // The finish, then a whole major that walks the layout and its table.
        engine.collect();
        assert!(!engine.cycling(), "the cycle is finished");
        assert!(
            engine.strings.is_live(last),
            "the name last added died at the finish"
        );
        for key in names {
            if let crate::heap::object::PropertyKey::Name(name) = key {
                assert!(
                    engine.strings.is_live(name),
                    "a name in the table died at the finish"
                );
            }
        }
        engine.collect_major();
        assert_eq!(
            engine
                .eval_to_string("Object.keys(d).filter(k => k.startsWith('kept')).length + Object.keys(d).length")
                .expect("asked"),
            "1101"
        );
    }

    #[test]
    fn a_dictionarys_last_added_name_lives_through_a_minor_after_its_delete() {
        let mut engine = Engine::new();
        // Its premise is a minor of its own, which the stress switches replace.
        if crate::switches::incremental_stress() != 0
            || crate::switches::concurrent_stress()
            || engine.gc_stress != 0
        {
            return;
        }
        // An object used as a dictionary, made old.
        engine
            .eval("var d = {}; for (var i = 0; i < 1100; i++) d['p' + i] = i; delete d.p0; 0")
            .expect("the dictionary");
        engine.collect_major();
        // A name made since, added and deleted again. The layout still names it as the property
        // it last added, though its table holds it no more.
        engine
            .eval("var made = 'fresh' + (Math.random() * 1e9 | 0); d[made] = 1; delete d[made]; made = null; 0")
            .expect("the edit");
        let d = engine.eval("d").expect("the object");
        let shape = engine
            .objects
            .get(crate::heap::object::ObjectId::from_raw(d.as_handle()))
            .shape;
        assert!(engine.shapes.is_dictionary(shape), "not a dictionary");
        let crate::heap::object::PropertyKey::Name(name) = engine.shapes.get(shape).key else {
            panic!("the last added is a name");
        };
        assert!(!engine.strings.is_old(name), "the name is young");
        engine.collect();
        assert!(
            engine.strings.is_live(name),
            "a name the layout names died in a minor"
        );
        // And a major that walks the layout reads it.
        engine.collect_major();
        assert_eq!(
            engine
                .eval_to_string("Object.keys(d).length")
                .expect("asked"),
            "1099"
        );
    }

    #[test]
    fn a_minor_reads_only_the_root_entries_made_since_the_last_collection() {
        let mut engine = Engine::new();
        // Its premise is where collections fall, which the stress switches move.
        if crate::switches::incremental_stress() != 0
            || crate::switches::concurrent_stress()
            || engine.gc_stress != 0
        {
            return;
        }
        let global = engine.realm.global;
        engine.method(global, "gc", 0, |engine, _, _| {
            engine.collect();
            Ok(crate::value::Value::UNDEFINED)
        });
        // How many entries of each list a minor would read, and whether every rejected promise and
        // every registered symbol and its key still lives, asked inside the turn, as its
        // checkpoint empties the lists.
        engine.method(global, "fresh", 0, |engine, _, _| {
            let promises = engine.pending_rejections.traced(false).map(|pending| {
                engine.handle_exists(crate::value::Value::object(pending.promise.raw()))
            });
            let registered = engine.symbol_registry.iter().all(|(&key, &symbol)| {
                engine.strings.is_live(key)
                    && engine.handle_exists(crate::value::Value::symbol(symbol.raw()))
            });
            let live = promises.collect::<Vec<_>>().iter().all(|&live| live) && registered;
            let text = format!(
                "{} {} {} {} {live}",
                engine.pending_rejections.traced(true).count(),
                engine.kept_fresh.traced(true).count(),
                engine.registered_fresh.traced(true).count(),
                engine.fresh_jobs()
            );
            Ok(engine.string_value(&text))
        });
        // The reasons as the checkpoint reports them, after the minors.
        let reported = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mine = std::rc::Rc::clone(&reported);
        engine.set_on_rejection(Box::new(move |engine, rejection| {
            if let crate::host::Rejection::Unhandled { reason, .. } = rejection {
                let text = engine.to_rust_string(reason).unwrap_or_default();
                mine.borrow_mut().push(text);
            }
        }));
        engine.collect_major();
        // Rejections nobody handles yet, `WeakRef` targets kept for the job, registered symbols
        // and queued reactions, each naming young cells, then minors that read none of them again.
        let script = "const refs = []; globalThis.results = []; \
             for (let i = 0; i < 50; i++) { \
               Promise.resolve({ n: i }).then((v) => results.push(v.n)); \
               Promise.reject('reason ' + i); \
               refs.push(new WeakRef({ n: i })); \
               Symbol.for('registered ' + i); \
             } \
             const before = fresh(); gc(); const after = fresh(); \
             for (let k = 0; k < 3; k++) { for (let i = 0; i < 2000; i++) [i, { i }]; gc(); } \
             const alive = refs.every((r, i) => r.deref().n === i) \
               && Symbol.keyFor(Symbol.for('registered 7')) === 'registered 7'; \
             before + '|' + after + '|' + fresh() + '|' + alive";
        assert_eq!(
            engine.eval_to_string(script).expect("ran"),
            "'50 50 50 50 true|0 0 0 0 true|0 0 0 0 true|true'"
        );
        // The reactions ran at the checkpoint, after the minors, with what they were queued with.
        assert_eq!(
            engine
                .eval_to_string("results.length + ' ' + results.every((n, i) => n === i)")
                .expect("asked"),
            "'50 true'"
        );
        let expected: Vec<String> = (0..50).map(|i| format!("reason {i}")).collect();
        assert_eq!(*reported.borrow(), expected);
    }

    #[test]
    fn a_young_literals_pattern_lives_through_a_minor_and_its_entry_with_its_strings() {
        let mut engine = Engine::new();
        // Its premise is where collections fall, which `ROCKJUMPER_GC_STRESS` puts at every
        // allocation and the other stress switches make steps of a cycle.
        if crate::switches::incremental_stress() != 0
            || crate::switches::concurrent_stress()
            || engine.gc_stress != 0
        {
            return;
        }
        let all_live = |engine: &Engine| {
            engine.regexp_literals.keys().all(|&(pattern, letters)| {
                engine.strings.is_live(pattern) && engine.strings.is_live(letters)
            })
        };
        engine.collect_major();
        // Literals each of a program of its own, with a named group, made since the last collection.
        engine
            .eval(
                "var found = []; for (var i = 0; i < 40; i++) { \
                 var f = (0, eval)('(function (s) { return /(?<g' + i + '>y' + i + ')/.exec(s); })'); \
                 f('x'); found.push(f); }",
            )
            .expect("made");
        assert_ne!(engine.young_literals, []);
        engine.collect();
        assert_eq!(engine.young_literals, [], "old after a collection");
        assert!(all_live(&engine), "no entry over a dead string");
        let asked = "found.map(function (f, i) { return f('xy' + i).groups['g' + i]; }).join()";
        let expected: Vec<String> = (0..40).map(|i| format!("y{i}")).collect();
        assert_eq!(
            engine.eval_to_string(asked).expect("asked"),
            format!("'{}'", expected.join(","))
        );
        engine.collect_major();
        assert!(all_live(&engine));
        assert_eq!(
            engine.eval_to_string(asked).expect("asked"),
            format!("'{}'", expected.join(","))
        );
    }

    /// `tests/data/wasm-wrappers.wat`.
    const WRAPPERS: &[u8] = include_bytes!("../../tests/data/wasm-wrappers.wasm");

    #[test]
    fn a_wasm_wrapper_lives_while_its_struct_does_and_goes_with_it_young_or_old() {
        let mut engine = Engine::new();
        // Its premise is where collections fall, which `ROCKJUMPER_GC_STRESS` puts at every
        // allocation.
        if engine.gc_stress != 0 {
            return;
        }
        let buffer = engine.new_array_buffer(WRAPPERS.to_vec());
        let global = engine.global_object();
        let key = engine.key("WRAPPERS");
        engine
            .define_own_property(
                global,
                key,
                crate::ops::Property::data(buffer, crate::heap::shape::Attributes::DEFAULT),
            )
            .expect("the bytes");
        let wrappers = |engine: &Engine| {
            engine
                .wasm
                .as_deref()
                .map_or(0, |store| store.wrappers.len())
        };
        // Held by the program, held by the module alone with its wrapper a weak key, and dropped.
        let made = "var m = new WebAssembly.Instance(new WebAssembly.Module(WRAPPERS)).exports; \
                    var kept = []; for (var i = 0; i < 100; i++) kept.push(m.point(i)); \
                    var map = new WeakMap(); m.hold(m.point(7)); map.set(m.held(), 'kept'); \
                    for (var i = 0; i < 1000; i++) m.point(i); 'made'";
        assert_eq!(engine.eval_to_string(made).expect("made"), "'made'");
        let asked = "map.get(m.held()) + ' ' + m.x(kept[99]) + ' ' + (m.held() === m.held())";
        engine.collect();
        assert_eq!(wrappers(&engine), 101, "the young that died are out");
        assert!(
            engine
                .wasm
                .as_deref()
                .is_some_and(|store| store.young_wrappers.is_empty()),
            "every wrapper is old after a collection"
        );
        assert_eq!(
            engine.eval_to_string(asked).expect("asked"),
            "'kept 99 true'"
        );
        // Young again on top of the old, and some of them dropped.
        engine
            .eval_to_string("for (var i = 0; i < 50; i++) kept.push(m.point(i)); for (var i = 0; i < 500; i++) m.point(i)")
            .expect("more");
        engine.collect();
        assert_eq!(wrappers(&engine), 151);
        engine.collect_major();
        assert_eq!(
            engine.eval_to_string(asked).expect("asked"),
            "'kept 99 true'"
        );
        engine.eval_to_string("kept = null").expect("dropped");
        engine.collect_major();
        assert_eq!(wrappers(&engine), 1, "the old that died are out");
        assert_eq!(
            engine.eval_to_string("map.get(m.held())").expect("asked"),
            "'kept'"
        );
    }

    #[test]
    fn what_a_weak_collection_held_by_a_dead_key_is_taken_out_and_the_rest_kept() {
        let mut engine = Engine::new();
        engine
            .eval_to_string(
                "var kept = [], map = new WeakMap(), set = new WeakSet(); \
                 for (let i = 0; i < 1000; i++) { \
                 const key = {}; if (i % 2) kept.push(key); map.set(key, { i }); set.add(key); } \
                 var first = {}, second = {}; map.set(first, second); map.set(second, { chained: 1 }); \
                 kept.push(first);",
            )
            .expect("the source runs");
        engine.collect_major();
        let size = |engine: &mut Engine, name: &str| {
            let value = engine.eval(name).expect("the collection");
            engine.table_size(crate::heap::object::ObjectId::from_raw(value.as_handle()))
        };
        // Half the keys died, their entries with them. The chain lives through its first key.
        assert_eq!(size(&mut engine, "map"), 502);
        assert_eq!(size(&mut engine, "set"), 500);
        assert_eq!(
            engine
                .eval_to_string(
                    "kept.slice(0, 500).every((key, i) => map.get(key).i === 2 * i + 1 && set.has(key)) \
                     && map.get(map.get(first)).chained === 1",
                )
                .expect("the source runs"),
            "true",
        );
    }

    #[test]
    fn a_weak_maps_entries_settle_without_a_round_each() {
        let mut engine = Engine::new();
        engine
            .eval_to_string(
                "var keys = [], map = new WeakMap(); \
                 for (let i = 0; i < 1000; i++) { \
                 const key = {}; keys.push(key); map.set(key, { i }); }",
            )
            .expect("the source runs");
        let before = engine.reached_rounds;
        engine.collect_major();
        let rounds = engine.reached_rounds - before;
        assert!(rounds < 100, "{rounds} rounds for 1000 entries");
        assert_eq!(
            engine
                .eval_to_string("keys.every((key, i) => map.get(key).i === i)")
                .expect("the source runs"),
            "true",
            "every value kept"
        );
    }

    #[test]
    fn the_values_a_pass_reaches_are_one_walk() {
        let mut engine = Engine::new();
        // Each value leads on to more, as a cache of parse trees does.
        engine
            .eval_to_string(
                "var keys = [], map = new WeakMap(); \
                 for (let i = 0; i < 1000; i++) { \
                 const key = {}; keys.push(key); map.set(key, { i, more: [{ i }, { i }] }); }",
            )
            .expect("the source runs");
        let before = engine.weak_walks;
        engine.collect_major();
        let walks = engine.weak_walks - before;
        assert!(walks < 10, "{walks} walks for 1000 values");
        assert_eq!(
            engine
                .eval_to_string("keys.every((key, i) => map.get(key).more[1].i === i)")
                .expect("the source runs"),
            "true",
            "every value kept"
        );
    }
}

#[cfg(test)]
mod marked_memory_tests {
    use super::Engine;

    #[test]
    fn the_shared_table_notes_what_a_minor_collection_may_free() {
        let mut engine = Engine::new();
        // `ROCKJUMPER_GC_STRESS_INCREMENTAL` makes each due collection a slice of a cycle of its own.
        if crate::switches::incremental_stress() != 0 {
            return;
        }
        let shape = engine.root_shape(
            crate::heap::object::ObjectId::NONE,
            rockjumper_jit::layout::Capacity::full(0),
        );
        let old = engine.strings.from_latin1(b"an old name");
        let held = engine.root(crate::value::Value::string(old.raw()));
        engine.collect_major();
        engine.remember_absent(shape, crate::heap::object::PropertyKey::Name(old));
        assert!(
            engine.known_young.is_empty(),
            "an old name dies only at a major collection"
        );
        let young = engine.strings.from_latin1(b"a name made at run time");
        engine.remember_absent(shape, crate::heap::object::PropertyKey::Name(young));
        assert_eq!(
            *engine.known_young,
            [Engine::probe(shape, crate::heap::object::PropertyKey::Name(young)) as u32]
        );
        engine.collect();
        assert!(engine.known_young.is_empty());
        engine.unroot(held);
    }

    #[test]
    fn a_major_weighs_what_a_walk_would() {
        let mut engine = Engine::new();
        engine
            .eval(
                "var kept = []; for (var i = 0; i < 2000; i++) { var m = new Map(); m.set(i, [i, i + 1, i + 2]); \
                 kept.push({ a: i, list: new Array(64).fill(i), m, f: (function (x) { return function () { return x + i; }; })(i) }); }",
            )
            .expect("the heap");
        engine.collect_major();
        let (marked, walked) = (engine.walked_memory, engine.memory());
        assert!(
            marked.abs_diff(walked) * 100 <= walked,
            "marked {marked} against walked {walked}"
        );
    }
}

#[cfg(test)]
mod own_table_tests {
    use super::Engine;
    use crate::host::memory::GcKind;

    #[test]
    fn objects_grown_past_a_shared_layout_in_a_loop_bring_a_major_for_their_tables() {
        // Each object's table dies with it but only a major frees it, and a dictionary's growing in
        // place made no layout to count, so a loop making such objects grew without one. A
        // definition adds by one way, a store into an object made a dictionary early by another.
        for (early, add) in [
            ("", "o[name] = n"),
            (
                "",
                "Object.defineProperty(o, name, { value: n, writable: true, configurable: true })",
            ),
            (
                "for (let i = 0; i < 10; i++) o['x' + i] = i; for (let i = 0; i < 9; i++) delete o['x' + i];",
                "o[name] = n",
            ),
        ] {
            let mut engine = Engine::new();
            if engine.stressing_gc()
                || crate::switches::incremental_stress() != 0
                || crate::switches::concurrent_stress()
            {
                return;
            }
            engine.record_gcs(true);
            engine
                .eval(&format!(
                    "const names = Array.from({{ length: 20000 }}, (_, i) => 'p' + i);
                     for (let n = 0; n < 450; n++) {{
                       const o = {{}}; {early} for (const name of names) {add};
                     }}
                     0"
                ))
                .expect("it runs");
            let majors: Vec<_> = engine
                .take_gc_records()
                .into_iter()
                .filter(|record| record.kind == GcKind::Major)
                .map(|record| record.reason)
                .collect();
            // And few, the tables counted from each major on rather than from the start.
            let for_tables = majors
                .iter()
                .filter(|&&why| why == "the layouts dictionaries made")
                .count();
            assert!(
                (1..=8).contains(&for_tables),
                "{add}: {for_tables} majors for the tables, {majors:?}"
            );
        }
    }
}

#[cfg(test)]
mod slack_tests {
    use super::Engine;
    use crate::heap::object::ObjectId;

    /// The capacity of the records of `name`'s elements, which the program keeps in an array.
    fn capacities(engine: &mut Engine, name: &str) -> Vec<u8> {
        let array = engine.eval(name).expect("the instances");
        let array = ObjectId::from_raw(array.as_handle());
        let values = engine
            .objects
            .get(array)
            .elements
            .dense_values()
            .expect("a dense array")
            .to_vec();
        values
            .iter()
            .map(|value| {
                engine
                    .objects
                    .get(ObjectId::from_raw(value.as_handle()))
                    .capacity()
                    .slots()
            })
            .collect()
    }

    #[test]
    fn a_constructors_instances_settle_at_what_they_use() {
        let mut engine = Engine::new();
        engine
            .eval("function P(x, y) { this.x = x; this.y = y; } var made = []; for (var i = 0; i < 20; i++) made.push(new P(i, i));")
            .expect("the constructions");
        assert!(
            capacities(&mut engine, "made")
                .iter()
                .all(|&capacity| capacity == 2),
            "{:?}",
            capacities(&mut engine, "made")
        );
        assert_eq!(
            engine.eval_to_string("made[3].x + made[19].y").unwrap(),
            "22"
        );
        engine.collect_major();
        assert_eq!(
            engine
                .eval_to_string("made.map(p => p.x + p.y).reduce((a, b) => a + b)")
                .unwrap(),
            "380"
        );
    }

    #[test]
    fn a_class_counts_its_fields_and_a_later_property_spills() {
        let mut engine = Engine::new();
        engine
            .eval("class C { a = 1; b = 2; c = 3; constructor() { this.d = 4; } } var made = []; for (var i = 0; i < 12; i++) made.push(new C()); made[11].e = 5;")
            .expect("the constructions");
        assert!(
            capacities(&mut engine, "made")
                .iter()
                .all(|&capacity| capacity == 4),
            "{:?}",
            capacities(&mut engine, "made")
        );
        assert_eq!(
            engine
                .eval_to_string("made[11].a + made[11].d + made[11].e + made[0].c")
                .unwrap(),
            "13"
        );
    }

    #[test]
    fn a_recursive_constructor_waits_for_a_finished_instance() {
        let mut engine = Engine::new();
        engine
            .eval("function N(d) { this.left = d ? new N(d - 1) : null; this.right = d ? new N(d - 1) : null; this.depth = d; } var made = [new N(4), new N(3)];")
            .expect("the constructions");
        assert!(
            capacities(&mut engine, "made")
                .iter()
                .all(|&capacity| capacity == 3),
            "{:?}",
            capacities(&mut engine, "made")
        );
        assert_eq!(
            engine
                .eval_to_string("made[0].left.right.left.depth")
                .unwrap(),
            "1"
        );
    }
}

#[cfg(test)]
mod old_set_tests {
    use super::{Engine, OldSetPacer};
    use crate::host::Config;
    use std::time::Duration;

    use crate::os::time::Instant;

    const MB: usize = 1 << 20;

    fn pacer(left: usize, ago: Duration) -> OldSetPacer {
        OldSetPacer {
            left,
            ended: Instant::now()
                .checked_sub(ago)
                .expect("the clock started before the pause"),
            nanos_per_byte: 0.2,
            asked: 0,
            kept: 0.0,
            kept_before: 0.0,
            died: 0.0,
            skipped: 0,
            confirmed: 0,
        }
    }

    /// The majors a program's collections were, by why, where they can say it.
    ///
    /// None under the stress switches or without `--flush-young`, which decide the collections.
    /// The rules that read the clock are off, the cost of a major, the pause of a minor and the
    /// room its fixed costs ask for, so that sizes and shares alone decide, on any machine.
    fn majors_of(source: &str) -> Option<Vec<&'static str>> {
        let mut engine = Engine::with_config(Config {
            old_factor: 0.0,
            young_pause: Duration::ZERO,
            young_fixed: 0.0,
            ..Config::default()
        });
        if crate::switches::incremental_stress() != 0
            || crate::switches::concurrent_stress()
            || engine.gc_stress != 0
            || !engine.flushes()
        {
            return None;
        }
        engine.record_gcs(true);
        engine.eval(source).expect("the program runs");
        Some(
            engine
                .take_gc_records()
                .into_iter()
                .filter(|record| record.kind == crate::host::memory::GcKind::Major)
                .map(|record| record.reason)
                .collect(),
        )
    }

    #[test]
    fn an_old_set_that_minors_keep_reaching_its_most_is_a_cycle() {
        // Nearly all survives, as a program building what it keeps, past the floor of the most.
        let Some(majors) = majors_of(
            "var kept = []; for (var i = 0; i < 56000; i++) kept.push(new Array(512).fill(i + 0.5)); kept.length",
        ) else {
            return;
        };
        assert!(
            !majors.contains(&"the old set past its most"),
            "a major in one pause where minors kept all, {majors:?}"
        );
        assert!(
            majors.contains(&"a cycle's marking done"),
            "no cycle, {majors:?}"
        );
    }

    #[test]
    fn a_minor_near_the_most_flushes_only_where_minors_keep_most() {
        let mut engine = Engine::with_config(Config {
            old_factor: 0.0,
            young_pause: Duration::ZERO,
            young_fixed: 0.0,
            ..Config::default()
        });
        if crate::switches::incremental_stress() != 0
            || crate::switches::concurrent_stress()
            || engine.gc_stress != 0
            || !engine.flushes()
        {
            return;
        }
        // An old set of 48 MB, past where flushes begin, and a room that takes it past the most at
        // either share, as a minor just run would leave them.
        engine
            .eval("var kept = []; for (var i = 0; i < 12000; i++) kept.push(new Array(512).fill(i + 0.5)); 0")
            .expect("the old set");
        engine.collect_major();
        assert!(
            engine.old_bytes() >= super::FLUSH_FROM,
            "{} bytes",
            engine.old_bytes()
        );
        let unit = super::ALLOCATION_GRANULES as usize * crate::heap::cage::GRANULE;
        engine.was_major = false;
        engine.pacer.left = super::FLUSH_FROM;
        engine.gc_threshold = 256 * MB / unit;
        // Where they free half, a flush would make that half old, and the minor runs.
        for (kept, near) in [(0.5, false), (0.9, true)] {
            engine.pacer.kept = kept;
            engine.pacer.kept_before = kept;
            assert_eq!(engine.nears_most(), near, "minors keeping {kept}");
        }
    }

    #[test]
    fn under_collection_stress_a_cycle_sweeps_at_once_and_its_blocks_are_reused() {
        let mut engine = Engine::new();
        engine
            .eval("var kept = []; function more() { kept.push({}); }")
            .expect("the list");
        engine.stress_gc(1);
        let before = engine.objects.block_report()[0];
        for _ in 0..200 {
            engine.begin_concurrent_cycle(true);
            engine.eval("more()").expect("one more");
        }
        let grown = engine.objects.block_report()[0] - before;
        // A sweep left for later held every object made meanwhile to a free block of its own.
        assert!(
            grown < 32 * crate::heap::cage::BLOCK,
            "200 small objects took {} blocks",
            grown / crate::heap::cage::BLOCK
        );
    }

    #[test]
    fn an_object_used_as_a_dictionary_keeps_its_order_and_its_keys_through_majors() {
        // Past the shared bound its table is its own, holding the order and the keys, and a
        // deleted property's slot goes to the next one added.
        let mut engine = Engine::new();
        let before = engine
            .eval_to_string(
                "var o = {}; for (var i = 0; i < 1500; i++) o['k' + i] = i;\n\
                 for (var i = 0; i < 1500; i += 2) delete o['k' + i];\n\
                 for (var i = 0; i < 300; i++) o['n' + i] = i;\n\
                 function sign() { var keys = Object.keys(o), sum = 0; for (var i = 0; i < keys.length; i++) for (var j = 0; j < keys[i].length; j++) sum = (sum * 31 + keys[i].charCodeAt(j)) % 1000003; return sum; }\n\
                 var signed = sign();\n\
                 var keys = Object.keys(o);\n\
                 [keys.slice(0, 3), keys.slice(-2), keys.length, o.k1, o.n299].join('|')",
            )
            .expect("the source runs");
        assert_eq!(
            before.trim_matches(['"', '\'']),
            "k1,k3,k5|n298,n299|1050|1|299"
        );
        // Only the table holds the keys now, a number stands for them.
        engine
            .eval_to_string("keys = null; 0")
            .expect("the source runs");
        engine.collect_major();
        engine.collect_major();
        // Strings made after the collections take whatever a freed key left.
        let after = engine
            .eval_to_string(
                "var made = []; for (var i = 0; i < 100000; i++) made.push('z' + i + 'z');\n\
                 sign() === signed && o.k1499 === 1499 && o.n0 === 0 && o.n299 === 299",
            )
            .expect("the source runs");
        assert_eq!(after, "true");
    }

    #[test]
    fn a_symbol_nothing_holds_keeps_its_description_through_a_minor() {
        let mut engine = Engine::new();
        // `ROCKJUMPER_GC_STRESS_INCREMENTAL` makes each due collection a slice of a cycle of its own.
        if crate::switches::incremental_stress() != 0 {
            return;
        }
        engine.collect_major();
        let description = engine
            .strings
            .from_latin1(b"a description made at run time");
        let symbol = engine.new_symbol(Some(description));
        engine.collect();
        // A major may free both, a minor keeps the symbol, which a stale word may name later.
        if engine.symbols.try_get(symbol).is_some() {
            assert!(
                engine.strings.is_live(description),
                "a symbol a minor kept names a string it freed"
            );
        }
    }

    #[test]
    fn buffers_that_die_young_are_freed_by_minors() {
        static MOST: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let mut engine = Engine::new();
        // Its premise is the collections the stress switches replace.
        if crate::switches::incremental_stress() != 0
            || crate::switches::concurrent_stress()
            || engine.gc_stress != 0
        {
            return;
        }
        engine.define_host_function("held", 0, |engine, _, _| {
            MOST.fetch_max(
                engine.live_buffer_bytes(),
                std::sync::atomic::Ordering::Relaxed,
            );
            Ok(crate::Value::UNDEFINED)
        });
        engine
            .eval_to_string(
                "for (let r = 0; r < 200; r++) { const t = new Float64Array(250000); t[0] = r; held(); }",
            )
            .expect("the source runs");
        let most = MOST.load(std::sync::atomic::Ordering::Relaxed);
        // A major would come at the soft limit alone.
        assert!(
            most < super::BUFFER_SOFT_LIMIT / 2,
            "{} MB of buffers held",
            most >> 20
        );
    }

    #[test]
    fn a_buffer_as_large_as_the_young_step_brings_no_collection() {
        let mut engine = Engine::new();
        // Its premise is the collections the stress switches replace.
        if crate::switches::incremental_stress() != 0
            || crate::switches::concurrent_stress()
            || engine.gc_stress != 0
        {
            return;
        }
        engine.define_host_function("held", 0, |engine, _, _| {
            Ok(crate::Value::number(engine.live_buffer_bytes() as f64))
        });
        // The small arrays die first, so a collection the large buffer brought would free them,
        // and the large one would then seem to add less than its size, as node's memory test finds.
        let answer = engine
            .eval_to_string(&format!(
                "for (let i = 0; i < 100; i++) new Uint8Array(64);\n\
                 const before = held(); const big = new ArrayBuffer({size});\n\
                 held() - before >= {size}",
                size = super::BUFFER_YOUNG_STEP + (2 << 20),
            ))
            .expect("the source runs");
        assert_eq!(answer, "true");
    }

    #[test]
    fn the_layouts_a_dictionary_churns_through_bring_a_major() {
        // Each write and delete of a prototype used as a dictionary makes a layout, which only a
        // major frees, as a prototype never becomes one. Nothing else here allocates.
        let mut engine = Engine::new();
        let answer = engine
            .eval_to_string(
                "var o = {}; for (var i = 0; i < 64; i++) o['k' + i] = i;\n\
                 var child = Object.create(o);\n\
                 var keys = []; for (var i = 0; i < 100; i++) keys.push('t' + i);\n\
                 for (var r = 0; r < 1500000; r++) { var k = keys[r % 100]; o[k] = r; delete o[k]; }\n\
                 Object.keys(o).length",
            )
            .expect("the source runs");
        assert_eq!(answer, "64");
        assert!(
            engine.majors > 0
                && engine.shapes.len() * super::Shapes::LAYOUT_BYTES
                    <= engine.pacer.most(&engine.config),
            "{} layouts after {} majors",
            engine.shapes.len(),
            engine.majors
        );
    }

    #[test]
    fn a_plain_object_churned_as_a_dictionary_makes_no_layout_an_edit() {
        // After its eighth lost property its table is edited in place, no major needed.
        let mut engine = Engine::new();
        let before = engine.shapes.len();
        let answer = engine
            .eval_to_string(
                "var o = {}; for (var i = 0; i < 64; i++) o['k' + i] = i;\n\
                 var keys = []; for (var i = 0; i < 100; i++) keys.push('t' + i);\n\
                 for (var r = 0; r < 1500000; r++) { var k = keys[r % 100]; o[k] = r; delete o[k]; }\n\
                 Object.keys(o).length",
            )
            .expect("the source runs");
        assert_eq!(answer, "64");
        assert!(
            engine.shapes.len() < before + 10_000,
            "{} layouts made by 3000000 edits",
            engine.shapes.len() - before
        );
    }

    #[test]
    fn an_old_set_asks_for_a_major_when_it_has_grown_enough() {
        let long_ago = Duration::from_secs(3600);
        let pacer = pacer(100 * MB, long_ago);
        assert!(
            !pacer.wants_major(150 * MB, &Config::default()),
            "less than twice what the last major left"
        );
        assert!(!pacer.wants_major(199 * MB, &Config::default()));
        assert!(
            !pacer.wants_major(227 * MB, &Config::default()),
            "twice, but not the headroom more"
        );
        assert!(pacer.wants_major(229 * MB, &Config::default()));
        // A heap too small to matter, twice nothing is nothing, and it grows to what an old set
        // always may.
        let small = self::pacer(4 * MB, long_ago);
        assert!(!small.wants_major(9 * MB, &Config::default()));
        assert!(!small.wants_major(127 * MB, &Config::default()));
        assert!(small.wants_major(128 * MB, &Config::default()));
    }

    #[test]
    fn an_old_set_does_not_ask_for_a_major_it_cannot_afford() {
        // 240 MB at 0.2 ns a byte is 50 ms, which four percent of a second and a third pays for.
        assert!(
            !pacer(100 * MB, Duration::from_millis(100)).wants_major(240 * MB, &Config::default()),
            "the last one ended a tenth of a second ago"
        );
        assert!(
            !pacer(100 * MB, Duration::from_millis(1200)).wants_major(240 * MB, &Config::default())
        );
        assert!(
            pacer(100 * MB, Duration::from_millis(1300)).wants_major(240 * MB, &Config::default())
        );
    }

    #[test]
    fn an_old_set_asks_by_the_engines_configuration() {
        let long_ago = Duration::from_secs(3600);
        let off = Config {
            old_factor: 0.0,
            old_most: 0.0,
            ..Config::default()
        };
        assert!(
            !pacer(100 * MB, long_ago).wants_major(1000 * MB, &off),
            "a factor of nought asked"
        );
        let roomy = Config {
            old_headroom: 64 * MB,
            ..Config::default()
        };
        assert!(
            !pacer(4 * MB, long_ago).wants_major(40 * MB, &roomy),
            "less than its headroom more"
        );
        assert!(pacer(4 * MB, long_ago).wants_major(70 * MB, &roomy));
        let sparing = Config {
            old_overhead: 0.000_001,
            ..Config::default()
        };
        assert!(
            !pacer(100 * MB, Duration::from_millis(1300)).wants_major(240 * MB, &sparing),
            "a share it could not afford"
        );
    }

    #[test]
    fn an_old_set_has_grown_by_little_within_its_bound_and_from_its_floor() {
        let large = pacer(100 * MB, Duration::ZERO);
        assert!(
            large.grown_little(100 * MB + super::QUIET_BYTES),
            "by the bound itself"
        );
        assert!(
            !large.grown_little(100 * MB + super::QUIET_BYTES + 1),
            "past the bound"
        );
        assert!(
            pacer(super::QUIET_FROM, Duration::ZERO).grown_little(super::QUIET_FROM + MB),
            "from the floor on"
        );
        assert!(
            !pacer(super::QUIET_FROM - 1, Duration::ZERO).grown_little(super::QUIET_FROM + MB),
            "a smaller old set's major is cheap, and is never passed over"
        );
    }

    #[test]
    fn a_counter_major_passed_over_for_little_growth_comes_once_the_old_set_has_grown() {
        let mut engine = Engine::new();
        if crate::switches::incremental_stress() != 0
            || crate::switches::concurrent_stress()
            || crate::switches::major_only()
            || engine.gc_stress != 0
        {
            return;
        }
        engine.collect();
        assert_eq!((engine.collections, engine.majors), (1, 1));
        // Grown in cells past the share, which alone would bring the major. In bytes by little, or,
        // where `much`, the last major said to have left less than the floor, which is never little.
        let grown = |engine: &mut Engine, much: bool| {
            engine.last_live = engine.major_settled * 2 + 2 * super::QUIET_GROWTH;
            engine.pacer.left = if much {
                super::QUIET_FROM - 1
            } else {
                super::QUIET_FROM.max(engine.old_bytes())
            };
            // Never too dear for the time since the last, of which a test has none.
            engine.last_major_pause = Duration::ZERO;
        };
        for _ in 1..super::MAJOR_EVERY {
            engine.collect();
        }
        // A period's end with an old set that has not grown in cells, which the rule before passes
        // over by itself, so nothing is owed.
        grown(&mut engine, false);
        engine.last_live = engine.major_settled;
        engine.collect();
        assert_eq!(engine.majors, 1, "passed over as not grown");
        assert!(!engine.major_owed, "owed though it would not have come");
        for _ in 1..super::MAJOR_EVERY {
            engine.collect();
        }
        // The next, and a major too dear for the time since the last, the same.
        grown(&mut engine, false);
        engine.last_major_pause = Duration::MAX;
        engine.collect();
        assert_eq!(engine.majors, 1, "passed over as too dear");
        assert!(!engine.major_owed, "owed though it would not have come");
        for _ in 1..super::MAJOR_EVERY {
            engine.collect();
        }
        // The next, which little growth alone passes over.
        grown(&mut engine, false);
        engine.collect();
        assert_eq!(engine.majors, 1, "passed over");
        assert!(engine.major_owed);
        grown(&mut engine, false);
        engine.collect();
        assert_eq!(engine.majors, 1, "owed, and still grown by little");
        // No period ends here.
        grown(&mut engine, true);
        engine.collect();
        assert_eq!(
            engine.majors, 2,
            "the major owed, with the collection that found it grown"
        );
        assert!(!engine.major_owed);
        grown(&mut engine, true);
        engine.collect();
        assert_eq!(
            engine.majors, 2,
            "nothing is owed after it, and no period has ended"
        );
    }

    #[test]
    fn a_quiet_old_set_is_marked_again_once_its_periods_are_up() {
        let mut engine = Engine::new();
        if crate::switches::incremental_stress() != 0
            || crate::switches::concurrent_stress()
            || crate::switches::major_only()
            || engine.gc_stress != 0
        {
            return;
        }
        // The first collection is a major one, and nothing is made after it.
        engine.collect();
        assert_eq!((engine.collections, engine.majors), (1, 1));
        let periods = super::MAJOR_EVERY * super::QUIET_MAJORS;
        let mut majors = Vec::new();
        for _ in 0..2 * periods {
            let before = engine.majors;
            engine.collect();
            if engine.majors > before {
                majors.push(engine.collections);
            }
        }
        assert_eq!(
            majors,
            [1 + periods, 1 + 2 * periods],
            "the majors of an old set that held, by the collection they came as"
        );
    }

    /// An engine that takes majors in part whatever its old set, or none where a stress switch
    /// decides the collections.
    fn engine_with_majors_in_part(rule: (usize, usize)) -> Option<Engine> {
        let mut engine = Engine::with_config(Config {
            partial_majors: 3,
            ..Config::default()
        });
        engine.incremental.partial_rule = Some(rule);
        (crate::switches::incremental_stress() == 0
            && !crate::switches::concurrent_stress()
            && !crate::switches::major_only()
            && engine.gc_stress == 0)
            .then_some(engine)
    }

    /// Collects until the next major and answers why it came.
    fn next_major(engine: &mut Engine) -> &'static str {
        let majors = engine.majors;
        while engine.majors == majors {
            engine.collect();
        }
        engine.was_why
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri runs no generated code")]
    fn a_major_in_part_keeps_what_compiled_code_wrote_into_a_settled_cell() {
        let Some(mut engine) = engine_with_majors_in_part((0, 50)) else {
            return;
        };
        engine.stress_jit(100);
        engine
            .eval(
                "var base = []; for (var i = 0; i < 20000; i++) base.push({ i: i }); \
                 var holder = { value: null }; \
                 function store(into, value) { into.value = value; } \
                 for (var i = 0; i < 1000; i++) store(holder, base[i]);",
            )
            .expect("what holds still");
        engine.collect();
        engine.collect_major();
        engine.collect_major();
        // Made old by a minor since the last major and held by a root until the compiled store
        // writes it into the settled holder, which no major in part walks unless it was written.
        engine
            .eval("var kept = { answer: 42 };")
            .expect("the value");
        engine.collect();
        let entered = engine.jit_counters().entered;
        engine
            .eval("store(holder, kept); kept = null;")
            .expect("the compiled store");
        assert!(
            engine.jit_counters().entered > entered,
            "the store ran compiled"
        );
        let holder = engine.eval("holder").expect("the holder");
        let holder = crate::heap::object::ObjectId::from_raw(holder.as_handle());
        // The store's words below this frame would hold the value as the stack's own.
        crate::heap::stack::clear_below();
        assert_eq!(next_major(&mut engine), "the counter, in part");
        let value = engine.objects.get(holder).slot(0);
        assert!(
            value.is_object() && engine.handle_exists(value),
            "the written value lives"
        );
        assert_eq!(engine.eval_to_string("holder.value.answer").unwrap(), "42");
    }

    #[test]
    fn a_major_in_part_takes_out_the_names_of_the_last_two_periods_that_died() {
        let Some(mut engine) = engine_with_majors_in_part((0, 50)) else {
            return;
        };
        engine
            .eval("var base = []; for (var i = 0; i < 20000; i++) base.push({ i: i });")
            .expect("what holds still");
        engine.collect();
        engine.collect_major();
        engine.collect_major();
        // A name of the period before the last major and one of the period since, each held past
        // a collection that made it old and let go before the major in part.
        let mut held = Vec::new();
        for period in ["before", "since"] {
            let text = format!("a name of the period {period}");
            let name = engine.strings.intern_str(&text);
            held.push(engine.persist(crate::value::Value::from_string(name)));
            engine.collect();
            if period == "before" {
                engine.collect_major();
            }
        }
        drop(held);
        assert_eq!(next_major(&mut engine), "the counter, in part");
        assert!(
            engine.strings.interned_all_live(),
            "no entry names a dead string"
        );
        for period in ["before", "since"] {
            let text = format!("a name of the period {period}");
            assert_eq!(engine.strings.lookup_str(&text), None, "{period}");
        }
    }

    #[test]
    fn a_major_in_part_leaves_the_age_of_bytecode_as_it_was() {
        let Some(mut engine) = engine_with_majors_in_part((0, 50)) else {
            return;
        };
        engine
            .eval(
                "var base = []; for (var i = 0; i < 20000; i++) base.push({ i: i }); \
                 function unused() { return 1; } unused();",
            )
            .expect("what holds still");
        let unused = engine.eval("unused").expect("the function");
        let code = engine.code_of_function(unused).expect("its code");
        engine.collect();
        engine.collect_major();
        engine.collect_major();
        let aged = engine.codes.get(code).age.get();
        assert!(aged > 0, "whole majors age a body nothing runs");
        assert_eq!(next_major(&mut engine), "the counter, in part");
        assert_eq!(
            engine.codes.get(code).age.get(),
            aged,
            "one in part does not"
        );
        engine.collect_major();
        assert_eq!(engine.codes.get(code).age.get(), aged + 1);
    }

    #[test]
    fn a_major_is_in_part_only_where_most_of_the_last_ones_marks_are_settled() {
        // Half of what a major marked has to be what the one before marked too.
        let Some(mut engine) = engine_with_majors_in_part((0, 50)) else {
            return;
        };
        engine
            .eval("var base = []; for (var i = 0; i < 20000; i++) base.push({ i: i });")
            .expect("what holds still");
        // The first major's sample has none before it. The second's says nearly all is settled,
        // so all marks are kept from it on, and the third settles what both marked.
        engine.collect();
        engine.collect_major();
        assert!(engine.listing().is_some());
        engine.collect_major();
        assert_eq!(next_major(&mut engine), "the counter, in part");
        // Three times as much made and held, so what is settled is a quarter of the next marks.
        engine
            .eval("var wave = []; for (var i = 0; i < 60000; i++) wave.push({ w: i });")
            .expect("what is made anew");
        assert_eq!(next_major(&mut engine), "the counter, in part");
        assert_eq!(
            next_major(&mut engine),
            "the counter",
            "a quarter settled is under the half asked for"
        );
        // Held through two majors, the wave is settled as the base is.
        assert_eq!(next_major(&mut engine), "the counter, in part");

        // A heap made anew between its majors keeps a sample alone, and its majors are whole.
        let Some(mut engine) = engine_with_majors_in_part((0, 50)) else {
            return;
        };
        for round in 0..4 {
            engine
                .eval("var wave = []; for (var i = 0; i < 60000; i++) wave.push({ w: i });")
                .expect("what is made anew");
            assert_eq!(next_major(&mut engine), "the counter", "round {round}");
            assert!(engine.listing().is_none(), "round {round}");
        }

        // And none where the old set is under the size marks are kept from.
        let Some(mut engine) = engine_with_majors_in_part((usize::MAX, 0)) else {
            return;
        };
        engine.collect();
        engine.collect_major();
        assert_eq!(next_major(&mut engine), "the counter");
        assert!(engine.incremental.settled.is_none());
    }

    #[test]
    fn a_major_in_part_frees_a_class_made_and_let_go_since() {
        let Some(mut engine) = engine_with_majors_in_part((0, 0)) else {
            return;
        };
        engine.collect();
        engine.collect_major();
        // A class's instances have layouts under its prototype, and its methods close over what
        // the block made.
        let made = "{ let data = []; for (let i = 0; i < 30000; i++) data.push({ d: i });
                      class Made { constructor(i) { this.a = i; this.b = data; } all() { return data; } }
                      globalThis.held = []; for (let i = 0; i < 100; i++) held.push(new Made(i));
                      for (let i = 0; i < 300; i++) held[0]['q' + i] = i; }";
        engine
            .eval(made)
            .expect("a class and what its methods name");
        engine.collect();
        assert!(!engine.was_major);
        engine.eval("held = null").expect("the class let go");
        let before = engine.objects.len();
        assert_eq!(next_major(&mut engine), "the counter, in part");
        assert!(
            before - engine.objects.len() >= 30_000,
            "what only a dead class's layouts named is freed: {before} to {}",
            engine.objects.len()
        );
        // Its layouts stay until a whole major and name no prototype any more, which the report
        // of the layouts by prototype would ask for its constructor.
        let report = engine.shape_report();
        assert!(
            report.contains("null") && !report.contains("Made"),
            "the dead class's layouts are no prototype's: {report}"
        );
        // A class made since and alive keeps its prototype, through instances old and new.
        engine.eval(made).expect("a second class");
        assert_eq!(next_major(&mut engine), "the counter, in part");
        assert_eq!(
            engine
                .eval_to_string(
                    "var fill = []; for (var i = 0; i < 60000; i++) fill.push({ v: -1 });
                     fill = null;
                     held[99].all().length + held[99].a + Object.getPrototypeOf(held[0]).constructor.name",
                )
                .expect("the class alive"),
            "'30099Made'"
        );
    }

    #[test]
    fn a_major_in_part_keeps_the_key_an_old_dictionary_took() {
        let Some(mut engine) = engine_with_majors_in_part((0, 0)) else {
            return;
        };
        // A dictionary by its deletes, old and settled.
        engine
            .eval(
                "var table = {}; for (var i = 0; i < 40; i++) table['k' + i] = i;
                 for (var i = 0; i < 30; i++) delete table['k' + i];",
            )
            .expect("an object whose layout is its own table");
        engine.collect();
        engine.collect_major();
        engine.collect_major();
        // A key no text names, and a number for its value, so nothing is written but the table.
        engine
            .eval("table['made' + Date.now() % 1 + 'late'] = 7;")
            .expect("a key made at run time");
        assert_eq!(next_major(&mut engine), "the counter, in part");
        // Asked of the cells themselves, since a freed name reads as it was until its room is
        // taken.
        let table = engine
            .eval("table")
            .expect("the table")
            .as_object()
            .expect("an object");
        let shape = engine.objects.get(table).shape;
        let names: Vec<crate::PropertyKey> = engine.shapes.own_keys(shape).collect();
        assert_eq!(names.len(), 11);
        for name in names {
            let crate::PropertyKey::Name(name) = name else {
                panic!("a name");
            };
            assert!(
                engine.strings.is_live(name),
                "every name of the table lives"
            );
        }
        assert_eq!(
            engine
                .eval_to_string(
                    "var fill = {}; for (var i = 0; i < 60000; i++) fill['xx' + (1000000 + i)] = i;
                     fill = null;
                     Object.keys(table).pop() + table.made0late",
                )
                .expect("the key read back"),
            "'made0late7'"
        );
    }

    #[test]
    fn a_major_in_part_frees_what_went_old_since_and_keeps_what_the_old_took() {
        let Some(mut engine) = engine_with_majors_in_part((0, 0)) else {
            return;
        };
        engine
            .eval(
                "var kept = { list: [] }; var settled = []; var holders = [];
                 for (var i = 0; i < 4000; i++) settled.push({ i: i });
                 for (var i = 0; i < 6000; i++) holders.push({ at: i, child: null });",
            )
            .expect("what the whole major finds");
        // Old by the first collection, and settled by the major after it, which finds them old.
        engine.collect();
        engine.collect_major();
        assert_eq!((engine.collections, engine.majors), (2, 2));
        // Made after it and held over a minor, so old by its marks.
        engine
            .eval(
                "var made = [];
                 for (var i = 0; i < 30000; i++) made.push({ i: i, text: 'm' + i });",
            )
            .expect("what a minor makes old");
        engine.collect();
        assert!(!engine.was_major, "a minor, after which they are marked");
        // Each old holder takes a young cell of its own, since a stale word on the stack can hold
        // one cell and all it reaches. One made old since is taken too, and the rest is let go,
        // with what was old at the major.
        engine
            .eval(
                "for (var i = 0; i < 6000; i++) holders[i].child = { v: i };
                 kept.list.push(made[7]); made = null; settled = null;",
            )
            .expect("the writes the barrier sees");
        let before = engine.objects.len();
        while engine.majors == 2 {
            engine.collect();
        }
        assert_eq!(engine.was_why, "the counter, in part");
        let after = engine.objects.len();
        // Not all thirty thousand, since the stale words of a stack, read as cells, have been seen
        // to hold three thousand of them. A major that freed none of what went old would free none.
        assert!(
            before - after >= 20_000,
            "what went old since the last major and was let go is freed: {before} to {after}"
        );
        assert!(
            before - after < 33_000,
            "what the old holders took, and what was old at the last major, is kept: {before} to {after}"
        );
        // Asked once the freed room is taken again, since a freed cell reads as it was until then.
        assert_eq!(
            engine
                .eval_to_string(
                    "var fill = [];
                     for (var i = 0; i < 60000; i++) fill.push({ v: -1 });
                     var held = 0;
                     for (var i = 0; i < 6000; i++) if (holders[i].child.v === i) held++;
                     held + kept.list[0].text",
                )
                .expect("what the old cells took, asked one by one"),
            "'6000m7'"
        );
        // What a major in part finds young is not settled by it. A batch is made before every
        // collection, so the one alive at the next major was made in the epoch that major ends,
        // and once it is let go the major after that frees it, in part as it is.
        engine.eval("fill = null").expect("the filling let go");
        while engine.majors == 3 {
            // And an old holder takes one of them in that epoch, which the major after has to
            // find through the holder again.
            engine
                .eval(
                    "var late = []; for (var i = 0; i < 20000; i++) late.push({ v: i });
                     for (var i = 0; i < 1000; i++) holders[i].late = late[i];",
                )
                .expect("what the next major finds young");
            engine.collect();
        }
        assert_eq!(engine.was_why, "the counter, in part");
        engine.eval("late = null").expect("the late ones let go");
        let held = engine.objects.len();
        while engine.majors == 4 {
            engine.collect();
        }
        assert_eq!(engine.was_why, "the counter, in part");
        assert!(
            held - engine.objects.len() >= 18_000,
            "what a major in part found young and has died since is freed by the next: {held} to {}",
            engine.objects.len()
        );
        assert_eq!(
            engine
                .eval_to_string(
                    "var fill = [];
                     for (var i = 0; i < 60000; i++) fill.push({ v: -1 });
                     var held = 0;
                     for (var i = 0; i < 1000; i++) if (holders[i].late.v === i) held++;
                     fill = null;
                     held",
                )
                .expect("what the old holders took in the epoch of a major"),
            "1000"
        );
        // A whole major finds what was old at the last whole one and has died.
        let parted = engine.objects.len();
        engine.collect_major();
        assert!(
            parted - engine.objects.len() >= 3_900,
            "a whole major frees what a major in part took as alive"
        );
    }

    #[test]
    fn a_major_resets_what_the_next_is_measured_against() {
        let mut pacer = pacer(100 * MB, Duration::from_secs(3600));
        pacer.major_done(200 * MB, 50 * MB, Duration::from_millis(40));
        assert_eq!(pacer.left, 50 * MB);
        assert!(pacer.ended.elapsed() < Duration::from_secs(60));
        assert!((pacer.nanos_per_byte - 40e6 / (200.0 * MB as f64)).abs() < 1e-9);
        assert!(
            !pacer.wants_major(120 * MB, &Config::default()),
            "the old set it left is the new measure, and it has just ended"
        );
    }

    #[test]
    fn a_collection_promoting_past_the_most_is_major() {
        let mut pacer = pacer(100 * MB, Duration::ZERO);
        assert!(
            !pacer.past_most(390 * MB, 300 * MB, &Config::default()),
            "no minor has kept anything yet"
        );
        assert!(pacer.past_most(400 * MB, 0, &Config::default()));
        assert!(
            pacer.wants_major(400 * MB, &Config::default()),
            "and after a minor, whatever the major costs"
        );
        pacer.minor_done(300 * MB, 270 * MB);
        assert!(
            !pacer.past_most(200 * MB, 250 * MB, &Config::default()),
            "one minor is no rate"
        );
        pacer.minor_done(300 * MB, 270 * MB);
        assert!(
            pacer.past_most(200 * MB, 250 * MB, &Config::default()),
            "splay's minors keep nine in ten"
        );
        pacer.minor_done(300 * MB, 30 * MB);
        assert!(
            !pacer.past_most(200 * MB, 250 * MB, &Config::default()),
            "a compiler's keep one in ten"
        );
        let off = Config {
            old_most: 0.0,
            ..Config::default()
        };
        assert!(!pacer.past_most(1000 * MB, 0, &off), "nought turns it off");
        assert!(
            !self::pacer(4 * MB, Duration::ZERO).past_most(120 * MB, 0, &Config::default()),
            "under the floor"
        );
    }

    #[test]
    fn a_minor_freeing_too_little_is_not_run() {
        let config = Config::default();
        let mut pacer = pacer(100 * MB, Duration::ZERO);
        assert!(!pacer.minor_futile(&config), "no minor has been measured");
        pacer.minor_done(100 * MB, 95 * MB);
        pacer.minor_done(100 * MB, 95 * MB);
        assert!(
            !pacer.minor_futile(&config),
            "and the last major is not known to have freed anything"
        );
        pacer.major_done(400 * MB, 100 * MB, Duration::from_millis(5));
        assert!(
            (pacer.died - 1.0).abs() < 1e-9,
            "all it gained since the last major died"
        );
        for _ in 0..super::FUTILE_MOST {
            assert!(
                pacer.minor_futile(&config),
                "splay's: 0.05 freed a byte marked against 3"
            );
        }
        assert!(!pacer.minor_futile(&config), "one runs again, to measure");
        pacer.minor_done(100 * MB, 30 * MB);
        assert!(
            !pacer.minor_futile(&config),
            "a minor freeing 2.3 a byte is run"
        );
        pacer.minor_done(100 * MB, 50 * MB);
        assert!(
            !pacer.minor_futile(&config),
            "and one freeing 1.0, for a quarter of the heap the major holds"
        );
        // One minor collection a frame keeping far more than the others.
        let mut flute = self::pacer(100 * MB, Duration::ZERO);
        flute.minor_done(100 * MB, 15 * MB);
        flute.major_done(400 * MB, 100 * MB, Duration::from_millis(5));
        flute.minor_done(100 * MB, 60 * MB);
        assert!(
            !flute.minor_futile(&config),
            "one minor keeping much among those keeping little"
        );
        flute.minor_done(100 * MB, 60 * MB);
        assert!(flute.minor_futile(&config), "two in a row are the rate");
        // A program building what it keeps, its majors free little of what the old set gained.
        let mut building = self::pacer(100 * MB, Duration::ZERO);
        building.minor_done(100 * MB, 60 * MB);
        building.minor_done(100 * MB, 60 * MB);
        building.major_done(400 * MB, 350 * MB, Duration::from_millis(5));
        assert!(!building.minor_futile(&config));
        // A heap under [`FUTILE_FROM`], its majors are too cheap for their fixed costs to be repaid.
        let mut small = self::pacer(10 * MB, Duration::ZERO);
        small.minor_done(10 * MB, 10 * MB);
        small.minor_done(10 * MB, 10 * MB);
        small.major_done(40 * MB, 10 * MB, Duration::from_millis(1));
        assert!(!small.minor_futile(&config));
    }

    #[test]
    fn a_programs_first_minor_is_no_rate() {
        let config = Config::default();
        // A program building what it keeps, its first minor keeps nearly all it made.
        let mut pacer = pacer(60 * MB, Duration::ZERO);
        pacer.minor_done(40 * MB, 37 * MB);
        pacer.major_done(150 * MB, 60 * MB, Duration::from_millis(5));
        assert!(
            !pacer.minor_futile(&config),
            "a major made of the minor after the one that ran while the program was built"
        );
        assert!(
            !pacer.past_most(60 * MB, 80 * MB, &config),
            "a major for what one minor kept of the program's building"
        );
        // And once built, it keeps nothing.
        pacer.minor_done(80 * MB, MB / 2);
        assert!(
            !pacer.minor_futile(&config),
            "the rate of a program at work"
        );
    }

    #[test]
    fn a_realm_gone_leaves_the_young_generation_its_room() {
        let mut engine = Engine::new();
        // Its premise is the collections the stress switches replace.
        if crate::switches::incremental_stress() != 0
            || crate::switches::concurrent_stress()
            || engine.gc_stress != 0
        {
            return;
        }
        let handle = engine.create_realm_handle();
        let realm = handle.index();
        // A program that left enough for a collection between programs, and had grown the room
        // between two collections to three times the floor.
        engine
            .in_realm(realm, |engine| {
                engine.eval(
                    "var kept = [new Uint8Array(1 << 20)]; \
                     for (var i = 0; i < 200000; i++) kept.push({ i, a: [i] }); 0",
                )
            })
            .expect("the realm's program");
        engine.collect();
        let room = 3 * super::INITIAL_GC_THRESHOLD;
        engine.gc_threshold = room;
        engine.buffer_limit = 3 * super::BUFFER_SOFT_LIMIT;
        // A buffer made since the last major, so the realm's major sets the limit anew.
        engine.note_buffer_bytes(1 << 20);
        let majors = engine.majors;
        engine.realm_disposed(realm);
        drop(handle);
        engine.settle_disposed_realms();
        assert!(engine.majors > majors, "the realm went with a collection");
        assert_eq!(
            engine.gc_threshold, room,
            "the next program begins with the room the last one had"
        );
        assert_eq!(
            engine.buffer_limit,
            3 * super::BUFFER_SOFT_LIMIT,
            "and with its room for buffers"
        );
        // But not with more than the young generation may hold as garbage.
        let handle = engine.create_realm_handle();
        let realm = handle.index();
        engine
            .in_realm(realm, |engine| {
                engine.eval(
                    "var kept = []; for (var i = 0; i < 200000; i++) kept.push({ i, a: [i] }); 0",
                )
            })
            .expect("the realm's program");
        engine.collect();
        let unit = super::ALLOCATION_GRANULES as usize * crate::heap::cage::GRANULE;
        let most = engine.config.young_garbage / unit;
        engine.gc_threshold = 4 * most;
        engine.realm_disposed(realm);
        drop(handle);
        engine.settle_disposed_realms();
        assert_eq!(engine.gc_threshold, most, "a room past the bound");
    }

    #[test]
    fn a_realm_gone_takes_the_young_made_in_its_life_with_it() {
        let mut engine = Engine::new();
        // Its premise is the collections the stress switches replace.
        if crate::switches::incremental_stress() != 0
            || crate::switches::concurrent_stress()
            || engine.gc_stress != 0
        {
            return;
        }
        // A room no collection falls due in while the programs below allocate.
        engine.collect();
        engine.gc_threshold = 4 * super::INITIAL_GC_THRESHOLD;
        let half = engine.gc_threshold / 2;
        let fill = |engine: &mut Engine, realm| {
            while engine.allocations < half + half / 4 {
                engine
                    .in_realm(realm, |engine| {
                        engine.eval("var a = []; for (var i = 0; i < 1000; i++) a.push([i]); 0")
                    })
                    .expect("the program");
            }
        };
        let handle = engine.create_realm_handle();
        let realm = handle.index();
        fill(&mut engine, realm);
        let collections = engine.collections;
        engine.realm_disposed(realm);
        drop(handle);
        engine.settle_disposed_realms();
        assert_eq!(
            collections,
            engine.collections - 1,
            "the realm's young went with it"
        );
        assert_eq!(
            engine.allocations, 0,
            "and the next program begins with none"
        );
        // A realm made and gone after another program allocated as much outside it leaves the
        // young to the next collection.
        let main = engine.realm_index as usize;
        fill(&mut engine, main);
        let handle = engine.create_realm_handle();
        let realm = handle.index();
        let collections = engine.collections;
        engine.realm_disposed(realm);
        drop(handle);
        engine.settle_disposed_realms();
        assert_eq!(collections, engine.collections, "a realm made in passing");
    }

    #[test]
    fn a_realm_gone_takes_what_its_majors_freed_with_it() {
        let config = Config::default();
        let mut engine = Engine::new();
        // A program whose majors freed all its old set had taken on.
        engine.pacer = pacer(100 * MB, Duration::ZERO);
        engine
            .pacer
            .major_done(400 * MB, 100 * MB, Duration::from_millis(5));
        assert!((engine.pacer.died - 1.0).abs() < 1e-9);
        engine.realm_gone(0, u64::MAX, u64::MAX);
        // The next keeps nearly all it makes, as one building its heap does. Nothing says yet that
        // a major would free any of it.
        engine.pacer.minor_done(100 * MB, 95 * MB);
        engine.pacer.minor_done(100 * MB, 95 * MB);
        assert!(
            !engine.pacer.minor_futile(&config),
            "its minors were weighed against what the gone program's majors freed"
        );
    }

    #[test]
    fn a_gone_realms_first_values_go_with_its_objects() {
        let mut engine = Engine::new();
        let waiting = |engine: &Engine| {
            engine
                .watches
                .with(|watches| watches.first_values_waiting())
        };
        // No body is compiled here, so nothing looks at the list between the realms.
        let before = waiting(&engine);
        for _ in 0..4 {
            let handle = engine.create_realm_handle();
            let realm = handle.index();
            engine
                .in_realm(realm, |engine| engine.eval("var held = [1]; held.length"))
                .expect("the realm's program");
            assert!(
                waiting(&engine) > before,
                "a realm's builtins are first values on its watched objects"
            );
            engine.realm_disposed(realm);
            drop(handle);
            engine.settle_disposed_realms();
            engine.collect_major();
            assert!(!engine.realm_is_alive(realm), "the realm went");
        }
        assert_eq!(
            waiting(&engine),
            before,
            "the first values of four realms that are gone still wait to be looked at"
        );
    }

    #[test]
    fn a_realm_gone_takes_its_programs_young_rates_with_it() {
        let config = Config::default();
        let mut engine = Engine::new();
        // A program whose minors kept nearly all it made, so the next ones are skipped as futile.
        engine.pacer = pacer(100 * MB, Duration::ZERO);
        engine.pacer.minor_done(100 * MB, 95 * MB);
        engine.pacer.minor_done(100 * MB, 95 * MB);
        engine
            .pacer
            .major_done(400 * MB, 100 * MB, Duration::from_millis(5));
        assert!(
            engine.pacer.minor_futile(&config),
            "the gone program's rate"
        );
        engine.force_major = true;
        engine.major_why = "minors would free too little";
        engine.realm_gone(0, u64::MAX, u64::MAX);
        assert!(
            !engine.pacer.minor_futile(&config),
            "the next program's first minor runs"
        );
        assert!(
            !engine.force_major,
            "and its first collection is not made major"
        );
    }

    #[test]
    fn a_gone_realm_whose_wasm_made_its_step_outside_the_heap_is_collected_at_once() {
        // A Wasm program's memory, code and instances lie outside the old set, which grew little.
        let mut engine = Engine::new();
        engine.gc_stress = 0;
        let from = engine.wasm_ever;
        engine.note_wasm_unswept(super::REALM_LEFT / 2, "Wasm instances");
        // Buffers a minor frees, a typed array's, are no reason.
        engine.note_buffer_bytes(super::REALM_LEFT);
        let majors = engine.majors;
        engine.realm_gone(usize::MAX, u64::MAX, from);
        assert_eq!(
            engine.majors, majors,
            "half the step made by Wasm, no major"
        );
        engine.note_wasm_memory(super::REALM_LEFT / 2);
        engine.realm_gone(usize::MAX, u64::MAX, from);
        assert_eq!(
            engine.majors,
            majors + 1,
            "the step made by Wasm, one major"
        );
        // What came before the realm was made is not its.
        engine.realm_gone(usize::MAX, u64::MAX, engine.wasm_ever);
        assert_eq!(engine.majors, majors + 1, "nothing made since, no major");
    }

    #[test]
    fn a_realm_gone_starts_the_next_programs_clock_for_a_major() {
        let config = Config::default();
        let mut engine = Engine::new();
        engine.pacer = pacer(50 * MB, Duration::from_secs(10));
        let old = 180 * MB;
        assert!(
            engine.pacer.wants_major(old, &config),
            "the gone program ran long enough for one"
        );
        engine.realm_gone(usize::MAX, u64::MAX, u64::MAX);
        assert!(
            !engine.pacer.wants_major(old, &config),
            "the next program has only begun"
        );
    }

    #[test]
    fn a_gone_realms_bodies_are_let_go_with_it() {
        let mut engine = Engine::with_config(Config {
            old_headroom: 0,
            ..Config::default()
        });
        let handle = engine.create_realm_handle();
        let realm = handle.index();
        engine
            .in_realm(realm, |engine| {
                engine.eval(
                    "var kept = []; for (var i = 0; i < 200000; i++) kept.push({ i }); \
                     for (var i = 0; i < 4000; i++) kept.push(new Function('return ' + i));",
                )
            })
            .expect("bodies of the realm's own");
        engine.collect_major();
        engine.realm_disposed(realm);
        drop(handle);
        engine.settle_realms();
        assert!(!engine.realm_is_alive(realm), "the realm went");
        assert!(
            engine.graveyard.is_empty(),
            "{} bodies left for the next program's collections",
            engine.graveyard.len()
        );
    }

    /// Whether a realm is still there once it ran `program`, was disposed and was asked after.
    ///
    /// All in jobs of one checkpoint, as a harness that is one long checkpoint has it, the engine
    /// idle only after. The asking job collects first.
    fn alive_after_disposal(program: &'static str) -> bool {
        let mut engine = Engine::new();
        let handle = engine.create_realm_handle();
        let realm = handle.index();
        let handle = std::cell::RefCell::new(Some(handle));
        engine.define_host_function("runAndDispose", 0, move |engine, _, _| {
            engine.in_realm(realm, |engine| engine.eval(program))?;
            engine.realm_disposed(realm);
            drop(handle.borrow_mut().take());
            Ok(crate::Value::UNDEFINED)
        });
        engine.define_host_function("alive", 0, move |engine, _, _| {
            engine.collect_major();
            Ok(crate::Value::bool(engine.realm_is_alive(realm)))
        });
        engine
            .eval(
                // The `new` of the program's own, as the last `new`'s constructor is held for the
                // next instruction, the realm's until another is made.
                "globalThis.answer = 'unasked'; \
                 Promise.resolve().then(() => runAndDispose()).then(() => 0).then(() => new Object) \
                     .then(() => { answer = String(alive()); }); 0",
            )
            .expect("the checkpoint's jobs");
        match engine
            .eval_to_string("answer")
            .expect("the answer")
            .trim_matches(['"', '\''])
        {
            "true" => true,
            "false" => false,
            other => panic!("the asking job answered {other}"),
        }
    }

    #[test]
    fn a_job_a_disposed_realm_left_behind_keeps_the_realm_no_longer() {
        assert!(
            !alive_after_disposal(
                "globalThis.ran = 0; Promise.resolve().then(() => 0).then(() => { ran += 1; }); 0"
            ),
            "the realm its job entered again lived on to the checkpoint's end"
        );
    }

    #[test]
    fn what_a_disposed_realms_weak_refs_kept_goes_with_the_realm() {
        assert!(
            !alive_after_disposal(
                "globalThis.weak = new WeakRef({ of: 'the realm' }); weak.deref(); 0"
            ),
            "what the realm's WeakRef kept for the turn kept the realm"
        );
    }

    #[test]
    fn a_weak_ref_read_by_a_disposed_realms_job_keeps_nothing() {
        assert!(
            !alive_after_disposal(
                "globalThis.held = { of: 'the realm' }; globalThis.weak = new WeakRef(held); \
                 Promise.resolve().then(() => 0).then(() => weak.deref()); 0"
            ),
            "the read of a job the realm left behind kept the realm"
        );
    }

    #[test]
    fn a_live_realms_weak_ref_keeps_its_target_to_the_checkpoints_end() {
        let mut engine = Engine::new();
        engine.define_host_function("collect", 0, |engine, _, _| {
            engine.collect_major();
            Ok(crate::Value::UNDEFINED)
        });
        engine
            .eval(
                "globalThis.weak = new WeakRef({ kept: 1 }); globalThis.seen = []; \
                 Promise.resolve().then(() => { collect(); seen.push(typeof weak.deref()); }) \
                     .then(() => { collect(); seen.push(typeof weak.deref()); }); 0",
            )
            .expect("two jobs of one checkpoint read the WeakRef");
        engine.run_microtasks();
        assert_eq!(
            engine
                .eval_to_string("seen.join()")
                .unwrap()
                .trim_matches(['"', '\'']),
            "object,object",
            "a target read in a checkpoint went before its end"
        );
    }

    #[test]
    fn a_realm_that_left_enough_behind_is_collected_between_programs() {
        let mut engine = Engine::new();
        let headroom = engine.config.old_headroom;
        let handle = engine.create_realm_handle();
        let realm = handle.index();
        // More than is worth a collection, and less than the headroom, which the old set has to
        // pass for the pacer to ask for one.
        engine
            .in_realm(realm, |engine| engine.eval("var kept = []; 0"))
            .expect("the realm's program");
        while engine.old_bytes() < 2 * super::REALM_LEFT {
            engine
                .in_realm(realm, |engine| {
                    engine.eval("for (var i = 0; i < 20000; i++) kept.push({ i, a: [i] }); 0")
                })
                .expect("the realm's program");
            // A major in the realm's life, what it holds is the old set the pacer starts from.
            engine.collect_major();
        }
        assert!(
            engine.old_bytes() < headroom,
            "the realm holds {} MB",
            engine.old_bytes() / MB
        );
        let majors = engine.majors;
        engine.realm_disposed(realm);
        drop(handle);
        engine.settle_realms();
        assert!(
            engine.majors > majors,
            "what the realm left was left for the next program"
        );
        assert!(!engine.realm_is_alive(realm), "the realm went");
        assert!(
            engine.old_bytes() < 4 * MB,
            "{} MB of the realm's left",
            engine.old_bytes() / MB
        );
    }

    #[test]
    fn a_realm_that_left_little_behind_waits_for_the_next_collection() {
        let mut engine = Engine::new();
        let handle = engine.create_realm_handle();
        let realm = handle.index();
        engine
            .in_realm(realm, |engine| {
                engine.eval("var kept = []; for (var i = 0; i < 2000; i++) kept.push({ i });")
            })
            .expect("the realm's program");
        engine.collect_major();
        let majors = engine.majors;
        engine.realm_disposed(realm);
        drop(handle);
        engine.settle_realms();
        assert_eq!(
            engine.majors, majors,
            "a major for the little a small realm left"
        );
    }

    #[test]
    fn the_young_generation_is_bounded() {
        let unit = super::ALLOCATION_GRANULES as usize * crate::heap::cage::GRANULE;
        let held = "var held = []; for (var i = 0; i < 300000; i++) held.push({ a: i, b: [i] }); held.length";
        // The pause's rule off, so that what is tested is the bound alone.
        let mut bounded = Engine::with_config(Config {
            young_limit: 4 * MB,
            young_pause: Duration::ZERO,
            ..Config::default()
        });
        // Not under `ROCKJUMPER_GC_STRESS`, whose per-allocation collections make this quadratic.
        if bounded.gc_stress != 0 {
            return;
        }
        assert!(
            bounded.gc_threshold * unit <= 4 * MB,
            "the first collection comes {} MB in, past a bound of 4",
            bounded.gc_threshold * unit / MB
        );
        bounded.eval(held).expect("the live set");
        bounded.collect();
        assert!(
            bounded.gc_threshold * unit <= 4 * MB,
            "a threshold of {} MB past a bound of 4",
            bounded.gc_threshold * unit / MB
        );
        let mut unbounded = Engine::with_config(Config {
            young_limit: usize::MAX,
            young_pause: Duration::ZERO,
            ..Config::default()
        });
        unbounded.eval(held).expect("the live set");
        unbounded.collect();
        assert!(
            unbounded.gc_threshold * unit > 16 * MB,
            "without a bound the threshold follows what is marked"
        );
    }

    #[test]
    fn a_young_generation_that_follows_moves_with_what_a_minor_kept() {
        let unit = super::ALLOCATION_GRANULES as usize * crate::heap::cage::GRANULE;
        let mut engine = Engine::with_config(Config {
            young_start: 2 * MB,
            ..Config::default()
        });
        // The rule itself, under stress too, whose thresholds are otherwise the test's.
        engine.gc_stress = 0;
        let start = 2 * MB / unit;
        engine.young_fixed = 8 * start;
        engine.young_now = start;
        engine.follow_young(start, 0.5);
        assert_eq!(engine.young_now, 2 * start, "half was kept: twice the room");
        engine.follow_young(2 * start, super::YOUNG_GROWS);
        assert_eq!(engine.young_now, 4 * start, "an eighth is enough to grow");
        engine.follow_young(4 * start, 0.06);
        assert_eq!(
            engine.young_now,
            4 * start,
            "between the two shares it stays"
        );
        engine.follow_young(start, 0.9);
        assert_eq!(
            engine.young_now,
            4 * start,
            "a minor that came early says nothing"
        );
        engine.follow_young(4 * start, 1.0);
        engine.follow_young(8 * start, 1.0);
        assert_eq!(
            engine.young_now,
            8 * start,
            "never past what the fixed rule gives"
        );
        for _ in 0..8 {
            let room = engine.young_now;
            engine.follow_young(room, 0.0);
        }
        assert_eq!(
            engine.young_now, start,
            "all died: back to the start and no further"
        );
        let mut fixed = Engine::with_config(Config::default());
        let before = fixed.young_now;
        fixed.follow_young(1 << 20, 1.0);
        assert_eq!(fixed.young_now, before, "no start, no following");
    }

    #[test]
    fn a_young_generation_that_follows_starts_small_and_grows_where_much_survives() {
        let unit = super::ALLOCATION_GRANULES as usize * crate::heap::cage::GRANULE;
        // The rules that read the clock off, so that what is tested is the following alone.
        let mut engine = Engine::with_config(Config {
            young_start: MB,
            young_pause: Duration::ZERO,
            young_fixed: 0.0,
            ..Config::default()
        });
        // Not under `ROCKJUMPER_GC_STRESS`, whose per-allocation collections make this quadratic,
        // nor where the stress switches add steps and cycles to the collections it counts.
        if crate::switches::incremental_stress() != 0
            || crate::switches::concurrent_stress()
            || engine.gc_stress != 0
        {
            return;
        }
        assert!(
            engine.gc_threshold * unit <= MB,
            "the first collection comes {} KB in, past a start of one megabyte",
            engine.gc_threshold * unit / 1024
        );
        // All of it dies. The room stays where it started, and the collections come that often.
        engine
            .eval("var last; for (var i = 0; i < 400000; i++) last = { a: i, b: null }; 0")
            .expect("the short-lived");
        assert!(
            engine.young_now * unit <= 2 * MB,
            "a room of {} KB where nothing survived",
            engine.young_now * unit / 1024
        );
        let small = engine.collections;
        assert!(
            small >= 8,
            "{small} collections for 400 000 objects in a megabyte"
        );
        // All of it lives. The room grows to what the fixed rule gives.
        engine
            .eval("var held = []; for (var i = 0; i < 400000; i++) held.push({ a: i, b: [i] }); 0")
            .expect("the kept");
        assert!(
            engine.young_now * unit >= 8 * MB,
            "a room of {} KB where all of it survived",
            engine.young_now * unit / 1024
        );
        assert!(engine.young_now <= engine.young_fixed);
    }

    #[test]
    fn the_counters_major_counts_a_fixed_rooms_allocation_where_the_room_follows() {
        // The rules that read the clock off, so the room stays the megabyte it starts with.
        let mut engine = Engine::with_config(Config {
            young_start: MB,
            young_pause: Duration::ZERO,
            young_fixed: 0.0,
            ..Config::default()
        });
        // Its premise is the collections the stress switches replace.
        if crate::switches::incremental_stress() != 0
            || crate::switches::concurrent_stress()
            || engine.gc_stress != 0
        {
            return;
        }
        engine
            .eval("var last; for (var i = 0; i < 3000000; i++) last = { a: i, b: null }; 0")
            .expect("the short-lived");
        // Dozens of collections a megabyte apart, and the major's count moved once for each of
        // the fixed rule's rooms, so not one of them past the first was a major.
        assert!(
            engine.collections >= 40,
            "{} collections",
            engine.collections
        );
        assert!(
            engine.major_clock * 8 <= engine.collections,
            "the major's count at {} after {} collections",
            engine.major_clock,
            engine.collections
        );
        assert_eq!(engine.majors, 1, "the first collection alone was major");
        // Where the floor is fixed the two counts are one.
        let mut fixed = Engine::with_config(Config::default());
        fixed.collect();
        fixed.collect();
        assert_eq!(fixed.major_clock, fixed.collections);
    }

    #[test]
    fn the_young_generation_holds_no_more_garbage_than_its_bound() {
        let unit = super::ALLOCATION_GRANULES as usize * crate::heap::cage::GRANULE;
        let mut engine = Engine::with_config(Config {
            young_garbage: 32 * MB,
            young_pause: Duration::ZERO,
            ..Config::default()
        });
        // The rule itself, on a share set, under stress too, whose thresholds are otherwise the
        // test's.
        engine.gc_stress = 0;
        engine.was_major = true;
        let bounded = |engine: &mut Engine, died: f64| {
            engine.young_died = died;
            engine.gc_threshold = 10_000_000;
            engine.bound_young(0, Duration::ZERO, Duration::ZERO);
            engine.gc_threshold
        };
        assert_eq!(
            bounded(&mut engine, 0.5),
            64 * MB / unit,
            "half died: twice the bound allocated leaves the bound dead"
        );
        assert_eq!(bounded(&mut engine, 1.0), 32 * MB / unit, "all of it died");
        assert_eq!(
            bounded(&mut engine, 0.0),
            10_000_000,
            "nothing died: there is nothing to give back sooner"
        );
        engine.config.young_garbage = MB;
        assert_eq!(
            bounded(&mut engine, 1.0),
            super::INITIAL_GC_THRESHOLD,
            "never below the floor"
        );
        engine.config.young_garbage = 0;
        assert_eq!(
            bounded(&mut engine, 0.9),
            10_000_000,
            "nought turns the rule off"
        );
    }

    #[test]
    fn the_young_generation_is_held_to_a_pause() {
        // The garbage's rule off, so that what is tested is the pause alone.
        let mut engine = Engine::with_config(Config {
            young_pause: Duration::from_millis(8),
            young_garbage: 0,
            ..Config::default()
        });
        // `ROCKJUMPER_GC_STRESS_INCREMENTAL` makes each due collection a slice of a cycle of its own.
        if crate::switches::incremental_stress() != 0 {
            return;
        }
        // Not under `ROCKJUMPER_GC_STRESS`, whose collections measure nothing.
        if engine.gc_stress == 0 {
            engine.eval("var held = []; for (var i = 0; i < 300000; i++) held.push({ a: i, b: [i] }); held.length").expect("the live set");
            // Two collections, of which only the first a program sees may be a major one.
            engine
                .eval("held.push({ more: [1, 2, 3] }); held.length")
                .expect("one more allocation");
            engine.collect();
            engine
                .eval("held.push({ more: [4, 5, 6] }); held.length")
                .expect("one more allocation");
            engine.collect();
            assert!(
                engine.minor_nanos_per_unit > 0.0,
                "a minor collection measured what it took for each unit"
            );
        }
        // The rule itself, on measurements set, under stress too, whose thresholds are otherwise
        // the test's.
        engine.gc_stress = 0;
        engine.was_major = true;
        let bounded = |engine: &mut Engine, fixed: f64, per_unit: f64| {
            engine.minor_fixed_nanos = fixed;
            engine.minor_nanos_per_unit = per_unit;
            engine.gc_threshold = 10_000_000;
            engine.bound_young(0, Duration::ZERO, Duration::ZERO);
            engine.gc_threshold
        };
        assert_eq!(
            bounded(&mut engine, 2e6, 20.0),
            300_000,
            "6 ms past the fixed part, at 20 ns a unit"
        );
        assert_eq!(
            bounded(&mut engine, 9e6, 20.0),
            10_000_000,
            "the fixed part is the whole pause: no bound"
        );
        assert_eq!(
            bounded(&mut engine, 0.0, 1e6),
            super::INITIAL_GC_THRESHOLD,
            "never below the floor"
        );
        let mut off = Engine::with_config(Config {
            young_pause: Duration::ZERO,
            ..Config::default()
        });
        off.gc_stress = 0;
        off.was_major = true;
        assert_eq!(bounded(&mut off, 0.0, 20.0), 10_000_000, "the rule off");
    }

    #[test]
    fn a_program_allocating_fast_is_given_room_to_spread_its_minors_fixed_costs() {
        let floor = super::INITIAL_GC_THRESHOLD;
        let millis = Duration::from_millis;
        let mut engine = Engine::new();
        // The rule itself, on costs set, under stress too, whose thresholds are otherwise the
        // test's.
        engine.gc_stress = 0;
        engine.was_major = false;
        // A tenth of a millisecond of roots and remembered set every two, a twentieth of the
        // program's time where a hundredth is let.
        engine.minor_fixed_nanos = 100_000.0;
        engine.spread_young(floor, millis(2));
        assert_eq!(engine.young_room, 0, "one minor is no rate");
        engine.spread_young(floor, millis(2));
        assert_eq!(
            engine.young_room,
            2 * floor,
            "five times the room is asked for, twice what the minor went through is given"
        );
        engine.spread_young(4 * floor, millis(8));
        assert!(
            engine.young_room.abs_diff(5 * floor) <= 1,
            "and then what it asks for, {} units",
            engine.young_room
        );
        // The next collection's threshold takes the room.
        engine.gc_stress = 0;
        engine.collect();
        assert!(
            engine.gc_threshold >= 5 * floor - 1,
            "the next collection came after {} units",
            engine.gc_threshold
        );
        // A program that slows down gives it back.
        engine.gc_stress = 0;
        engine.was_major = false;
        engine.minor_fixed_nanos = 100_000.0;
        engine.young_room_last = 5 * floor;
        engine.spread_young(4 * floor, millis(100));
        assert!(
            engine.young_room < floor,
            "{} units for a program allocating a tenth as fast",
            engine.young_room
        );
        // A major's costs are not a minor's, and say nothing.
        engine.was_major = true;
        engine.young_room = 3 * floor;
        engine.spread_young(floor, millis(1));
        assert_eq!(engine.young_room, 3 * floor);
        // And the next program is measured afresh.
        engine.realm_gone(0, u64::MAX, u64::MAX);
        assert_eq!((engine.young_room, engine.young_room_last), (0, 0));
        let mut off = Engine::with_config(Config {
            young_fixed: 0.0,
            ..Config::default()
        });
        off.gc_stress = 0;
        off.was_major = false;
        off.minor_fixed_nanos = 100_000.0;
        off.spread_young(floor, millis(2));
        off.spread_young(floor, millis(2));
        assert_eq!(off.young_room, 0, "the rule off");
    }

    #[test]
    fn a_program_that_leaves_old_garbage_is_collected_by_the_old_set() {
        // And an engine whose configuration turns the rule off asks for none.
        for factor in [crate::engine::OLD_FACTOR, 0.0] {
            let mut engine = Engine::with_config(Config {
                old_factor: factor,
                old_most: factor * 2.0,
                ..Config::default()
            });
            // Not under the incremental, concurrent or ordinary stress switches, which set the pace
            // themselves.
            if crate::switches::incremental_stress() != 0
                || crate::switches::concurrent_stress()
                || engine.gc_stress != 0
            {
                return;
            }
            // A first major, as every program has, and as if it were long ago, so what is tested is
            // the growth and not the clock.
            engine.collect_major();
            engine.pacer.ended = Instant::now()
                .checked_sub(Duration::from_secs(3600))
                .expect("the clock started an hour ago");
            engine
                .eval(
                    "var kept = []; \
                     for (var round = 0; round < 40; round++) { \
                       var batch = []; \
                       for (var i = 0; i < 150000; i++) batch.push({ a: i, b: [i, i] }); \
                       kept.push(batch); \
                       if (kept.length > 4) kept.shift(); \
                     }",
                )
                .expect("the rounds");
            assert_eq!(
                engine.majors_asked() > 0,
                factor > 0.0,
                "factor {factor}: {} majors asked for in {} collections ({} major), the old set {} bytes",
                engine.majors_asked(),
                engine.collections,
                engine.majors,
                engine.old_bytes()
            );
            assert_eq!(
                engine
                    .eval_to_string(
                        "kept.length + ':' + kept[0].length + ':' + kept[3][149999].b[1]"
                    )
                    .unwrap(),
                "'4:150000:149999'"
            );
        }
    }
}

/// Whether `ROCKJUMPER_GC_HEAP_CENSUS` asks for the censuses, read once, every collection asks.
pub(super) fn census_wanted() -> bool {
    static WANTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *WANTED.get_or_init(|| crate::switches::env("ROCKJUMPER_GC_HEAP_CENSUS").is_some())
}

/// [`YOUNG_CACHED`] in units.
pub(super) const fn young_cached() -> usize {
    YOUNG_CACHED / (ALLOCATION_GRANULES as usize * crate::heap::cage::GRANULE)
}

/// The text a program may make while a flushing cycle's helpers mark.
pub(super) const PROMOTE_TEXT_ROOM: usize = 64 << 20;
/// How many cells such a cycle's marking walks in the pause that begins it.
pub(super) const PROMOTE_FIRST: usize = 20_000;

/// The allocation between a cycle's finish and its deferred sweep, so the pauses fall apart.
pub(super) const DEFERRED_SWEEP_GAP: usize =
    (2 << 20) / (ALLOCATION_GRANULES as usize * crate::heap::cage::GRANULE);

/// What [`Engine::after_collection`] needs of a collection, held across a deferred sweep.
pub(super) struct Collected {
    pub(super) started: crate::os::time::Instant,
    pub(super) before: usize,
    pub(super) old_before: usize,
    pub(super) used_before: usize,
    pub(super) phases_before: [std::time::Duration; GC_PHASES.len()],
    pub(super) marked_before: u64,
    pub(super) remembered_before: [u64; 5],
    pub(super) cycle: Option<(
        u32,
        std::time::Duration,
        std::time::Duration,
        crate::os::time::Instant,
    )>,
    pub(super) allocated: usize,
    pub(super) counted: Option<(u64, u64)>,
}

/// What a major left marked, for the next to mark only what came after.
///
/// Kept where [`Config::partial_majors`](crate::host::Config) asks for majors in part.
///
/// Such a major starts from these marks and not from none. A cell marked here is taken as alive
/// and not walked, so its pause is by what was made and written since, not by what lives. The
/// old cells the minors since found written are walked again, as a minor walks its remembered
/// set, and none of them is forgotten until the next major of either kind.
///
/// The marks of every block are kept only once a sample of the blocks ([`SAMPLED`]) says that most
/// of what a major marks was marked by the one before, and the lists with them from then on.
///
/// Only what two majors in a row left marked is settled. What a major finds young, or made old
/// by a minor since the major before, has not lived long, and settled it would stay until the
/// next whole major though it died the moment after. So the lists of one period, between two
/// majors, stay for the major after the one that ends it. An old cell written in that period may
/// name a cell that major marks and does not settle.
#[derive(Default)]
pub(crate) struct Settled {
    objects: crate::heap::cage::KeptMarks,
    scopes: crate::heap::cage::KeptMarks,
    strings: crate::heap::cage::KeptMarks,
    bigints: crate::heap::cage::KeptMarks,
    runs: crate::heap::cage::KeptMarks,
    aggregates: Option<crate::heap::cage::KeptMarks>,
    /// The compiled patterns' marks, a table without a young set of its own.
    patterns: Vec<u64>,
    /// Everything the last major left marked, of which the next settles what it marks again.
    objects_all: crate::heap::cage::KeptMarks,
    scopes_all: crate::heap::cage::KeptMarks,
    strings_all: crate::heap::cage::KeptMarks,
    bigints_all: crate::heap::cage::KeptMarks,
    runs_all: crate::heap::cage::KeptMarks,
    aggregates_all: Option<crate::heap::cage::KeptMarks>,
    patterns_all: Vec<u64>,
    /// How many cells the last major left marked, and how many of them are settled.
    cells: [usize; 2],
    /// Whether the marks are kept in full, and the lists with them. Until a sample of the blocks
    /// says most of what a major marks is settled, one block in [`SAMPLED`] is kept.
    armed: bool,
    /// Whether two majors in a row have been seen, so that something is settled.
    ready: bool,
    /// Whether one major's marks are kept, the next settles against them.
    kept_twice: bool,
    /// How much of each list is the period's before the last major, the lists in the order below.
    from: [usize; 12],
    /// The old cells the minors since found written, by kind.
    objects_written: Vec<ObjectId>,
    scopes_written: Vec<ScopeId>,
    aggregates_written: Vec<crate::heap::aggregate::AggregateId>,
    functions_written: Vec<FunctionId>,
    codes_written: Vec<CodeId>,
    strings_written: Vec<StringId>,
    internals_written: Vec<u32>,
    /// What was made since in the arenas, whose marks no major in part takes back whole.
    shapes_made: Vec<ShapeId>,
    symbols_made: Vec<SymbolId>,
    functions_made: Vec<FunctionId>,
    codes_made: Vec<CodeId>,
    scope_infos_made: Vec<crate::heap::arena::Id<std::rc::Rc<crate::heap::scope::ScopeInfo>>>,
    /// How many majors in part have run since the last whole one.
    parts: u32,
}

impl Settled {
    /// Begins again with nothing kept, sampling or in full.
    fn begin(&mut self, armed: bool) {
        for kept in [
            &mut self.objects,
            &mut self.scopes,
            &mut self.strings,
            &mut self.bigints,
            &mut self.runs,
            &mut self.objects_all,
            &mut self.scopes_all,
            &mut self.strings_all,
            &mut self.bigints_all,
            &mut self.runs_all,
        ]
        .into_iter()
        .chain(self.aggregates.as_mut())
        .chain(self.aggregates_all.as_mut())
        {
            kept.forget();
        }
        self.patterns.clear();
        self.patterns_all.clear();
        let all = self.lengths();
        self.keep_from(all);
        self.from = [0; 12];
        (self.parts, self.cells) = (0, [0, 0]);
        (self.armed, self.ready, self.kept_twice) = (armed, false, armed);
    }

    /// How long each list is.
    fn lengths(&self) -> [usize; 12] {
        [
            self.objects_written.len(),
            self.scopes_written.len(),
            self.aggregates_written.len(),
            self.functions_written.len(),
            self.codes_written.len(),
            self.strings_written.len(),
            self.internals_written.len(),
            self.shapes_made.len(),
            self.symbols_made.len(),
            self.functions_made.len(),
            self.codes_made.len(),
            self.scope_infos_made.len(),
        ]
    }

    /// Drops from each list what came before `from`, the lengths [`Settled::lengths`] gave.
    fn keep_from(&mut self, from: [usize; 12]) {
        fn tail<T>(list: &mut Vec<T>, from: usize) {
            list.drain(..from.min(list.len()));
        }
        tail(&mut self.objects_written, from[0]);
        tail(&mut self.scopes_written, from[1]);
        tail(&mut self.aggregates_written, from[2]);
        tail(&mut self.functions_written, from[3]);
        tail(&mut self.codes_written, from[4]);
        tail(&mut self.strings_written, from[5]);
        tail(&mut self.internals_written, from[6]);
        tail(&mut self.shapes_made, from[7]);
        tail(&mut self.symbols_made, from[8]);
        tail(&mut self.functions_made, from[9]);
        tail(&mut self.codes_made, from[10]);
        tail(&mut self.scope_infos_made, from[11]);
    }

    /// Notes what a collection found made in the arenas since the one before.
    fn note_made(&mut self, engine: &Engine) {
        self.shapes_made
            .extend_from_slice(engine.shapes.fresh_ids());
        // A dictionary that took a key is walked again as one made is, for the key.
        self.shapes_made
            .extend_from_slice(engine.shapes.fresh_table_ids());
        self.functions_made.extend(engine.functions.young_ids());
        self.codes_made.extend(engine.codes.young_ids());
        self.scope_infos_made
            .extend(engine.scope_infos_held.young_ids());
    }
}

/// A major's sweep left for later ([`Engine::finish_deferred_sweep`]).
pub(crate) struct DeferredSweep {
    pub(super) plans: [crate::heap::cage::SweepPlan; 5],
    pub(super) aggregates: Option<crate::heap::cage::SweepPlan>,
    pub(super) marked: Option<usize>,
    pub(super) finished_cycle: bool,
    /// The collection's own, and how long its pause was, set as that pause ends.
    pub(super) held: Option<(Collected, std::time::Duration)>,
}
/// How few new or written cells in a round let a cycle finish then.
pub(super) const ROUND_LITTLE: usize = 20_000;
pub(super) const ROUNDS_MOST: usize = 24;
/// How many rounds find the helpers through before a stress cycle finishes.
pub(super) const STRESS_ROUNDS: u32 = 3;
/// The share of the heap a cycle may let the program make before it finishes.
pub(super) const CYCLE_ROOM: usize = 4;
/// The old set from which futile minors are flushes and a cycle in rounds.
pub(super) const FLUSH_FROM: usize = 32 << 20;
/// How many allocations lie between two flushes.
pub(super) const FLUSH_EVERY: usize = 32 << 10;
/// Why a major runs that futile minors asked for ([`OldSetPacer::minor_futile`]).
pub(super) const MINORS_FUTILE: &str = "minors would free too little";
/// Why a major runs that a minor's room past the old set's most asked for ([`Engine::nears_most`]).
pub(super) const NEAR_MOST: &str = "the old set near its most";
/// The share of young bytes minors keep from which [`Engine::nears_most`] flushes.
pub(super) const NEAR_MOST_KEPT: f64 = 0.75;

/// `ROCKJUMPER_GC_TOUCH_AHEAD` for every engine of the process, where diagnostics are read.
pub(super) fn touch_ahead_asked() -> Option<bool> {
    static ASKED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| {
        crate::switches::env_text("ROCKJUMPER_GC_TOUCH_AHEAD")
            .ok()
            .map(|held| held.trim() != "0")
    })
}

/// `ROCKJUMPER_GC_DEFER_SWEEP` for every engine of the process, where diagnostics are read.
pub(super) fn defer_sweep_asked() -> Option<bool> {
    static ASKED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| {
        crate::switches::env_text("ROCKJUMPER_GC_DEFER_SWEEP")
            .ok()
            .map(|held| held.trim() != "0")
    })
}

/// `ROCKJUMPER_GC_FLUSH_YOUNG` for every engine of the process, where diagnostics are read.
pub(super) fn flush_young_asked() -> Option<bool> {
    static ASKED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| {
        crate::switches::env_text("ROCKJUMPER_GC_FLUSH_YOUNG")
            .ok()
            .map(|held| held.trim() != "0")
    })
}

#[cfg(test)]
mod timer_tests {
    use super::{Timer, Timers};
    use crate::value::Value;
    use std::time::Duration;

    fn timer(id: u64, due: crate::os::time::Instant) -> Timer {
        Timer {
            id,
            due,
            callback: Value::UNDEFINED,
            args: Vec::new(),
            realm: 0,
        }
    }

    #[test]
    fn timers_come_due_by_deadline_then_by_id_and_cleared_ones_are_passed_over() {
        let now = crate::os::time::Instant::now();
        let mut timers = Timers::default();
        for (id, after) in [(1, 30), (2, 0), (3, 0), (4, 10)] {
            timers.push(timer(id, now + Duration::from_millis(after)));
        }
        assert!(timers.remove(2), "it was set");
        assert!(!timers.remove(2), "and is no more");
        assert_eq!(timers.soonest().map(|timer| timer.id), Some(3));
        let order: Vec<u64> =
            std::iter::from_fn(|| timers.take_soonest().map(|timer| timer.id)).collect();
        assert_eq!(order, [3, 4, 1]);
    }

    #[test]
    fn setting_and_clearing_timers_in_a_loop_holds_no_more_than_is_kept() {
        let now = crate::os::time::Instant::now();
        let mut timers = Timers::default();
        timers.push(timer(1, now + Duration::from_secs(3600)));
        for id in 2..100_000 {
            timers.push(timer(id, now + Duration::from_secs(7200)));
            assert!(timers.remove(id));
        }
        assert_eq!(timers.len(), 1);
        assert!(
            timers.order.len() <= 2 * timers.len() + 65,
            "{}",
            timers.order.len()
        );
        assert_eq!(timers.soonest().map(|timer| timer.id), Some(1));
    }
}

#[cfg(test)]
mod made_root_tests {
    use super::Engine;
    use crate::heap::object::ObjectId;

    #[test]
    fn a_settled_instance_frozen_sealed_or_cut_keeps_a_layout_of_its_records_size() {
        for (label, change) in [
            ("freeze", "Object.freeze(o)"),
            ("seal", "Object.seal(o)"),
            ("preventExtensions", "Object.preventExtensions(o)"),
            ("delete", "delete o.x"),
        ] {
            let mut engine = Engine::new();
            engine
                .eval(&format!(
                    "function C() {{ this.x = 1; this.w = 2; }}
                     const change = (o) => {{ {change}; }};
                     globalThis.early = new C();
                     change(early);
                     globalThis.all = [];
                     for (let i = 0; i < 40; i++) all.push(new C());
                     globalThis.late = all[39];
                     change(late);
                     0"
                ))
                .expect("it runs");
            for name in ["early", "late"] {
                let value = engine.eval(name).expect("it reads");
                let object = ObjectId::from_raw(value.as_handle());
                let record = engine.objects.get(object).capacity();
                let layout = engine.shapes.get(engine.objects.get(object).shape).capacity;
                assert_eq!(record, layout, "{label} {name}");
            }
        }
    }

    #[test]
    fn a_settled_instance_given_another_prototype_keeps_a_layout_of_its_records_size() {
        // A made root under another prototype was found by its tree and prototype alone, so an
        // instance shrunk by the settling of its constructor's slack took the root an earlier,
        // unshrunk instance had made, a layout of more slots than its record holds.
        let mut engine = Engine::new();
        engine
            .eval(
                "function C() { this.x = 1; }
                 globalThis.P2 = { p: 2 };
                 globalThis.early = new C();
                 Object.setPrototypeOf(early, P2);
                 globalThis.all = [];
                 for (let i = 0; i < 40; i++) all.push(new C());
                 globalThis.late = all[39];
                 Object.setPrototypeOf(late, P2);
                 late.y = 2; late.z = 3;
                 0",
            )
            .expect("it runs");
        for name in ["early", "late"] {
            let value = engine.eval(name).expect("it reads");
            let object = ObjectId::from_raw(value.as_handle());
            let record = engine.objects.get(object).capacity();
            let layout = engine.shapes.get(engine.objects.get(object).shape).capacity;
            assert_eq!(record, layout, "{name}");
        }
        engine.collect_major();
        assert_eq!(
            engine
                .eval_to_string("late.x + late.y + late.z + late.p")
                .expect("it reads"),
            "8"
        );
    }
}
