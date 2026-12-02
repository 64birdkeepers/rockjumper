// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Every message the engine throws, and how one is written out.

use crate::engine::{Engine, JsResult};
use crate::function::FunctionKind;
use crate::heap::object::{ObjectData, ObjectId, PropertyKey};
use crate::heap::string::StringId;
use crate::heap::table::Internal;
use crate::realm::{NativeError, WellKnown};
use crate::value::Value;

/// One of the message templates, named as the template table names it.
///
/// `%` marks where an argument goes ([`Message::format`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Message {
    AccessedUninitializedVariable,
    AllPromisesRejected,
    AmbiguousExport,
    AnonymousConstructorNonCallable,
    ArgumentIsNonObject,
    ArgumentIsNonString,
    ArgumentIsNotUndefinedOrInteger,
    ArrayBufferAllocationFailed,
    ArrayBufferDetachKeyDoesntMatch,
    ArrayBufferSpeciesThis,
    ArrayBufferTooShort,
    AtomicsOperationNotAllowed,
    BadRoundingType,
    BadSortComparisonFunction,
    Base64ExtraBits,
    Base64InputRemainder,
    BigIntDivZero,
    BigIntFromNumber,
    BigIntFromObject,
    BigIntMixedTypes,
    BigIntSerializeJSON,
    BigIntShr,
    BigIntToNumber,
    BigIntTooBig,
    CallShadowRealmEvaluateThrew,
    CallSiteMethodCrossedShadowRealmBoundary,
    CallWrappedFunctionThrew,
    CalledNonCallable,
    CalledOnNonObject,
    CalledOnNullOrUndefined,
    CannotConvertToPrimitive,
    CannotFreeze,
    CannotFreezeArrayBufferView,
    CannotPreventExt,
    CannotSeal,
    CannotSealArrayBufferView,
    CannotWrap,
    CircularStructure,
    CollectionGrowFailed,
    ConstAssign,
    ConstructAbstractClass,
    ConstructorNonCallable,
    ConstructorNotFunction,
    ConstructorNotReceiver,
    CurrencyCode,
    CyclicModuleDependency,
    CyclicProto,
    DataCloneErrorNonDetachableArrayBuffer,
    DataViewNotArrayBuffer,
    DefineDisallowed,
    DerivedConstructorReturnedNonObject,
    DisposableStackIsDisposed,
    ExpectAnObjectWithUsing,
    ExtendsValueNotConstructor,
    FirstArgumentAsyncIteratorSymbolNonCallable,
    FirstArgumentIteratorSymbolNonCallable,
    FirstArgumentNotRegExp,
    FunctionBind,
    GeneratorRunning,
    ImmutablePrototypeSet,
    ImportMetaOutsideModule,
    ImportShadowRealmRejected,
    IllegalInvocation,
    IncompatibleMethodReceiver,
    InstanceofNonobjectProto,
    Invalid,
    InvalidArgument,
    InvalidArrayBufferLength,
    InvalidArrayBufferMaxLength,
    InvalidArrayBufferResizeLength,
    InvalidArrayLength,
    InvalidAtomicAccessIndex,
    InvalidBase64Character,
    InvalidCodePoint,
    InvalidCountValue,
    InvalidDataViewAccessorOffset,
    InvalidDataViewLength,
    InvalidHexString,
    InvalidHint,
    InvalidInOperatorUse,
    InvalidIndex,
    InvalidLanguageTag,
    InvalidOffset,
    InvalidOption,
    InvalidPrivateBrandInstance,
    InvalidPrivateBrandReinitialization,
    InvalidPrivateBrandStatic,
    InvalidPrivateFieldReinitialization,
    InvalidPrivateGetterAccess,
    InvalidPrivateMemberRead,
    InvalidPrivateMemberWrite,
    InvalidPrivateMethodWrite,
    InvalidPrivateSetterAccess,
    InvalidRegExpExecResult,
    InvalidRegExpFlags,
    InvalidShadowRealmEvaluateSourceText,
    InvalidSizeValue,
    InvalidStringLength,
    InvalidTimeValue,
    InvalidTimeZone,
    InvalidTypedArrayAlignment,
    InvalidTypedArrayIndex,
    InvalidTypedArrayLength,
    InvalidUnit,
    InvalidWeakMapKey,
    InvalidWeakRefsRegisterTarget,
    InvalidWeakRefsUnregisterToken,
    InvalidWeakRefsWeakRefConstructorTarget,
    InvalidWeakSetValue,
    IsNotNumber,
    IterableYieldedNonString,
    IteratorReduceNoInitial,
    IteratorResultNotAnObject,
    IteratorValueNotAnObject,
    KeysMethodInvalid,
    LanguageID,
    LocaleBadParameters,
    LocaleNotEmpty,
    MustBePositive,
    NoAccess,
    NoSetterInCallback,
    NonCallableInInstanceOfCheck,
    NonCoercible,
    NonCoercibleWithProperty,
    NonExtensibleProto,
    NonObjectAttributesOption,
    NonObjectImportArgument,
    NonObjectInInstanceOfCheck,
    NonObjectPropertyLoad,
    NonObjectPropertyLoadWithProperty,
    NonObjectPropertyStore,
    NonObjectPropertyStoreWithProperty,
    NonStringImportAttributeValue,
    NormalizationForm,
    NotAsyncIterable,
    NotCallable,
    NotCallableOrAsyncIterable,
    NotCallableOrIterable,
    NotConstructor,
    NotDateObject,
    NotDefined,
    NotFiniteNumber,
    NotGeneric,
    NotInt32OrBigInt64TypedArray,
    NotIntegerTypedArray,
    NotIterable,
    NotIterableNoSymbolLoad,
    NotPropertyName,
    NotSharedTypedArray,
    NotSuperConstructor,
    NotSuperConstructorAnonymousClass,
    NotTypedArray,
    NumberFormatRange,
    ObjectGetterCallable,
    ObjectGetterExpectingFunction,
    ObjectNotExtensible,
    ObjectSetterCallable,
    ObjectSetterExpectingFunction,
    PromiseCyclic,
    PromiseExecutorAlreadyInvoked,
    PromiseNewTargetUndefined,
    PromiseNonCallable,
    PropertyDescObject,
    PropertyNotFunction,
    PropertyValueOutOfRange,
    ProtoObjectOrNull,
    PrototypeParentNotAnObject,
    ProxyConstructNonObject,
    ProxyDefinePropertyIncompatible,
    ProxyDefinePropertyNonConfigurable,
    ProxyDefinePropertyNonConfigurableWritable,
    ProxyDefinePropertyNonExtensible,
    ProxyDeletePropertyNonConfigurable,
    ProxyDeletePropertyNonExtensible,
    ProxyGetNonConfigurableAccessor,
    ProxyGetNonConfigurableData,
    ProxyGetOwnPropertyDescriptorIncompatible,
    ProxyGetOwnPropertyDescriptorInvalid,
    ProxyGetOwnPropertyDescriptorNonConfigurable,
    ProxyGetOwnPropertyDescriptorNonConfigurableWritable,
    ProxyGetOwnPropertyDescriptorNonExtensible,
    ProxyGetOwnPropertyDescriptorUndefined,
    ProxyGetPrototypeOfInvalid,
    ProxyGetPrototypeOfNonExtensible,
    ProxyHasNonConfigurable,
    ProxyHasNonExtensible,
    ProxyIsExtensibleInconsistent,
    ProxyNonObject,
    ProxyOwnKeysDuplicateEntries,
    ProxyOwnKeysMissing,
    ProxyOwnKeysNonExtensible,
    ProxyPreventExtensionsExtensible,
    ProxyPrivate,
    ProxyRevoked,
    ProxySetFrozenAccessor,
    ProxySetFrozenData,
    ProxySetPrototypeOfNonExtensible,
    ProxyTrapReturnedFalsish,
    ProxyTrapReturnedFalsishFor,
    PushPastSafeLength,
    RedefineDisallowed,
    ReduceNoInitial,
    RegExpFlags,
    RegExpGlobalInvokedOnNonGlobal,
    RegExpNonObject,
    RegExpNonRegExp,
    ResolverNotAFunction,
    ShadowRealmErrorStackNonString,
    ShadowRealmErrorStackThrows,
    SharedArrayBufferSpeciesThis,
    SharedArrayBufferTooShort,
    SizeIsNaN,
    SpeciesNotConstructor,
    SpreadIteratorSymbolNonCallable,
    StackOverflow,
    StrictCannotCreateProperty,
    StrictCannotDeleteProperty,
    StrictPoisonPill,
    StrictReadOnlyProperty,
    StringMatchAllNullOrUndefinedFlags,
    SuperAlreadyCalled,
    SuperNotCalled,
    SymbolAsyncIteratorInvalid,
    SymbolIteratorInvalid,
    SymbolKeyFor,
    SymbolToNumber,
    SymbolToString,
    TargetNonFunction,
    ThrowMethodMissing,
    ToPrecisionFormatRange,
    ToRadixFormatRange,
    TooManyProperties,
    TypedArrayDetachedErrorOperation,
    TypedArrayImmutableBufferErrorOperation,
    TypedArraySetOffsetOutOfBounds,
    TypedArrayTooLargeToSort,
    TypedArrayTooShort,
    TypedArrayValidateErrorOperation,
    URIMalformed,
    UndefinedOrNullToObject,
    UnresolvableExport,
    UnsupportedSuper,
    ValueAndAccessor,
    ValueOutOfRange,
    VarRedeclaration,
    WeakRefsCleanupMustBeCallable,
    WeakRefsRegisterTargetAndHoldingsMustNotBeSame,
}

impl Message {
    /// The template's text, `%` marking each argument.
    pub(crate) const fn text(self) -> &'static str {
        match self {
            Self::AccessedUninitializedVariable => "Cannot access '%' before initialization",
            Self::AllPromisesRejected => "All promises were rejected",
            Self::AmbiguousExport => {
                "The requested module '%' contains conflicting star exports for name '%'"
            }
            Self::AnonymousConstructorNonCallable => {
                "Class constructors cannot be invoked without 'new'"
            }
            Self::ArgumentIsNonObject => "% argument must be an object",
            Self::ArgumentIsNonString => "% argument must be a string",
            Self::ArgumentIsNotUndefinedOrInteger => "% argument must be undefined or an integer",
            Self::ArrayBufferAllocationFailed => "Array buffer allocation failed",
            Self::ArrayBufferDetachKeyDoesntMatch => {
                "Provided key doesn't match [[ArrayBufferDetachKey]]"
            }
            Self::ArrayBufferSpeciesThis => {
                "ArrayBuffer subclass returned this from species constructor"
            }
            Self::ArrayBufferTooShort => {
                "Derived ArrayBuffer constructor created a buffer which was too small"
            }
            Self::AtomicsOperationNotAllowed => "% cannot be called in this context",
            Self::BadRoundingType => "RoundingType is not fractionDigits",
            Self::BadSortComparisonFunction => {
                "The comparison function must be either a function or undefined: %"
            }
            Self::Base64ExtraBits => "The base64 input terminates with non-zero padding bits.",
            Self::Base64InputRemainder => {
                "The base64 input terminates with a single character, excluding padding (=)."
            }
            Self::BigIntDivZero => "Division by zero",
            Self::BigIntFromNumber => {
                "The number % cannot be converted to a BigInt because it is not an integer"
            }
            Self::BigIntFromObject => "Cannot convert % to a BigInt",
            Self::BigIntMixedTypes => "Cannot mix BigInt and other types, use explicit conversions",
            Self::BigIntSerializeJSON => "Do not know how to serialize a BigInt",
            Self::BigIntShr => "BigInts have no unsigned right shift, use >> instead",
            Self::BigIntToNumber => "Cannot convert a BigInt value to a number",
            Self::BigIntTooBig => "Maximum BigInt size exceeded",
            Self::CallShadowRealmEvaluateThrew => "ShadowRealm evaluate threw (%)",
            Self::CallSiteMethodCrossedShadowRealmBoundary => {
                "CallSite method % cannot access objects across ShadowRealm boundary"
            }
            Self::CallWrappedFunctionThrew => "WrappedFunction threw (%)",
            Self::CalledNonCallable => "% is not a function",
            Self::CalledOnNonObject => "% called on non-object",
            Self::CalledOnNullOrUndefined => "% called on null or undefined",
            Self::CannotConvertToPrimitive => "Cannot convert object to primitive value",
            Self::CannotFreeze => "Cannot freeze",
            Self::CannotFreezeArrayBufferView => "Cannot freeze array buffer views with elements",
            Self::CannotPreventExt => "Cannot prevent extensions",
            Self::CannotSeal => "Cannot seal",
            Self::CannotSealArrayBufferView => "Cannot seal array buffer views with elements",
            Self::CannotWrap => "Cannot wrap target callable (%)",
            Self::CircularStructure => "Converting circular structure to JSON%",
            Self::CollectionGrowFailed => "% maximum size exceeded",
            Self::ConstAssign => "Assignment to constant variable.",
            Self::ConstructAbstractClass => "Abstract class % not directly constructable",
            Self::ConstructorNonCallable => "Class constructor % cannot be invoked without 'new'",
            Self::ConstructorNotFunction => "Constructor % requires 'new'",
            Self::ConstructorNotReceiver => "The .constructor property is not an object",
            Self::CurrencyCode => "Currency code is required with currency style.",
            Self::CyclicModuleDependency => "Detected cycle while resolving name '%' in '%'",
            Self::CyclicProto => "Cyclic __proto__ value",
            Self::DataCloneErrorNonDetachableArrayBuffer => {
                "ArrayBuffer is not detachable and could not be cloned."
            }
            Self::DataViewNotArrayBuffer => {
                "First argument to DataView constructor must be an ArrayBuffer"
            }
            Self::DefineDisallowed => "Cannot define property %, object is not extensible",
            Self::DerivedConstructorReturnedNonObject => {
                "Derived constructors may only return object or undefined"
            }
            Self::DisposableStackIsDisposed => {
                "Cannot call % on an already-disposed DisposableStack"
            }
            Self::ExpectAnObjectWithUsing => "An object is expected with `using` declarations",
            Self::ExtendsValueNotConstructor => {
                "Class extends value % is not a constructor or null"
            }
            Self::FirstArgumentAsyncIteratorSymbolNonCallable => {
                "% requires that the property of the first argument, items[Symbol.asyncIterator], when exists, be a function"
            }
            Self::FirstArgumentIteratorSymbolNonCallable => {
                "% requires that the property of the first argument, items[Symbol.iterator], when exists, be a function"
            }
            Self::FirstArgumentNotRegExp => "First argument to % must not be a regular expression",
            Self::FunctionBind => "Bind must be called on a function",
            Self::GeneratorRunning => "Generator is already running",
            Self::ImmutablePrototypeSet => {
                "Immutable prototype object '%' cannot have their prototype set"
            }
            Self::ImportMetaOutsideModule => "Cannot use 'import.meta' outside a module",
            Self::ImportShadowRealmRejected => "Cannot import in ShadowRealm (%)",
            Self::IllegalInvocation => "Illegal invocation",
            Self::IncompatibleMethodReceiver => "Method % called on incompatible receiver %",
            Self::InstanceofNonobjectProto => {
                "Function has non-object prototype '%' in instanceof check"
            }
            Self::Invalid => "Invalid % : %",
            Self::InvalidArgument => "invalid_argument",
            Self::InvalidArrayBufferLength => "Invalid array buffer length",
            Self::InvalidArrayBufferMaxLength => "Invalid array buffer max length",
            Self::InvalidArrayBufferResizeLength => "%: Invalid length parameter",
            Self::InvalidArrayLength => "Invalid array length",
            Self::InvalidAtomicAccessIndex => "Invalid atomic access index",
            Self::InvalidBase64Character => {
                "Found a character that cannot be part of a valid base64 string."
            }
            Self::InvalidCodePoint => "Invalid code point %",
            Self::InvalidCountValue => "Invalid count value: %",
            Self::InvalidDataViewAccessorOffset => "Offset is outside the bounds of the DataView",
            Self::InvalidDataViewLength => "Invalid DataView length %",
            Self::InvalidHexString => "Input string must contain hex characters in even length",
            Self::InvalidHint => "Invalid hint: %",
            Self::InvalidInOperatorUse => "Cannot use 'in' operator to search for '%' in %",
            Self::InvalidIndex => "Invalid value: not (convertible to) a safe integer",
            Self::InvalidLanguageTag => "Invalid language tag: %",
            Self::InvalidOffset => "Start offset % is outside the bounds of the buffer",
            Self::InvalidOption => "invalid option %",
            Self::InvalidPrivateBrandInstance => "Receiver must be an instance of class %",
            Self::InvalidPrivateBrandReinitialization => {
                "Cannot initialize private methods of class % twice on the same object"
            }
            Self::InvalidPrivateBrandStatic => "Receiver must be class %",
            Self::InvalidPrivateFieldReinitialization => {
                "Cannot initialize % twice on the same object"
            }
            Self::InvalidPrivateGetterAccess => "'%' was defined without a getter",
            Self::InvalidPrivateMemberRead => {
                "Cannot read private member % from an object whose class did not declare it"
            }
            Self::InvalidPrivateMemberWrite => {
                "Cannot write private member % to an object whose class did not declare it"
            }
            Self::InvalidPrivateMethodWrite => "Private method '%' is not writable",
            Self::InvalidPrivateSetterAccess => "'%' was defined without a setter",
            Self::InvalidRegExpExecResult => {
                "RegExp exec method returned something other than an Object or null"
            }
            Self::InvalidRegExpFlags => "Invalid flags supplied to RegExp constructor '%'",
            Self::InvalidShadowRealmEvaluateSourceText => "Invalid value used as source text",
            Self::InvalidSizeValue => "'%' is an invalid size",
            Self::InvalidStringLength => "Invalid string length",
            Self::InvalidTimeValue => "Invalid time value",
            Self::InvalidTimeZone => "Invalid time zone specified: %",
            Self::InvalidTypedArrayAlignment => "% of % should be a multiple of %",
            Self::InvalidTypedArrayIndex => "Invalid typed array index",
            Self::InvalidTypedArrayLength => "Invalid typed array length: %",
            Self::InvalidUnit => "Invalid unit argument for %() '%'",
            Self::InvalidWeakMapKey => "Invalid value used as weak map key",
            Self::InvalidWeakRefsRegisterTarget => {
                "FinalizationRegistry.prototype.register: invalid target"
            }
            Self::InvalidWeakRefsUnregisterToken => "Invalid unregisterToken ('%')",
            Self::InvalidWeakRefsWeakRefConstructorTarget => "WeakRef: invalid target",
            Self::InvalidWeakSetValue => "Invalid value used in weak set",
            Self::IsNotNumber => "Type of '%' must be 'number', found '%'",
            Self::IterableYieldedNonString => "Iterable yielded % which is not a string",
            Self::IteratorReduceNoInitial => "Reduce of a done iterator with no initial value",
            Self::IteratorResultNotAnObject => "Iterator result % is not an object",
            Self::IteratorValueNotAnObject => "Iterator value % is not an entry object",
            Self::KeysMethodInvalid => "Result of the keys method is not an object",
            Self::LanguageID => "Language ID should be string or object.",
            Self::LocaleBadParameters => "Incorrect locale information provided",
            Self::LocaleNotEmpty => {
                "First argument to Intl.Locale constructor can't be empty or missing"
            }
            Self::MustBePositive => "% must be positive",
            Self::NoAccess => "no access",
            Self::NoSetterInCallback => "Cannot set property % of % which has only a getter",
            Self::NonCallableInInstanceOfCheck => "Right-hand side of 'instanceof' is not callable",
            Self::NonCoercible => "Cannot destructure '%' as it is %.",
            Self::NonCoercibleWithProperty => "Cannot destructure property '%' of '%' as it is %.",
            Self::NonExtensibleProto => "% is not extensible",
            Self::NonObjectAttributesOption => "The 'with' option must be an object",
            Self::NonObjectImportArgument => "The second argument to import() must be an object",
            Self::NonObjectInInstanceOfCheck => "Right-hand side of 'instanceof' is not an object",
            Self::NonObjectPropertyLoad => "Cannot read properties of %",
            Self::NonObjectPropertyLoadWithProperty => "Cannot read properties of % (reading '%')",
            Self::NonObjectPropertyStore => "Cannot set properties of %",
            Self::NonObjectPropertyStoreWithProperty => "Cannot set properties of % (setting '%')",
            Self::NonStringImportAttributeValue => "Import attribute value must be a string",
            Self::NormalizationForm => "The normalization form should be one of %.",
            Self::NotAsyncIterable => "% is not async iterable",
            Self::NotCallable => "% is not a function",
            Self::NotCallableOrAsyncIterable => {
                "% is not a function or its return value is not async iterable"
            }
            Self::NotCallableOrIterable => {
                "% is not a function or its return value is not iterable"
            }
            Self::NotConstructor => "% is not a constructor",
            Self::NotDateObject => "this is not a Date object.",
            Self::NotDefined => "% is not defined",
            Self::NotFiniteNumber => "Value need to be finite number for %()",
            Self::NotGeneric => "% requires that 'this' be a %",
            Self::NotInt32OrBigInt64TypedArray => "% is not an int32 or BigInt64 typed array.",
            Self::NotIntegerTypedArray => "% is not an integer typed array.",
            Self::NotIterable => "% is not iterable",
            Self::NotIterableNoSymbolLoad => "% is not iterable (cannot read property %)",
            Self::NotPropertyName => "% is not a valid property name",
            Self::NotSharedTypedArray => "% is not a shared typed array.",
            Self::NotSuperConstructor => "Super constructor % of % is not a constructor",
            Self::NotSuperConstructorAnonymousClass => {
                "Super constructor % of anonymous class is not a constructor"
            }
            Self::NotTypedArray => "this is not a typed array.",
            Self::NumberFormatRange => "% argument must be between 0 and 100",
            Self::ObjectGetterCallable => "Getter must be a function: %",
            Self::ObjectGetterExpectingFunction => {
                "Object.prototype.__defineGetter__: Expecting function"
            }
            Self::ObjectNotExtensible => "Cannot add property %, object is not extensible",
            Self::ObjectSetterCallable => "Setter must be a function: %",
            Self::ObjectSetterExpectingFunction => {
                "Object.prototype.__defineSetter__: Expecting function"
            }
            Self::PromiseCyclic => "Chaining cycle detected for promise %",
            Self::PromiseExecutorAlreadyInvoked => {
                "Promise executor has already been invoked with non-undefined arguments"
            }
            Self::PromiseNewTargetUndefined => {
                "Promise constructor cannot be invoked without 'new'"
            }
            Self::PromiseNonCallable => "Promise resolve or reject function is not callable",
            Self::PropertyDescObject => "Property description must be an object: %",
            Self::PropertyNotFunction => {
                "'%' returned for property '%' of object '%' is not a function"
            }
            Self::PropertyValueOutOfRange => "% value is out of range.",
            Self::ProtoObjectOrNull => "Object prototype may only be an Object or null: %",
            Self::PrototypeParentNotAnObject => {
                "Class extends value does not have valid prototype property %"
            }
            Self::ProxyConstructNonObject => "'construct' on proxy: trap returned non-object ('%')",
            Self::ProxyDefinePropertyIncompatible => {
                "'defineProperty' on proxy: trap returned truish for adding property '%'  that is incompatible with the existing property in the proxy target"
            }
            Self::ProxyDefinePropertyNonConfigurable => {
                "'defineProperty' on proxy: trap returned truish for defining non-configurable property '%' which is either non-existent or configurable in the proxy target"
            }
            Self::ProxyDefinePropertyNonConfigurableWritable => {
                "'defineProperty' on proxy: trap returned truish for defining non-configurable property '%' which cannot be non-writable, unless there exists a corresponding non-configurable, non-writable own property of the target object."
            }
            Self::ProxyDefinePropertyNonExtensible => {
                "'defineProperty' on proxy: trap returned truish for adding property '%'  to the non-extensible proxy target"
            }
            Self::ProxyDeletePropertyNonConfigurable => {
                "'deleteProperty' on proxy: trap returned truish for property '%' which is non-configurable in the proxy target"
            }
            Self::ProxyDeletePropertyNonExtensible => {
                "'deleteProperty' on proxy: trap returned truish for property '%' but the proxy target is non-extensible"
            }
            Self::ProxyGetNonConfigurableAccessor => {
                "'get' on proxy: property '%' is a non-configurable accessor property on the proxy target and does not have a getter function, but the trap did not return 'undefined' (got '%')"
            }
            Self::ProxyGetNonConfigurableData => {
                "'get' on proxy: property '%' is a read-only and non-configurable data property on the proxy target but the proxy did not return its actual value (expected '%' but got '%')"
            }
            Self::ProxyGetOwnPropertyDescriptorIncompatible => {
                "'getOwnPropertyDescriptor' on proxy: trap returned descriptor for property '%' that is incompatible with the existing property in the proxy target"
            }
            Self::ProxyGetOwnPropertyDescriptorInvalid => {
                "'getOwnPropertyDescriptor' on proxy: trap returned neither object nor undefined for property '%'"
            }
            Self::ProxyGetOwnPropertyDescriptorNonConfigurable => {
                "'getOwnPropertyDescriptor' on proxy: trap reported non-configurability for property '%' which is either non-existent or configurable in the proxy target"
            }
            Self::ProxyGetOwnPropertyDescriptorNonConfigurableWritable => {
                "'getOwnPropertyDescriptor' on proxy: trap reported non-configurable and non-writable for property '%' which is non-configurable, writable in the proxy target"
            }
            Self::ProxyGetOwnPropertyDescriptorNonExtensible => {
                "'getOwnPropertyDescriptor' on proxy: trap returned undefined for property '%' which exists in the non-extensible proxy target"
            }
            Self::ProxyGetOwnPropertyDescriptorUndefined => {
                "'getOwnPropertyDescriptor' on proxy: trap returned undefined for property '%' which is non-configurable in the proxy target"
            }
            Self::ProxyGetPrototypeOfInvalid => {
                "'getPrototypeOf' on proxy: trap returned neither object nor null"
            }
            Self::ProxyGetPrototypeOfNonExtensible => {
                "'getPrototypeOf' on proxy: proxy target is non-extensible but the trap did not return its actual prototype"
            }
            Self::ProxyHasNonConfigurable => {
                "'has' on proxy: trap returned falsish for property '%' which exists in the proxy target as non-configurable"
            }
            Self::ProxyHasNonExtensible => {
                "'has' on proxy: trap returned falsish for property '%' but the proxy target is not extensible"
            }
            Self::ProxyIsExtensibleInconsistent => {
                "'isExtensible' on proxy: trap result does not reflect extensibility of proxy target (which is '%')"
            }
            Self::ProxyNonObject => "Cannot create proxy with a non-object as target or handler",
            Self::ProxyOwnKeysDuplicateEntries => {
                "'ownKeys' on proxy: trap returned duplicate entries"
            }
            Self::ProxyOwnKeysMissing => "'ownKeys' on proxy: trap result did not include '%'",
            Self::ProxyOwnKeysNonExtensible => {
                "'ownKeys' on proxy: trap returned extra keys but proxy target is non-extensible"
            }
            Self::ProxyPreventExtensionsExtensible => {
                "'preventExtensions' on proxy: trap returned truish but the proxy target is extensible"
            }
            Self::ProxyPrivate => "Cannot pass private property name to proxy trap",
            Self::ProxyRevoked => "Cannot perform '%' on a proxy that has been revoked",
            Self::ProxySetFrozenAccessor => {
                "'set' on proxy: trap returned truish for property '%' which exists in the proxy target as a non-configurable and non-writable accessor property without a setter"
            }
            Self::ProxySetFrozenData => {
                "'set' on proxy: trap returned truish for property '%' which exists in the proxy target as a non-configurable and non-writable data property with a different value"
            }
            Self::ProxySetPrototypeOfNonExtensible => {
                "'setPrototypeOf' on proxy: trap returned truish for setting a new prototype on the non-extensible proxy target"
            }
            Self::ProxyTrapReturnedFalsish => "'%' on proxy: trap returned falsish",
            Self::ProxyTrapReturnedFalsishFor => {
                "'%' on proxy: trap returned falsish for property '%'"
            }
            Self::PushPastSafeLength => {
                "Pushing % elements on an array-like of length % is disallowed, as the total surpasses 2**53-1"
            }
            Self::RedefineDisallowed => "Cannot redefine property: %",
            Self::ReduceNoInitial => "Reduce of empty array with no initial value",
            Self::RegExpFlags => "Cannot supply flags when constructing one RegExp from another",
            Self::RegExpGlobalInvokedOnNonGlobal => "% called with a non-global RegExp argument",
            Self::RegExpNonObject => "% getter called on non-object %",
            Self::RegExpNonRegExp => "% getter called on non-RegExp object",
            Self::ResolverNotAFunction => "Promise resolver % is not a function",
            Self::ShadowRealmErrorStackNonString => {
                "Error stack is not a string in ShadowRealm (%)"
            }
            Self::ShadowRealmErrorStackThrows => "Error stack getter threw in ShadowRealm (%)",
            Self::SharedArrayBufferSpeciesThis => {
                "SharedArrayBuffer subclass returned this from species constructor"
            }
            Self::SharedArrayBufferTooShort => {
                "Derived SharedArrayBuffer constructor created a buffer which was too small"
            }
            Self::SizeIsNaN => "The .size property is NaN",
            Self::SpeciesNotConstructor => {
                "object.constructor[Symbol.species] is not a constructor"
            }
            Self::SpreadIteratorSymbolNonCallable => {
                "Spread syntax requires ...iterable[Symbol.iterator] to be a function"
            }
            Self::StackOverflow => "Maximum call stack size exceeded",
            Self::StrictCannotCreateProperty => "Cannot create property '%' on % '%'",
            Self::StrictCannotDeleteProperty => "Cannot delete property '%' of %",
            Self::StrictPoisonPill => {
                "'caller', 'callee', and 'arguments' properties may not be accessed on strict mode functions or the arguments objects for calls to them"
            }
            Self::StrictReadOnlyProperty => "Cannot assign to read only property '%' of % '%'",
            Self::StringMatchAllNullOrUndefinedFlags => {
                "The .flags property of the argument to String.prototype.matchAll cannot be null or undefined"
            }
            Self::SuperAlreadyCalled => "Super constructor may only be called once",
            Self::SuperNotCalled => {
                "Must call super constructor in derived class before accessing 'this' or returning from derived constructor"
            }
            Self::SymbolAsyncIteratorInvalid => {
                "Result of the Symbol.asyncIterator method is not an object"
            }
            Self::SymbolIteratorInvalid => "Result of the Symbol.iterator method is not an object",
            Self::SymbolKeyFor => "% is not a symbol",
            Self::SymbolToNumber => "Cannot convert a Symbol value to a number",
            Self::SymbolToString => "Cannot convert a Symbol value to a string",
            Self::TargetNonFunction => "% was called on %, which is % and not a function",
            Self::ThrowMethodMissing => "The iterator does not provide a 'throw' method.",
            Self::ToPrecisionFormatRange => "toPrecision() argument must be between 1 and 100",
            Self::ToRadixFormatRange => "toString() radix argument must be between 2 and 36",
            Self::TooManyProperties => "Too many properties to enumerate",
            Self::TypedArrayDetachedErrorOperation => "Cannot perform % on a detached ArrayBuffer",
            Self::TypedArrayImmutableBufferErrorOperation => {
                "Cannot perform % on an immutable ArrayBuffer"
            }
            Self::TypedArraySetOffsetOutOfBounds => "offset is out of bounds",
            Self::TypedArrayTooLargeToSort => "Custom comparefn not supported for huge TypedArrays",
            Self::TypedArrayTooShort => {
                "Derived TypedArray constructor created an array which was too small"
            }
            Self::TypedArrayValidateErrorOperation => {
                "Cannot perform % on a detached or out-of-bounds ArrayBuffer"
            }
            Self::URIMalformed => "URI malformed",
            Self::UndefinedOrNullToObject => "Cannot convert undefined or null to object",
            Self::UnresolvableExport => {
                "The requested module '%' does not provide an export named '%'"
            }
            Self::UnsupportedSuper => "Unsupported reference to 'super'",
            Self::ValueAndAccessor => {
                "Invalid property descriptor. Cannot both specify accessors and a value or writable attribute, %"
            }
            Self::ValueOutOfRange => "Value % out of range for % options property %",
            Self::VarRedeclaration => "Identifier '%' has already been declared",
            Self::WeakRefsCleanupMustBeCallable => "FinalizationRegistry: cleanup must be callable",
            Self::WeakRefsRegisterTargetAndHoldingsMustNotBeSame => {
                "FinalizationRegistry.prototype.register: target and holdings must not be same"
            }
        }
    }

    /// The message with its arguments in place.
    ///
    /// Each `%` takes the next argument, `%%` is a `%`, and a `%` with none left reads `undefined`.
    pub(crate) fn format(self, args: &[&str]) -> String {
        let template = self.text();
        let quoted = args
            .iter()
            .map(|arg| arg.len().min(rockjumper_syntax::QUOTED_LENGTH + 32));
        let mut text = String::with_capacity(template.len() + quoted.sum::<usize>());
        let mut args = args.iter();
        let mut chars = template.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch != '%' {
                text.push(ch);
            } else if chars.peek() == Some(&'%') {
                chars.next();
                text.push('%');
            } else {
                let arg = args.next().copied().unwrap_or("undefined");
                rockjumper_syntax::quote(&mut text, arg);
            }
        }
        text
    }
}

/// How long a string or function text may be in a message before cutting.
///
/// Its middle is cut.
pub(super) const PRINTED_FUNCTION_LENGTH: usize = 128;

impl Engine {
    /// An error of a native kind with a template's message.
    pub(crate) fn error_from(
        &mut self,
        kind: NativeError,
        message: Message,
        args: &[&str],
    ) -> Value {
        let text = message.format(args);
        self.make_error(kind, &text)
    }

    /// A `TypeError` with a template's message.
    pub(crate) fn new_type_error(&mut self, message: Message, args: &[&str]) -> Value {
        self.error_from(NativeError::Type, message, args)
    }

    /// A `RangeError` with a template's message.
    pub(crate) fn new_range_error(&mut self, message: Message, args: &[&str]) -> Value {
        self.error_from(NativeError::Range, message, args)
    }

    /// Throws a `TypeError` with a template's message.
    ///
    /// # Errors
    /// Always, this *is* the error.
    pub(crate) fn throw_type_error<T>(&mut self, message: Message, args: &[&str]) -> JsResult<T> {
        Err(self.new_type_error(message, args))
    }

    /// Throws a `RangeError` with a template's message.
    ///
    /// # Errors
    /// Always, this *is* the error.
    pub(crate) fn throw_range_error<T>(&mut self, message: Message, args: &[&str]) -> JsResult<T> {
        Err(self.new_range_error(message, args))
    }

    /// Throws a `ReferenceError` with a template's message.
    ///
    /// # Errors
    /// Always, this *is* the error.
    pub(crate) fn throw_reference_error<T>(
        &mut self,
        message: Message,
        args: &[&str],
    ) -> JsResult<T> {
        Err(self.error_from(NativeError::Reference, message, args))
    }

    /// A built-in constructor called without `new`.
    ///
    /// Names the running constructor, as `Constructor Map requires 'new'`.
    ///
    /// # Errors
    /// Always, this is the error.
    pub(crate) fn throw_requires_new<T>(&mut self) -> JsResult<T> {
        let name = self.name_of_function(self.running_native);
        self.throw_type_error(Message::ConstructorNotFunction, &[&name])
    }

    /// A class constructor called without `new`.
    ///
    /// Names the class where it has a name.
    pub(crate) fn class_called_without_new(&mut self, function: ObjectId) -> Value {
        let name = self.name_of_function(function);
        if name.is_empty() {
            return self.new_type_error(Message::AnonymousConstructorNonCallable, &[]);
        }
        self.new_type_error(Message::ConstructorNonCallable, &[&name])
    }

    /// `Function.prototype.call` or `apply` of a non-function.
    pub(crate) fn target_non_function(&mut self, method: &str, target: Value) -> Value {
        let shown = self.describe(target);
        let kind = match self.type_of(target) {
            _ if target.is_null() => "null".to_string(),
            _ if target.is_undefined() => "undefined".to_string(),
            "object" => "an object".to_string(),
            other => format!("a {other}"),
        };
        self.new_type_error(Message::TargetNonFunction, &[method, &shown, &kind])
    }

    /// A `String.prototype` method called on `null` or `undefined`.
    ///
    /// Names the running native as the built-ins name themselves.
    ///
    /// # Errors
    /// Always, this is the error.
    pub(crate) fn throw_string_method_on_nullish<T>(&mut self) -> JsResult<T> {
        let name = self.name_of_function(self.running_native);
        let method = match name.as_str() {
            "trimStart" => "String.prototype.trimLeft".to_string(),
            "trimEnd" => "String.prototype.trimRight".to_string(),
            "[Symbol.iterator]" => "String.prototype[Symbol.iterator]".to_string(),
            _ => format!("String.prototype.{name}"),
        };
        self.throw_type_error(Message::CalledOnNullOrUndefined, &[&method])
    }

    /// `>>>` of a `BigInt`.
    ///
    /// Two have no width for the zeroes. Of one and a number, the mixing is refused first.
    pub(crate) fn unsigned_shift_of_bigint(&mut self, left: Value, right: Value) -> Value {
        let message = if left.is_bigint() && right.is_bigint() {
            Message::BigIntShr
        } else {
            Message::BigIntMixedTypes
        };
        self.new_type_error(message, &[])
    }

    /// `super()` of a non-constructor parent.
    ///
    /// Names the parent and the running derived constructor's class.
    pub(crate) fn not_super_constructor(&mut self, parent: Value) -> Value {
        let function = self
            .frames
            .iter()
            .rev()
            .map(|frame| frame.function)
            .find(|&function| function.is_some() && self.is_derived(function))
            .unwrap_or(ObjectId::NONE);
        self.not_super_constructor_of(parent, function)
    }

    /// The same, the class named.
    pub(crate) fn not_super_constructor_of(&mut self, parent: Value, function: ObjectId) -> Value {
        let mut parent_name = if parent.is_object() && self.is_callable(parent) {
            self.name_of_function(ObjectId::from_raw(parent.as_handle()))
        } else if parent.is_null() {
            "null".to_string()
        } else {
            self.describe(parent)
        };
        // A parent with no name of its own, `Function.prototype`, what `extends null` leaves, is
        // `null` too.
        if parent_name.is_empty() {
            parent_name = "null".to_string();
        }
        let name = if function.is_some() {
            self.name_of_function(function)
        } else {
            String::new()
        };
        if name.is_empty() {
            return self
                .new_type_error(Message::NotSuperConstructorAnonymousClass, &[&parent_name]);
        }
        self.new_type_error(Message::NotSuperConstructor, &[&parent_name, &name])
    }

    /// A value as an error message shows it, running nothing.
    ///
    /// A primitive is its own text, a symbol `Symbol(description)`, a function its text cut past
    /// 128 units, an error `name: message`, and a plain object `#<Tag>`.
    pub(crate) fn describe(&mut self, value: Value) -> String {
        if let Some(text) = self.describe_plainly(value) {
            return text;
        }
        let mut object = ObjectId::from_raw(value.as_handle());
        while let Some(proxy) = self.proxy_of(object) {
            object = proxy.target;
        }
        let tag_key = PropertyKey::Symbol(self.realm.symbol(WellKnown::ToStringTag));
        let tag = match self.data_value_on_chain(object, tag_key) {
            Some(tag) if tag.is_string() => self
                .strings
                .to_rust_string(StringId::from_raw(tag.as_handle())),
            _ => self.described_class(object).to_string(),
        };
        format!("[object {tag}]")
    }

    /// A value as an error message shows it without a tag.
    ///
    /// Everything [`Engine::describe`] says but `[object Tag]`.
    pub(crate) fn describe_plainly(&mut self, value: Value) -> Option<String> {
        if value.is_string() {
            return Some(
                self.strings
                    .to_rust_string(StringId::from_raw(value.as_handle())),
            );
        }
        if value.is_symbol() {
            return Some(self.describe_key(PropertyKey::Symbol(
                crate::heap::object::SymbolId::from_raw(value.as_handle()),
            )));
        }
        if value.is_bigint() {
            return Some(self.bigint_of(value).to_string_radix(10));
        }
        if !value.is_object() {
            return Some(Self::primitive_text(value));
        }
        let mut object = ObjectId::from_raw(value.as_handle());
        // A module namespace has no `toString` of its own, and asking a deferred one for any name
        // that is not a symbol evaluates its module, it is shown by its tag, which may be asked.
        if self.namespace_of(object).is_some() {
            return None;
        }
        // A proxy is shown as its target, however deep. A revoked one has none, the target being
        // `null` then.
        while let Some(proxy) = self.proxy_of(object) {
            if proxy.target.is_none() {
                return Some("null".to_string());
            }
            object = proxy.target;
        }
        if self.is_callable(Value::object(object.raw())) {
            return Some(self.function_text(object));
        }
        let to_string = self
            .data_value_on_chain(object, self.realm.keys.to_string)
            .unwrap_or(Value::UNDEFINED);
        if matches!(*self.objects.get(object).data(), ObjectData::Error)
            || self.is_native(to_string, crate::builtins::error::error_to_string)
        {
            return Some(self.error_text(object));
        }
        // The running realm's global is named by its class, unless the host names it as an
        // `Object`, a contextified one by its class all the same.
        let by_class = object == self.realm.global
            && (!self.host_classes.global_as_object || self.sandbox_of(object).is_some());
        if self.is_native(to_string, crate::builtins::object::object_to_string) && !by_class {
            let key = self.realm.keys.constructor;
            if let Some(constructor) = self.data_value_on_chain(object, key)
                && constructor.is_object()
                && self.is_callable(constructor)
            {
                let name = self.name_of_function(ObjectId::from_raw(constructor.as_handle()));
                if !name.is_empty() {
                    return Some(format!("#<{name}>"));
                }
            }
        }
        None
    }

    /// A property read from `null` or `undefined`.
    ///
    /// Names the key where possible, and a `Symbol.iterator` read as the iteration's failure.
    pub(crate) fn load_from_nullish(&mut self, object: Value, key: Value) -> Value {
        if key.is_symbol() && key.as_handle() == self.realm.symbol(WellKnown::Iterator).raw() {
            return self.not_iterable(object);
        }
        let shown = self.describe(object);
        match self.describe_plainly(key) {
            Some(name) => {
                self.new_type_error(Message::NonObjectPropertyLoadWithProperty, &[&shown, &name])
            }
            None => self.new_type_error(Message::NonObjectPropertyLoad, &[&shown]),
        }
    }

    /// A property written on `null` or `undefined`.
    ///
    /// Names the key where possible.
    pub(crate) fn store_to_nullish(&mut self, object: Value, key: Value) -> Value {
        let shown = self.describe(object);
        match self.describe_plainly(key) {
            Some(name) => self.new_type_error(
                Message::NonObjectPropertyStoreWithProperty,
                &[&shown, &name],
            ),
            None => self.new_type_error(Message::NonObjectPropertyStore, &[&shown]),
        }
    }

    /// A property key as a message names it.
    ///
    /// A symbol as `Symbol(description)`, a private name as `#name`.
    pub(crate) fn describe_key(&mut self, key: PropertyKey) -> String {
        match key {
            PropertyKey::Index(index) => index.to_string(),
            PropertyKey::Name(id) => self.strings.to_rust_string(id),
            PropertyKey::Private(id) => self
                .symbols
                .get(id)
                .description
                .map_or_else(String::new, |text| self.strings.to_rust_string(text)),
            PropertyKey::Symbol(id) => {
                let Some(text) = self.symbols.get(id).description else {
                    return "Symbol()".to_string();
                };
                // A long description keeps its two ends, as `NoSideEffectsToMaybeString` keeps
                // them, cut where the string is, since the description may be half a gigabyte.
                let length = self.strings.len_of(text);
                if length as usize > PRINTED_FUNCTION_LENGTH {
                    let head = self.strings.substring(text, 0, 56);
                    let tail = self.strings.substring(text, length - 56, length);
                    let (head, tail) = (
                        self.strings.to_rust_string(head),
                        self.strings.to_rust_string(tail),
                    );
                    return format!("Symbol({head}...<omitted>...{tail})");
                }
                format!("Symbol({})", self.strings.to_rust_string(text))
            }
        }
    }

    /// What is written for a value whose expression cannot be named.
    ///
    /// Its `typeof`, then a primitive's value, as `number 1`, `string "x"` or `object null`.
    pub(crate) fn default_call_site(&mut self, value: Value) -> String {
        let kind = self.type_of(value);
        if value.is_string() {
            let units: Vec<u16> = self
                .strings
                .to_rust_string(StringId::from_raw(value.as_handle()))
                .encode_utf16()
                .collect();
            // The cap, a hundred units, and a mark that there was more.
            if units.len() > 100 {
                return format!(
                    "{kind} \"{}<...>\"",
                    String::from_utf16_lossy(&units[..100])
                );
            }
            return format!("{kind} \"{}\"", String::from_utf16_lossy(&units));
        }
        if value.is_null() || value.is_bool() || value.is_number() {
            let text = Self::primitive_text(value);
            return format!("{kind} {text}");
        }
        kind.to_string()
    }

    /// `undefined`, `null`, `true`, `false` and a number, as `ToString` writes them.
    pub(super) fn primitive_text(value: Value) -> String {
        if value.is_number() {
            return crate::numeric::to_string(value.as_number());
        }
        match value.type_of_fast() {
            Some("boolean") => if value.as_bool() { "true" } else { "false" }.to_string(),
            Some("object") => "null".to_string(),
            _ => "undefined".to_string(),
        }
    }

    /// Whether a value is the running realm's built-in whose behavior is `native`.
    pub(crate) fn is_native(&self, value: Value, native: crate::function::NativeFn) -> bool {
        if !value.is_object() {
            return false;
        }
        let ObjectData::Function { state, .. } = *self
            .objects
            .get(ObjectId::from_raw(value.as_handle()))
            .data()
        else {
            return false;
        };
        let held = self.functions.get(state);
        held.realm == self.realm_index
            && matches!(held.kind, FunctionKind::Native { call, .. } if std::ptr::fn_addr_eq(call, native))
    }

    /// A function as a message shows it, its source cut past 128 units.
    ///
    /// As `NoSideEffectsToMaybeString` cuts it.
    pub(super) fn function_text(&mut self, function: ObjectId) -> String {
        let text = match self.source_text_of(function) {
            Some(text) => self.strings.to_rust_string(text),
            None => crate::builtins::function::native_function_text(self, function),
        };
        let units: Vec<u16> = text.encode_utf16().collect();
        if units.len() <= PRINTED_FUNCTION_LENGTH {
            return text;
        }
        let head = String::from_utf16_lossy(&units[..111]);
        let tail = String::from_utf16_lossy(&units[units.len() - 2..]);
        format!("{head}...<omitted>...{tail}")
    }

    /// An error as a message shows it.
    ///
    /// Its `name` and `message` read as data, either alone when the other is empty.
    pub(super) fn error_text(&mut self, error: ObjectId) -> String {
        let name_key = self.realm.keys.name;
        let message_key = self.realm.keys.message;
        let name = self.data_text(error, name_key);
        let message = self.data_text(error, message_key);
        match (name.is_empty(), message.is_empty()) {
            (true, _) => message,
            (false, true) => name,
            (false, false) => format!("{name}: {message}"),
        }
    }

    /// A data property's string value along the chain, or nothing.
    pub(super) fn data_text(&mut self, object: ObjectId, key: PropertyKey) -> String {
        match self.data_value_on_chain(object, key) {
            Some(value) if value.is_string() => self
                .strings
                .to_rust_string(StringId::from_raw(value.as_handle())),
            _ => String::new(),
        }
    }

    /// The name a function goes by in a message.
    ///
    /// Its own `name` where a string, else the name it was made or written with, else empty.
    pub(crate) fn name_of_function(&mut self, function: ObjectId) -> String {
        // Compiled code enters some built-ins directly, with no native of theirs running.
        if self.objects.try_get(function).is_none() {
            return String::new();
        }
        let key = self.realm.keys.name;
        if let Some(property) = self.ordinary_own_property(function, key)
            && !property.is_accessor()
            && property.value.is_string()
        {
            return self
                .strings
                .to_rust_string(StringId::from_raw(property.value.as_handle()));
        }
        let ObjectData::Function { code, .. } = *self.objects.get(function).data() else {
            return String::new();
        };
        if code.is_none() {
            return String::new();
        }
        let name = self.codes.get(code).name;
        if name.is_none() {
            String::new()
        } else {
            self.strings.to_rust_string(name)
        }
    }

    /// What kind of object an object is called when nothing else names it.
    ///
    /// The tag of `[object Tag]`, as `Array`, `Function`, a typed array's name or a wrapper's type,
    /// else `Object`.
    pub(crate) fn described_class(&self, object: ObjectId) -> &'static str {
        if object == self.realm.global {
            return if self.host_classes.global_as_object {
                "Object"
            } else {
                "global"
            };
        }
        if self.is_callable(Value::object(object.raw())) {
            return "Function";
        }
        match *self.objects.get(object).data() {
            ObjectData::Arguments { .. } => "Arguments",
            ObjectData::Array { .. } => "Array",
            ObjectData::Date(_) => "Date",
            ObjectData::Error => "Error",
            ObjectData::Generator { .. } => "Generator",
            ObjectData::RegExp(_) => "RegExp",
            ObjectData::Primitive(value) => match value.type_of_fast() {
                Some("boolean") => "Boolean",
                Some("string") => "String",
                Some("number") => "Number",
                Some("bigint") => "BigInt",
                _ => "Symbol",
            },
            ObjectData::Table { kind, .. } => match kind {
                rockjumper_jit::layout::TABLE_MAP => "Map",
                rockjumper_jit::layout::TABLE_SET => "Set",
                rockjumper_jit::layout::TABLE_WEAK_MAP => "WeakMap",
                _ => "WeakSet",
            },
            ObjectData::Internal(index) => match self.internals.get(index as usize) {
                // The typed arrays over a buffer that can be resized, length-tracking or not, are
                // called `Object`.
                Some(Internal::View(_) | Internal::OwnView(_))
                    if self
                        .view_slot(index)
                        .is_some_and(|view| view.kind != crate::heap::table::ElementKind::Raw) =>
                {
                    let Some(view) = self.view_slot(index) else {
                        return "Object";
                    };
                    if self
                        .buffer(view.buffer)
                        .is_some_and(|buffer| buffer.max_length.is_some())
                    {
                        "Object"
                    } else {
                        view.kind.name()
                    }
                }
                Some(Internal::Buffer(buffer)) if buffer.shared => "SharedArrayBuffer",
                Some(Internal::Buffer(_)) => "ArrayBuffer",
                _ => "Object",
            },
            _ => "Object",
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::Engine;
    use crate::heap::object::ObjectId;

    #[test]
    fn a_function_that_is_not_there_has_no_name() {
        // What a built-in entered with no native of its own running asks for.
        let mut engine = Engine::new();
        assert_eq!(engine.name_of_function(ObjectId::NONE), "");
    }
}
