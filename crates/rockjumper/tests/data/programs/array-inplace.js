// `reverse`, `fill` and `copyWithin` over dense arrays in place, and the specification's walk for
// holes, setters and frozen arrays.
const out = [];
const show = (v) => JSON.stringify(v, (k, x) => (typeof x === "bigint" ? x + "n" : x === undefined ? "<undefined>" : x));
const holes = (a) => { let h = ""; for (let i = 0; i < a.length; i++) h += i in a ? "." : "_"; return h; };
const attempt = (f) => { try { return f(); } catch (e) { return e.constructor.name; } };
for (let r = 0; r < 3000; r++) {
  const res = [];
  // reverse, every kind, odd and even lengths, empty and one element.
  const smi = [1, 2, 3, 4], odd = [1, 2, 3, 4, 5], dbl = [1.5, 2.5, 3.5], str = ["a", "b", "c", "d"];
  const mixed = [1, "x", 2.5, null, undefined, {}, [1], 7n], none = [], one = [9];
  for (const a of [smi, odd, dbl, str, mixed, none, one]) res.push(show(a.reverse()) + String(a.reverse().reverse() === a));
  // The result is the array itself, and its kind survives, a double still goes in after a smi run.
  const grown = [1, 2, 3]; grown.reverse(); grown.push(1.5); grown.unshift("s"); res.push(show(grown));
  const big = Array.from({ length: 100 }, (_, i) => i); big.reverse();
  res.push(big[0] + ":" + big[99] + ":" + big.length + ":" + big.indexOf(50) + ":" + show(big.slice(0, 3)));
  // Holes stay holes, an element on the prototype answers for one.
  const holey = [1, , 3, 4, , ]; holey.reverse(); res.push(show(holey) + holes(holey) + holey.length);
  Array.prototype[1] = "proto"; const underHoley = [0, , 2]; underHoley.reverse();
  res.push(show(underHoley) + holes(underHoley) + Object.keys(underHoley)); delete Array.prototype[1];
  const sparse = []; sparse[5] = "x"; sparse.length = 8; sparse.reverse(); res.push(Object.keys(sparse).join() + sparse.length);
  // Frozen, sealed, non-extensible, read-only and accessor elements.
  res.push(attempt(() => Object.freeze([1, 2, 3]).reverse()) + attempt(() => Object.freeze([1]).reverse()));
  const sealed = Object.seal([1, 2, 3]); sealed.reverse(); res.push(show(sealed));
  const fixed = Object.preventExtensions([1, 2, 3]); fixed.reverse(); res.push(show(fixed));
  const ro = [1, 2, 3]; Object.defineProperty(ro, 1, { value: 2, writable: false });
  res.push(attempt(() => ro.reverse()) + show(ro));
  let trace = [];
  const acc = [1, 2, 3]; Object.defineProperty(acc, 0, { get() { trace.push("get0"); return "g"; }, set(v) { trace.push("set0:" + v); }, configurable: true });
  acc.reverse(); res.push(show(acc) + trace.join());
  // A mapped `arguments` is the parameters, an array-like and a proxy are asked in order.
  res.push(show((function (a, b, c) { Array.prototype.reverse.call(arguments); return [a, b, c, arguments.length]; })(1, 2, 3)));
  res.push(show(Array.prototype.reverse.call({ 0: "a", 1: "b", 2: "c", length: 3 })));
  res.push(show(Array.prototype.reverse.call({ 0: "a", 2: "c", length: 3 })));
  const t = []; const px = new Proxy([1, 2, 3, 4], { get(o, k, rc) { t.push("get " + String(k)); return Reflect.get(o, k, rc); }, set(o, k, v, rc) { t.push("set " + String(k)); return Reflect.set(o, k, v, rc); }, has(o, k) { t.push("has " + String(k)); return Reflect.has(o, k); }, deleteProperty(o, k) { t.push("del " + String(k)); return Reflect.deleteProperty(o, k); } });
  px.reverse(); res.push(t.join(";"));
  res.push(show(Array.from(new Int8Array([1, 2, 3]).reverse())) + show(Array.from(new Float64Array([1.5, 2.5]).reverse())));
  class Sub extends Array {} const sub = Sub.from([1, 2, 3]); res.push(show(sub.reverse()) + (sub.reverse() instanceof Sub));
  // fill, every kind of value into every kind of run, ranges, negatives, and the idiom.
  res.push(show(new Array(5).fill(0)) + holes(new Array(5).fill(0)) + show(new Array(3).fill("s")) + show(new Array(3).fill()));
  const filled = [1, 2, 3, 4, 5]; filled.fill(9, 1, 3); res.push(show(filled));
  filled.fill(1.5, -2); res.push(show(filled)); filled.fill("s", 0, -3); res.push(show(filled));
  filled.fill({ k: 1 }, 4, 99); res.push(show(filled)); filled.fill(7, 3, 2); res.push(show(filled));
  res.push(show([1, 2, 3].fill(0, NaN, 2)) + show([1, 2, 3].fill(0, -Infinity, Infinity)) + show([1, 2, 3].fill(-0)) + Object.is([1].fill(-0)[0], -0));
  const widened = [1, 2, 3]; widened.fill(2.5); widened.push("p"); res.push(show(widened));
  const same = []; const f1 = same.fill(1); res.push(String(f1 === same) + show(same));
  const hole2 = [, , 1, , ]; hole2.fill(0, 1, 3); res.push(show(hole2) + holes(hole2));
  const short = [1, 2]; short.length = 5; short.fill(0); res.push(show(short) + holes(short) + short.length);
  const wide = []; wide.length = 100000; wide.fill(1, 99990); res.push(Object.keys(wide).length + ":" + wide[99999] + ":" + (wide[5] === undefined));
  const lengthy = new Array(1000).fill(3); res.push(lengthy.length + ":" + lengthy.reduce((x, y) => x + y, 0));
  // A setter on the prototype is run for the hole it covers, an element there is shadowed by an own
  // one.
  let log = [];
  Object.defineProperty(Array.prototype, 1, { set(v) { log.push("setter " + v); }, configurable: true });
  const covered = new Array(3).fill(7); res.push(show(covered) + holes(covered) + log.join()); delete Array.prototype[1];
  Array.prototype[2] = "proto"; const shadow = new Array(4).fill(0); res.push(show(shadow) + Object.keys(shadow)); delete Array.prototype[2];
  Object.defineProperty(Array.prototype, 0, { value: "ro", writable: false, configurable: true });
  res.push(attempt(() => new Array(2).fill(5)) + attempt(() => [1, 2].fill(5)));
  delete Array.prototype[0];
  // Frozen, sealed, non-extensible, read-only and accessor elements.
  res.push(attempt(() => Object.freeze([1, 2]).fill(0)) + attempt(() => Object.freeze([]).fill(0)));
  const sealed2 = Object.seal([1, 2]); sealed2.fill(4); res.push(show(sealed2));
  const fixed2 = Object.preventExtensions([1, , 3]); res.push(attempt(() => fixed2.fill(0)) + show(fixed2) + holes(fixed2));
  const fixed3 = Object.preventExtensions([1, 2, 3]); fixed3.fill(0); res.push(show(fixed3));
  const ro2 = [1, 2, 3]; Object.defineProperty(ro2, 2, { value: 3, writable: false });
  res.push(attempt(() => ro2.fill(0)) + show(ro2));
  const acc2 = [1, 2, 3]; log = []; Object.defineProperty(acc2, 1, { set(v) { log.push(v); }, get() { return "g"; }, configurable: true });
  acc2.fill(8); res.push(show(acc2) + log.join());
  // A mapped `arguments`, array-likes, a proxy, typed arrays, strings.
  res.push(show((function (a, b) { Array.prototype.fill.call(arguments, 5); return [a, b]; })(1, 2)));
  res.push(show(Array.prototype.fill.call({ length: 3 }, 1)) + show(Array.prototype.fill.call({ 0: "k", length: 2 }, 1, 1)));
  const t2 = []; const px2 = new Proxy([1, 2, 3], { set(o, k, v, rc) { t2.push("set " + String(k)); return Reflect.set(o, k, v, rc); } });
  px2.fill(0, 1); res.push(t2.join(";"));
  res.push(show(Array.from(new Uint8Array(3).fill(7, 1))) + attempt(() => Array.prototype.fill.call("ab", 1)));
  const fsub = Sub.from([1, 2, 3]); res.push(show(fsub.fill(0)) + (fsub.fill(1) instanceof Sub));
  // copyWithin, forwards, backwards, overlapping, negative, empty, to the end.
  for (const [target, start, end] of [[0, 3], [1, 0], [0, 2, 4], [2, 0, 3], [-2, 0], [0, -2], [1, 2, 3], [3, 0], [0, 0], [0, 4, 2], [1, 0, undefined]]) {
    res.push(show([1, 2, 3, 4, 5].copyWithin(target, start, end)));
  }
  const ccopy = [1.5, "b", { c: 1 }, null, 5]; res.push(show(ccopy.copyWithin(1, 3)) + String(ccopy.copyWithin(0, 1) === ccopy));
  const grown2 = [1, 2, 3, 4]; grown2.copyWithin(0, 2); grown2.push(0.5); res.push(show(grown2));
  const hcopy = [1, , 3, 4, ]; hcopy.copyWithin(0, 1); res.push(show(hcopy) + holes(hcopy));
  const hcopy2 = [1, 2, 3, , 5]; hcopy2.copyWithin(1, 3); res.push(show(hcopy2) + holes(hcopy2));
  Array.prototype[1] = "proto"; const pcopy = [0, , 2, 3]; pcopy.copyWithin(2, 0); res.push(show(pcopy) + holes(pcopy)); delete Array.prototype[1];
  res.push(attempt(() => Object.freeze([1, 2, 3]).copyWithin(0, 1)) + attempt(() => Object.freeze([1, 2, 3]).copyWithin(0, 5)));
  const scopy = Object.seal([1, 2, 3]); scopy.copyWithin(0, 1); res.push(show(scopy));
  const rcopy = [1, 2, 3]; Object.defineProperty(rcopy, 0, { value: 1, writable: false });
  res.push(attempt(() => rcopy.copyWithin(0, 1)) + show(rcopy));
  res.push(show((function (a, b, c) { Array.prototype.copyWithin.call(arguments, 0, 1); return [a, b, c]; })(1, 2, 3)));
  res.push(show(Array.prototype.copyWithin.call({ 0: "a", 1: "b", 2: "c", length: 3 }, 0, 1)));
  res.push(show(Array.from(new Int16Array([1, 2, 3, 4]).copyWithin(0, 2))));
  // An argument whose `valueOf` changes the array under the call, the indices were worked out
  // first.
  const mover = (change) => ({ valueOf() { change(); return 0; } });
  let w = [0, 1, 2, 3, 4, 5, 6, 7]; w.copyWithin(mover(() => { w.length = 3; }), 5); res.push(show(w) + w.length);
  w = [0, 1, 2, 3, 4, 5, 6, 7]; w.copyWithin(2, mover(() => { w.length = 3; })); res.push(show(w) + w.length);
  w = [0, 1, 2, 3, 4, 5, 6, 7]; w.copyWithin(0, 4, mover(() => { w.length = 6; })); res.push(show(w) + w.length);
  w = [0, 1, 2, 3, 4, 5, 6, 7]; w.copyWithin(1, mover(() => { w.length = 20; })); res.push(show(w) + w.length);
  w = [0, 1, 2, 3]; w.copyWithin(0, 1, mover(() => { w.length = 0; })); res.push(show(w) + w.length);
  w = [0, 1, 2, 3, 4, 5]; w.fill(9, mover(() => { w.length = 2; }), 5); res.push(show(w) + w.length + holes(w));
  w = [0, 1, 2, 3]; w.fill(9, 1, mover(() => { w.length = 10; })); res.push(show(w) + w.length);
  w = [0, 1, 2, 3, 4, 5]; w.fill(9, 0, mover(() => { w.length = 20; })); res.push(show(w) + w.length);
  w = [0, 1, 2, 3, 4, 5]; w.fill(9, mover(() => { w.length = 0; })); res.push(show(w) + w.length);
  w = [0, 1, 2, 3, 4, 5]; w.fill(mover(() => { w.length = 1; }), 0); res.push(show(w) + w.length);
  // The three together on one array, then read back in a loop the way a program does.
  const work = Array.from({ length: 16 }, (_, i) => i);
  work.reverse().fill(0, 4, 8).copyWithin(0, 12); work.reverse();
  let sum = 0; for (let i = 0; i < work.length; i++) sum += work[i] * (i + 1);
  res.push(show(work) + sum);
  if (r === 0 || r === 2999) out.push(res.join("\n"));
}
print(out.join("\n==\n"));
