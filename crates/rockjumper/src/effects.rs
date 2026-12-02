// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! An evaluation that changes nothing existing before it, a side-effect-free evaluation.
//!
//! What `Runtime.evaluate` asks for while an expression is typed. Each instruction is asked first
//! ([`Engine::may_run`]), natives declare their [`Effects`] and host functions need marking
//! ([`Engine::mark_free_of_side_effects`]). The allocator reports what was made
//! ([`Watch::made_object`]), and a refusal stops as [`Engine::terminating`] does.

use rustc_hash::FxHashSet;

use crate::JsResult;
use crate::bytecode::Instr;
use crate::engine::Engine;
use crate::function::{Effects, FunctionId, FunctionKind};
use crate::heap::object::{ObjectData, ObjectId};
use crate::heap::scope::ScopeId;
use crate::realm::NativeError;
use crate::value::Value;

/// The words exactly, so a console tells the refusal from a thrown exception.
pub(crate) const REFUSED: &str = "Possible side-effect in debug-evaluate";

/// A watched evaluation, what it made, and what it changed to watch, to put back.
#[derive(Debug, Default)]
pub(crate) struct Watch {
    /// The objects made since it began, which it may write.
    objects: FxHashSet<u32>,
    /// The scopes made since it began, whose variables it may write.
    scopes: FxHashSet<u32>,
    /// How deep it is in making something for an object it did not make ([`Engine::making_for`]).
    ///
    /// Nothing made there is its own.
    paused: u32,
    /// Whether it would have changed something and was stopped.
    refused: bool,
    /// Whether it was terminated meanwhile, by the host or the program, which stays a termination.
    pub(crate) stopped: bool,
    /// The compiler's switch and the host fast path's, as they were.
    compiling: bool,
    fast_host_calls: bool,
    /// How long the queues were.
    jobs: usize,
    rejections: usize,
}

impl Watch {
    /// An object the evaluation made.
    pub(crate) fn made_object(&mut self, object: ObjectId) {
        if self.paused == 0 {
            self.objects.insert(object.raw());
        }
    }

    /// A scope the evaluation made.
    pub(crate) fn made_scope(&mut self, scope: ScopeId) {
        if self.paused == 0 {
            self.scopes.insert(scope.raw());
        }
    }
}

/// Calls without side effects.
impl Engine {
    /// Calls `function` without letting it change anything that existed before.
    ///
    /// As `Runtime.callFunctionOn` with `throwOnSideEffect` does, for a getter's preview among
    /// others, and as [`Engine::eval_without_side_effects`] runs a script.
    ///
    /// # Errors
    /// The `EvalError` a refused call answers, or whatever the function threw.
    pub fn call_without_side_effects(
        &mut self,
        function: Value,
        this: Value,
        args: &[Value],
    ) -> JsResult {
        self.door(function);
        self.door(this);
        self.door_all(args);
        self.watched(|engine| engine.call(function, this, args))
    }

    /// Says that a host function changes nothing, as `document.title`'s getter.
    ///
    /// An evaluation without side effects may then call it, and refuses every other host function.
    pub fn mark_free_of_side_effects(&mut self, function: ObjectId) {
        self.door_object(function);
        self.set_effects(function, Effects::None);
    }

    /// Runs `run` watched, free to change only what it makes.
    ///
    /// Within a running watch, it is part of that one.
    pub(crate) fn watched(&mut self, run: impl FnOnce(&mut Self) -> JsResult) -> JsResult {
        if self.effects.is_some() {
            return run(self);
        }
        self.effects = Some(Box::new(Watch {
            compiling: self.jit.enabled,
            fast_host_calls: self.config.fast_host_calls,
            jobs: self.jobs_len(),
            rejections: self.pending_rejections.len(),
            ..Watch::default()
        }));
        // Nothing runs outside the watching table, no compiled code, which writes without asking,
        // and no host function's fast path, which is called without the native's question.
        self.jit.enabled = false;
        self.config.fast_host_calls = false;
        self.objects.rearm();
        self.scopes.rearm();
        // The legacy `RegExp` statics are the page's, so they are kept here and put back after the
        // evaluation's matches.
        let statics = self.realm.regexp_last;
        let held = self.root(Value::from_bits(statics.input));
        self.root(Value::from_bits(statics.subject));
        let result = run(self);
        self.realm.regexp_last = statics;
        self.unroot(held);
        let watch = self.effects.take().expect("the watch this began");
        self.jit.enabled = watch.compiling;
        self.config.fast_host_calls = watch.fast_host_calls;
        // The granule each cage was left owing.
        self.charge_objects();
        let queued =
            self.jobs_len() > watch.jobs || self.pending_rejections.len() > watch.rejections;
        self.truncate_jobs(watch.jobs);
        self.pending_rejections.truncate(watch.rejections);
        if watch.stopped {
            return result;
        }
        if watch.refused {
            self.terminating = false;
            self.refresh_budget();
        }
        if watch.refused || queued {
            return Err(self.make_error(NativeError::Eval, REFUSED));
        }
        result
    }

    /// Makes something for `owner`, the owner's where the evaluation did not make it.
    ///
    /// As a function's `prototype` made at its first read.
    pub(crate) fn making_for<T>(
        &mut self,
        owner: ObjectId,
        make: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let pause = self.effects.is_some() && !self.temporary(Value::object(owner.raw()));
        if pause && let Some(watch) = self.effects.as_deref_mut() {
            watch.paused += 1;
        }
        let made = make(self);
        if pause && let Some(watch) = self.effects.as_deref_mut() {
            watch.paused -= 1;
        }
        made
    }

    /// Stops a watched evaluation about to change something, uncatchable from here on.
    ///
    /// As a termination is, answered as an `EvalError` where the watch began.
    pub(crate) fn refuse_effect(&mut self) -> Value {
        if let Some(watch) = self.effects.as_deref_mut() {
            watch.refused = true;
        }
        self.terminating = true;
        self.owe_between_jobs();
        // The next step looks, as after any termination, a loop the stop did not unwind does not
        // run on.
        self.check_at = self.steps;
        self.native_check_at = self.steps;
        Value::UNDEFINED
    }

    /// Whether a value is the watched evaluation's to change, an object it made.
    ///
    /// Not a proxy, which writes to its target, a view, which writes a possibly shared buffer, or a
    /// host's exotic object.
    pub(crate) fn temporary(&self, value: Value) -> bool {
        if !value.is_object() {
            return true;
        }
        let Some(watch) = self.effects.as_deref() else {
            return true;
        };
        let object = ObjectId::from_raw(value.as_handle());
        if !watch.objects.contains(&object.raw()) {
            return false;
        }
        match *self.objects.get(object).data() {
            ObjectData::HostExotic { .. } => false,
            ObjectData::Internal(_) => self.view_of(object).is_none(),
            ObjectData::Proxy { .. } => false,
            _ => true,
        }
    }

    /// Whether a scope is one the watched evaluation made.
    fn temporary_scope(&self, scope: ScopeId) -> bool {
        self.effects
            .as_deref()
            .is_none_or(|watch| watch.scopes.contains(&scope.raw()))
    }

    /// Whether a native may be called in a watched evaluation with `this` as its receiver.
    ///
    /// The error that stops the evaluation where it may not.
    #[cold]
    pub(crate) fn refused_native(&mut self, state: FunctionId, this: Value) -> Option<Value> {
        let FunctionKind::Native { effects, .. } = self.functions.get(state).kind else {
            return None;
        };
        let allowed = match effects {
            Effects::None => true,
            Effects::Receiver => self.temporary(this),
            Effects::Any => false,
        };
        (!allowed).then(|| self.refuse_effect())
    }

    /// Whether an instruction may run in a watched evaluation, the stack ending below `top`.
    ///
    /// Whether it changes only what the evaluation made.
    #[expect(
        clippy::too_many_lines,
        reason = "one arm for each kind of instruction, every one named"
    )]
    pub(crate) fn may_run(&self, instr: Instr, top: usize) -> bool {
        use Instr as I;
        // The value `back` places below the top of the operand stack.
        let at = |back: usize| self.stack[top - 1 - back];
        match instr {
            // A property written, defined or deleted, on the object it names, which the evaluation
            // must have made.
            I::DeleteProp(_)
            | I::SetFunctionName(_)
            | I::SetHome(_)
            | I::InferClassName(_)
            | I::NameFromKey(_)
            | I::NameLikeCallee
            | I::InitializeInstance
            | I::SetPropSuper(_)
            | I::SetElemSuper => self.temporary(at(0)),
            I::SetProp(_)
            | I::SetPropDrop(_)
            | I::InitProp { .. }
            | I::DefineProp(_)
            | I::DeleteElem
            | I::AppendElem
            | I::AppendSpread
            | I::ObjectSpread
            | I::SetProto
            | I::DefineGetter(_)
            | I::DefineSetter(_)
            | I::RunStatics(_)
            | I::MakeClassPair => self.temporary(at(1)),
            I::SetElem
            | I::SetElemDrop
            | I::AddIntoProp(_)
            | I::SubIntoProp(_)
            | I::MulIntoProp(_)
            | I::DefineComputed
            | I::DefineComputedGetter
            | I::DefineComputedSetter
            | I::DefinePrivate(_)
            | I::SetPrivate(_)
            | I::DefineMethod(_) => self.temporary(at(2)),
            I::DeferStatic(_) => self.temporary(at(3)),
            I::AppendValues(count) => self.temporary(at(count as usize)),
            // A field is the prototype's or, static, the class's.
            I::DefineField(_) => self.temporary(at(2)) && self.temporary(at(3)),
            I::SetInitializer => self.temporary(at(1)) && self.temporary(at(2)),
            // A variable written, in the scope it is in, which the evaluation must have made, a
            // function's of its own calls, not the one a page's closure holds.
            I::SetVar { depth, .. }
            | I::InitVar { depth, .. }
            | I::StoreVar { depth, .. }
            | I::BindThisVar { depth, .. } => self.temporary_scope(self.scope_at(depth)),
            I::SetVarChecked { depth, index } => {
                let (scope, _) = self.follow_link(self.scope_at(depth), index);
                self.temporary_scope(scope)
            }
            // Past anything the evaluation made, the global object and the script's lexicals, a
            // binding found by name, the job queue, the host, the module map.
            I::SetGlobal(_)
            | I::SetGlobalChecked(_)
            | I::StepGlobal { .. }
            | I::DeclareGlobalVar(_)
            | I::DeclareGlobalFunction(_)
            | I::DeclareGlobalLexical(_)
            | I::InitReplLexical(_)
            | I::SetName(_)
            | I::SetNameRef(_)
            | I::SetNameOrArguments(_)
            | I::DeleteName(_)
            | I::DeclareEvalVar(_)
            | I::DeclareEvalFunction(_)
            | I::SetEvalVar(_)
            | I::DirectEval(_)
            | I::DirectEvalSpread(_)
            | I::ImportCall { .. }
            | I::ImportMeta
            | I::Await
            | I::Yield
            | I::YieldResult
            | I::YieldStar
            | I::MakeClass(_) => false,
            // A statement marker or `debugger;` stops nowhere while the evaluation is watched
            // (`Engine::pause`).
            I::Debugger(_) => true,
            // Everything else changes nothing outside its own frame, it reads, computes, jumps,
            // makes something new, or calls, and what it calls is asked in its turn.
            I::PushUndefined
            | I::PushNull
            | I::PushTrue
            | I::PushFalse
            | I::PushInt(_)
            | I::PushConst(_)
            | I::PushIntrinsic(_)
            | I::PushEmpty
            | I::Pop
            | I::PopN(_)
            | I::Dup
            | I::DupSecond
            | I::Swap
            | I::Peek(_)
            | I::Rot3Down
            | I::GetLocal(_)
            | I::GetLocalForCall(_)
            | I::GetLocalChecked(_)
            | I::SetLocal(_)
            | I::SetLocalChecked(_)
            | I::StoreLocal(_)
            | I::InitLocal(_)
            | I::SetLocalConst(_)
            | I::IntLocal { .. }
            | I::IntLocalChecked { .. }
            | I::StrictEqIntLocal { .. }
            | I::GetVarForCallLocal { .. }
            | I::StrictEqIntLocalChecked { .. }
            | I::IntLocalProp { .. }
            | I::GetVarForCallLocalChecked { .. }
            | I::Concat(_)
            | I::ClearLocal(_)
            | I::ClearLocals { .. }
            | I::GetVar { .. }
            | I::GetVarChecked { .. }
            | I::GetVarForCall { .. }
            | I::GetImport { .. }
            | I::GetName(_)
            | I::GetNameRef(_)
            | I::ResolveName(_)
            | I::TypeOfName(_)
            | I::NewDisposal(_)
            | I::AddDisposable { .. }
            | I::DisposeNormal(_)
            | I::DisposeThrow(_)
            | I::DisposeSeed(_)
            | I::DisposeStep(_)
            | I::DisposeFail(_)
            | I::DisposeFinish(_)
            | I::DisposeRethrow(_)
            | I::CheckResolvable(_)
            | I::GetNameOrArguments(_)
            | I::GetNameForCall(_)
            | I::PushWith
            | I::PushScope(_)
            | I::PopScope
            | I::CopyScope
            | I::GetGlobal(_)
            | I::GetGlobalForCall(_)
            | I::GetGlobalOrUndefined(_)
            | I::CheckGlobalVar(_)
            | I::CheckGlobalLexical(_)
            | I::CheckGlobalFunction(_)
            | I::GetProp(_)
            | I::GetThisProp(_)
            | I::GetThisPropForCall(_)
            | I::GetLocalProp { .. }
            | I::GetVarProp { .. }
            | I::GetLocalPropKeep { .. }
            | I::AddLocalProp { .. }
            | I::SubLocalProp { .. }
            | I::MulLocalProp { .. }
            | I::AddLocalsProp { .. }
            | I::SubLocalsProp { .. }
            | I::MulLocalsProp { .. }
            | I::AddLocals { .. }
            | I::AddLocalNumber { .. }
            | I::SubLocalNumber { .. }
            | I::MulLocalNumber { .. }
            | I::AddLocal { .. }
            | I::SubLocal { .. }
            | I::MulLocal { .. }
            | I::SubLocals { .. }
            | I::MulLocals { .. }
            | I::AddMulLocals { .. }
            | I::SubMulLocals { .. }
            | I::GetPropForCall(_)
            | I::GetLocalPropForCall { .. }
            | I::GetGlobalPropForCall { .. }
            | I::AddLocalsToLocal { .. }
            | I::SubLocalsToLocal { .. }
            | I::MulLocalsToLocal { .. }
            | I::AddLocalNumberToLocal { .. }
            | I::SubLocalNumberToLocal { .. }
            | I::GetLocalElemToLocal { .. }
            | I::AddLocalPropToLocal { .. }
            | I::SubLocalPropToLocal { .. }
            | I::MulLocalPropToLocal { .. }
            | I::AddMulLocalsToLocal { .. }
            | I::SubMulLocalsToLocal { .. }
            | I::DivToLocal(_)
            | I::GetLocalPropToLocal { .. }
            | I::ReturnLocal(_)
            | I::GetElem
            | I::GetLocalElem { .. }
            | I::NewObject
            | I::NewObjectConst(_)
            | I::NewArray(_)
            | I::NewArrayConst(_)
            | I::Call(_)
            | I::CallArguments
            | I::ReflectArguments
            | I::CallSpread
            | I::New(_)
            | I::NewSpread
            | I::SuperCall(_)
            | I::SuperCallSpread
            | I::Return
            | I::ReturnUndefined
            | I::Add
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
            | I::EqNull
            | I::NeNull
            | I::LooseEq
            | I::LooseNe
            | I::StrictEq
            | I::StrictNe
            | I::Lt
            | I::Le
            | I::Gt
            | I::Ge
            | I::In
            | I::InstanceOf
            | I::Neg
            | I::Pos
            | I::Not
            | I::BitNot
            | I::TypeOf
            | I::Void
            | I::ToNumeric
            | I::StepLocal { .. }
            | I::PostStepLocal { .. }
            | I::Inc
            | I::Dec
            | I::RequireCoercible
            | I::ToPropertyKey
            | I::ToStringOp
            | I::ToObject
            | I::Jump(_)
            | I::JumpIfLt(_)
            | I::JumpIfLe(_)
            | I::JumpIfGt(_)
            | I::JumpIfGe(_)
            | I::JumpIfNotLt(_)
            | I::JumpIfNotLe(_)
            | I::JumpIfNotGt(_)
            | I::JumpIfNotGe(_)
            | I::JumpIfTrue(_)
            | I::JumpIfFalse(_)
            | I::JumpIfTrueElsePop(_)
            | I::JumpIfFalseElsePop(_)
            | I::JumpIfNullishElsePop(_)
            | I::JumpIfNullish(_)
            | I::JumpIfStrictEq(_)
            | I::JumpIfNotStrictEq(_)
            | I::Switch(_)
            | I::Throw
            | I::TryStart(_)
            | I::TryEnd
            | I::FinallyEnd
            | I::GetIterator(_)
            | I::GetAsyncIterator(_)
            | I::IteratorNext(_)
            | I::IteratorNextRaw
            | I::IteratorSkip
            | I::IteratorStep(_)
            | I::IteratorClose
            | I::AsyncCloseBegin(_)
            | I::AsyncCloseQuiet(_)
            | I::AsyncCloseCheck
            | I::IteratorCloseThrow
            | I::ForInStart
            | I::ForInNext(_)
            | I::Closure(_)
            | I::TemplateObject(_)
            | I::NewRegExp(_)
            | I::GetThis
            | I::GetNewTarget
            | I::GetHome
            | I::GetSuperBase
            | I::GetPropSuper(_)
            | I::GetElemSuper
            | I::GetGlobalThis
            | I::GetImplicit(_)
            | I::BindThis
            | I::BindThisImplicit
            | I::GetArguments
            | I::GetCallee
            | I::SetArguments
            | I::RestArgs(_)
            | I::GetArg(_)
            | I::GetSuperConstructor
            | I::GetInitializer
            | I::FieldKey(_)
            | I::NewPrivateName(_)
            | I::GetPrivate(_)
            | I::GetThisPrivate { .. }
            | I::HasPrivate(_)
            | I::IteratorRest
            | I::ObjectRest
            | I::ResumeCheck(_)
            | I::GeneratorStart
            | I::ResumeIgnore
            | I::DelegateCall(_)
            | I::DelegateResult(_)
            | I::DelegateResume(_)
            | I::ThrowReference(_)
            | I::ThrowType(_)
            | I::Nop
            | I::CountBlock(_) => true,
        }
    }
}
