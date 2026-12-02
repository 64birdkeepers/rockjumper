// What typed array methods and constructors build into, untouched and under every override of
// species and prototype.
const out = [];
const attempt = (f) => { try { return f(); } catch (e) { return "!" + e.constructor.name; } };
const kinds = [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array, Uint32Array, Float32Array, Float64Array];
const bigs = [BigInt64Array, BigUint64Array];
const TypedArray = Object.getPrototypeOf(Int8Array);
const speciesOf = Object.getOwnPropertyDescriptor(TypedArray, Symbol.species);
const describe = (t) => {
  if (t === undefined || typeof t !== "object" || t === null) return String(t);
  const proto = Object.getPrototypeOf(t);
  return String(t.constructor && t.constructor.name) + "[" + Array.from(t, String).join(",") + "]/" + t.length + "/" + t.byteOffset + "/" + (t.buffer ? t.buffer.byteLength : "-") + "/" + String(proto && proto.constructor && proto.constructor.name);
};
const constBuffer = new ArrayBuffer(32);
const constView = new Uint8Array(constBuffer);
const constObject = { view: constView };
for (let r = 0; r < 3000; r++) {
  const res = [];
  // The ordinary case, every kind.
  for (const K of kinds) {
    const t = K.from([1, 2, 3, 4, 5, 6]);
    res.push(describe(t.slice(1, 4)) + describe(t.slice()) + describe(t.slice(-2)) + describe(t.slice(5, 2)) + describe(t.subarray(2)) + describe(t.subarray(1, -1)) + describe(t.subarray(4, 100)) + describe(t.subarray(-3, -1)));
    res.push(describe(t.map((x) => x * 2)) + describe(t.filter((x) => x % 2)) + describe(K.of(7, 8, 9)) + describe(K.from("123")) + describe(K.from({ length: 2, 0: 5, 1: 6 })) + describe(K.from(new Set([3, 4]), (x) => x + 1)));
    const sub = t.subarray(2, 5); sub[0] = 99; res.push(describe(t) + describe(sub));
  }
  for (const K of bigs) {
    const t = K.from([1n, 2n, 3n, 4n]);
    res.push(describe(t.slice(1, 3)) + describe(t.subarray(1)) + describe(t.map((x) => x + 1n)) + describe(K.of(5n, 6n)) + attempt(() => K.of(1)) + attempt(() => K.from([1, 2])));
  }
  // Sizes that are not what they ask for.
  const big = new Float64Array(5);
  res.push(describe(big.slice(0, 0)) + describe(big.subarray(5)) + describe(big.subarray(3, 1)) + describe(new Uint8Array(0).slice()) + describe(new Uint8Array(0).subarray(0)));
  // Species, the constructor of the instance, of the prototype, of `%TypedArray%`.
  class Sub extends Uint8Array {}
  class Sub2 extends Float64Array { static get [Symbol.species]() { return Uint8Array; } }
  const s = Sub.from([1, 2, 3]);
  res.push(describe(s) + describe(s.slice(1)) + describe(s.subarray(1)) + describe(s.map((x) => x)) + describe(s.filter((x) => x > 1)) + describe(Sub.of(4, 5)) + describe(Sub.from([6, 7])));
  const s2 = Sub2.from([1.5, 2.5]);
  res.push(describe(s2) + describe(s2.slice()) + describe(s2.subarray(1)) + describe(s2.map((x) => x * 2)));
  const own = new Int16Array([1, 2, 3]); own.constructor = Uint8Array; res.push(describe(own.slice(1)) + describe(own.subarray(1)));
  const ownNull = new Int16Array([1, 2, 3]); ownNull.constructor = undefined; res.push(describe(ownNull.slice(1)) + describe(ownNull.map((x) => x)));
  const ownBad = new Int16Array([1, 2, 3]); ownBad.constructor = 5; res.push(attempt(() => describe(ownBad.slice(1))));
  const ownNotCtor = new Int16Array([1, 2, 3]); ownNotCtor.constructor = { [Symbol.species]: 5 }; res.push(attempt(() => describe(ownNotCtor.slice(1))));
  const ownSpecies = new Int16Array([1, 2, 3]); ownSpecies.constructor = { [Symbol.species]: Float32Array }; res.push(describe(ownSpecies.slice(1)) + attempt(() => describe(ownSpecies.subarray(1))) + attempt(() => describe(ownSpecies.subarray(2))));
  const ownNullSpecies = new Int16Array([1, 2, 3]); ownNullSpecies.constructor = { [Symbol.species]: null }; res.push(describe(ownNullSpecies.slice(1)));
  // The prototype's constructor, the constructor's species, `%TypedArray%`'s, put right again.
  const keep = Object.getOwnPropertyDescriptor(Int16Array.prototype, "constructor");
  Object.defineProperty(Int16Array.prototype, "constructor", { value: Uint8Array, configurable: true, writable: true });
  res.push(describe(new Int16Array([1, 2, 3]).slice(1)) + describe(new Int16Array([1, 2, 3]).subarray(2)));
  Object.defineProperty(Int16Array.prototype, "constructor", keep);
  res.push(describe(new Int16Array([1, 2, 3]).slice(1)));
  Object.defineProperty(Int16Array, Symbol.species, { value: Float32Array, configurable: true });
  res.push(describe(new Int16Array([1, 2, 3]).slice(1)) + describe(new Int16Array([1, 2, 3]).filter((x) => x > 1)));
  delete Int16Array[Symbol.species];
  res.push(describe(new Int16Array([1, 2, 3]).slice(1)));
  Object.defineProperty(TypedArray, Symbol.species, { get() { return Uint8Array; }, configurable: true });
  res.push(describe(new Int32Array([1, 2, 3]).slice(1)) + describe(new Float64Array([1, 2]).subarray(1)) + describe(new Int16Array([300, 2]).map((x) => x)));
  Object.defineProperty(TypedArray, Symbol.species, speciesOf);
  res.push(describe(new Int32Array([1, 2, 3]).slice(1)) + describe(new Int32Array([1, 2, 3]).subarray(1)));
  const protoKeep = Object.getPrototypeOf(Float32Array);
  Object.setPrototypeOf(Float32Array, Function.prototype); res.push(attempt(() => describe(new Float32Array([1, 2]).slice(1))) + attempt(() => describe(new Float32Array([1, 2]).subarray(1))));
  Object.setPrototypeOf(Float32Array, protoKeep); res.push(describe(new Float32Array([1, 2]).slice(1)));
  const reproto = new Uint16Array([1, 2, 3]); Object.setPrototypeOf(reproto, Uint8Array.prototype); res.push(describe(reproto.slice(1)));
  const reproto2 = new Uint16Array([1, 2, 3]); Object.setPrototypeOf(reproto2, Object.create(Uint16Array.prototype)); res.push(describe(reproto2.slice(1)));
  // A species that hands back something it should not.
  const bad = (make) => { const t = new Int8Array([1, 2, 3]); t.constructor = { [Symbol.species]: make }; return t; };
  res.push(attempt(() => describe(bad(function () { return new Int8Array(10); }).slice(0, 2))) + attempt(() => describe(bad(function () { return new Int8Array(1); }).slice(0, 2))) + attempt(() => describe(bad(function () { return {}; }).slice(0, 2))) + attempt(() => describe(bad(function () { return new BigInt64Array(4); }).slice(0, 2))) + attempt(() => describe(bad(function () { return new Int8Array(4); }).subarray(0, 2))) + attempt(() => describe(bad(function () { return [1, 2]; }).map((x) => x))));
  // Detached and resizable buffers.
  const detach = new Uint8Array([1, 2, 3, 4]); detach.buffer.transfer();
  res.push(attempt(() => describe(detach.slice())) + attempt(() => describe(detach.subarray(1))) + attempt(() => String(detach.length)) + attempt(() => describe(detach.map((x) => x))));
  const rab = new ArrayBuffer(8, { maxByteLength: 16 }); const tracking = new Uint8Array(rab), fixed = new Uint8Array(rab, 0, 4), offset = new Uint8Array(rab, 2);
  const mark = (t) => describe(t.subarray(1)) + describe(t.slice(1));
  res.push(mark(tracking) + mark(fixed) + mark(offset));
  rab.resize(12); const grown = tracking.subarray(2); res.push(describe(grown) + describe(tracking.slice(2)));
  rab.resize(16); res.push(describe(grown) + grown.length + describe(fixed.subarray(2)) + offset.length);
  rab.resize(3); res.push(describe(grown) + grown.length + attempt(() => describe(fixed.subarray(1))) + attempt(() => describe(fixed.slice(1))) + attempt(() => describe(offset.subarray(0))) + tracking.length + fixed.length + offset.length);
  const sab = new SharedArrayBuffer(8); const shared = new Int16Array(sab); shared[1] = 5; res.push(describe(shared.subarray(1)) + describe(shared.slice(0, 2)) + (shared.subarray(1).buffer === sab));
  // A callback that changes what the array is made of while it maps.
  const moving = new Uint8Array([1, 2, 3, 4]); res.push(describe(moving.map((x, i) => { if (i === 1) Object.setPrototypeOf(moving, Object.create(Uint8Array.prototype)); return x * 2; })));
  // `from` and `of` with something other than the intrinsic.
  function Make(n) { return new Uint8Array(n + 2); }
  res.push(attempt(() => describe(TypedArray.of.call(Make, 1, 2))) + attempt(() => describe(TypedArray.from.call(Make, [1, 2, 3]))) + attempt(() => describe(Float64Array.of.call(Uint8Array, 1.5, 300))) + attempt(() => describe(Uint8Array.from.call(Float32Array, [1.5, 2.5], (x) => x * 2))));
  res.push(attempt(() => TypedArray.of.call(function () { return new Uint8Array(1); }, 1, 2)) + attempt(() => TypedArray.from.call({}, [1])) + attempt(() => TypedArray.of.call(undefined, 1)) + attempt(() => TypedArray.from.call(Array, [1])) + attempt(() => describe(Uint8Array.from([1, 2], 5))));
  res.push(attempt(() => describe(Uint8Array.from([1, 2, 3], function (x, i) { return x * 10 + i + (this === undefined ? 0 : this.k); }, { k: 100 }))) + attempt(() => describe(Uint8Array.from([1, 2, 3], (x) => { if (x === 2) throw new RangeError("stop"); return x; }))));
  res.push(describe(Uint8Array.from({ length: 3 })) + describe(Uint8Array.from([])) + describe(Uint8Array.from(new Uint16Array([300, 2]))) + describe(Float32Array.from(new Map([[1, 2]]).keys())) + describe(Uint8Array.from((function* () { yield 1; yield 2; })())) + describe(Uint8Array.from("abc")) + attempt(() => describe(Uint8Array.from(null))) + attempt(() => describe(Uint8Array.from(5))));
  res.push(describe(Uint8Array.of()) + describe(Float64Array.of(NaN, -0, Infinity)) + describe(Uint8ClampedArray.of(300, -5, 1.5, 2.5)) + attempt(() => describe(Uint8Array.of({ valueOf() { throw new SyntaxError("v"); } }))));
  const detaching = (K) => K.from([1, 2, 3], (x, i) => { if (i === 0) detachMe(); return x; });
  let detachMe = () => {}; const holder = []; res.push(describe(Uint8Array.from([1, 2, 3], (x, i) => { holder.push(i); return x + 1; })) + holder.length);
  // `from` over an array whose iteration was changed.
  const iterated = [1, 2, 3]; iterated[Symbol.iterator] = function* () { yield 9; yield 8; }; res.push(describe(Uint8Array.from(iterated)));
  const accessors = { length: 2, get 0() { return 4; }, get 1() { return 5; } }; res.push(describe(Uint8Array.from(accessors)));
  // `new` with a `new.target` that is not the constructor.
  function F() {} F.prototype = { marker: "F" };
  const viaF = Reflect.construct(Uint8Array, [3], F); res.push(describe(viaF).replace("Object", "F?") + viaF.marker + (Object.getPrototypeOf(viaF) === F.prototype));
  function G() {} G.prototype = 3; const viaG = Reflect.construct(Uint8Array, [2], G); res.push((Object.getPrototypeOf(viaG) === Uint8Array.prototype) + describe(viaG));
  const bound = F.bind(null); res.push(attempt(() => Object.getPrototypeOf(Reflect.construct(Uint8Array, [1], bound)) === F.prototype));
  let reads = 0; const prox = new Proxy(function () {}, { get(t, k) { if (k === "prototype") { reads++; return { marker: "P" }; } return t[k]; } });
  res.push(attempt(() => Reflect.construct(Uint8Array, [1], prox).marker) + reads);
  const lazy = function () {}; res.push(Object.getPrototypeOf(Reflect.construct(Uint8Array, [1], lazy)) === lazy.prototype);
  const arrowLike = async function () {}; res.push(attempt(() => Object.getPrototypeOf(Reflect.construct(Uint8Array, [1], arrowLike)) === Uint8Array.prototype));
  function* gen() {} res.push(attempt(() => Object.getPrototypeOf(Reflect.construct(Map, [], gen)) === gen.prototype));
  class Derived extends Map { constructor() { super([[1, 2]]); } } res.push(new Derived().size + (Object.getPrototypeOf(new Derived()) === Derived.prototype));
  class DerivedArray extends Array {} class DerivedErr extends TypeError {} class DerivedBuf extends ArrayBuffer {} class DerivedDate extends Date {} class DerivedPromise extends Promise {} class DerivedRe extends RegExp {} class DerivedSet extends Set {} class DerivedDV extends DataView {}
  res.push([new DerivedArray(3).length, new DerivedErr("x") instanceof DerivedErr, new DerivedBuf(4).byteLength, new DerivedDate(0) instanceof DerivedDate, new DerivedPromise(() => {}) instanceof DerivedPromise, new DerivedRe("a") instanceof DerivedRe, new DerivedSet([1]).size, new DerivedDV(new ArrayBuffer(2)) instanceof DerivedDV].join());
  const frozenProto = function () {}; Object.freeze(frozenProto); res.push(Object.getPrototypeOf(Reflect.construct(Uint8Array, [1], frozenProto)) === frozenProto.prototype);
  const swapped = function () {}; const first = swapped.prototype; swapped.prototype = { z: 1 }; res.push(Reflect.construct(Uint8Array, [1], swapped).z + String(Object.getPrototypeOf(Reflect.construct(Uint8Array, [1], swapped)) === first));
  // A typed array's `length` through a closure's constant and through everything else.
  const lengths = [constView.length, constObject.view.length, new Float32Array(3).length, new Uint8Array(constBuffer, 4, 5).length, [1, 2].length, { length: 7 }.length, "abcd".length];
  const getter = { get length() { return 11; } }; lengths.push(getter.length);
  class WithLength extends Uint8Array { get length() { return 99; } } lengths.push(new WithLength(2).length);
  const redefined = new Uint8Array(4); Object.defineProperty(redefined, "length", { value: 42 }); lengths.push(redefined.length);
  const view = new Uint8Array(constBuffer); const total = () => view.length + view.byteLength + view.length; lengths.push(total());
  const swapProto = new Uint8Array(6); lengths.push(swapProto.length); Object.setPrototypeOf(swapProto, { get length() { return -1; } }); lengths.push(swapProto.length);
  const resizing = new ArrayBuffer(4, { maxByteLength: 8 }); const watch = new Uint8Array(resizing); const readWatch = () => watch.length; lengths.push(readWatch()); resizing.resize(8); lengths.push(readWatch()); resizing.resize(1); lengths.push(readWatch());
  const gone = new Uint8Array(4); const readGone = () => gone.length; lengths.push(readGone()); gone.buffer.transfer(); lengths.push(readGone());
  res.push(lengths.join());
  if (r === 0 || r === 2999) out.push(res.join("\n"));
}
print(out.join("\n==\n"));
