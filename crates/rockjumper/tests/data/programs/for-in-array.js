// `for…in` over arrays walking their indices, and own names, symbols, inherited elements, holes,
// sparse arrays and mutation in the body.
const out = [];
const walk = (subject) => { const seen = []; for (const k in subject) seen.push(typeof k + ":" + k); return seen.join(","); };
const walkWith = (subject, body) => { const seen = []; for (const k in subject) { seen.push(k); body(k); } return seen.join(","); };
for (let r = 0; r < 3000; r++) {
  const res = [];
  const a4 = [10, 20, 30, 40];
  res.push(walk([]) + "|" + walk([7]) + "|" + walk(a4) + "|" + walk(Array.from({ length: 12 }, (_, i) => i)));
  // Values read through the name, the name used as a key, as a number.
  let sum = 0, text = ""; for (const k in a4) { sum += a4[k]; text += k + (k * 2) + (+k + 1); } res.push(sum + text);
  // A name of the array's own, a symbol, a non-enumerable name.
  const named = [1, 2]; named.tag = "t"; named[Symbol("s")] = 1; Object.defineProperty(named, "hidden", { value: 1 });
  res.push(walk(named));
  const symbolic = [1, 2]; symbolic[Symbol.iterator] = 1; res.push(walk(symbolic));
  // Holes, an index past the run, a sparse array.
  res.push(walk([1, , 3, , 5]) + "|" + walk([, , ]) + "|" + walk(new Array(5)) + "|" + walk(Object.assign([], { 3: "x" })));
  const shortRun = [1, 2]; shortRun.length = 6; res.push(walk(shortRun));
  const sparse = []; sparse[100000] = 1; sparse[5] = 2; res.push(walk(sparse));
  // A prototype with an element, with an enumerable name, with a name hidden by one.
  Array.prototype[1] = "proto"; res.push(walk([0, , 2]) + "|" + walk([0, 1, 2])); delete Array.prototype[1];
  Array.prototype.extra = 1; res.push(walk([5, 6])); delete Array.prototype.extra;
  Object.prototype.viaObject = 1; res.push(walk([5, 6]) + "|" + walk({ own: 1 })); delete Object.prototype.viaObject;
  Object.defineProperty(Array.prototype, "hid", { value: 1, enumerable: false, configurable: true });
  Object.prototype.hid = 2; res.push(walk([5])); delete Array.prototype.hid; res.push(walk([5])); delete Object.prototype.hid;
  Object.defineProperty(Array.prototype, "later", { value: 1, enumerable: true, configurable: true });
  res.push(walk([5])); delete Array.prototype.later; res.push(walk([5]));
  const nullProto = Object.setPrototypeOf([1, 2], null); res.push(walk(nullProto));
  const objProto = Object.setPrototypeOf([1, 2], { inherited: 1, 0: "shadowed" }); res.push(walk(objProto));
  class Sub extends Array { constructor(...x) { super(...x); this.tag = 1; } } class Plain extends Array {}
  res.push(walk(Sub.of(1, 2)) + "|" + walk(Plain.of(1, 2)));
  // The body changes the array under the walk.
  const del = [1, 2, 3, 4]; res.push(walkWith(del, (k) => { if (k === "0") delete del[2]; }));
  const add = [1, 2, 3]; res.push(walkWith(add, (k) => { if (k === "0") { add.push(4); add[10] = 5; } }));
  const cut = [1, 2, 3, 4]; res.push(walkWith(cut, (k) => { if (k === "1") cut.length = 1; }));
  const regrow = [1, 2, 3, 4]; res.push(walkWith(regrow, (k) => { if (k === "1") { regrow.length = 1; regrow.length = 4; } }));
  const swap = [1, 2, 3]; res.push(walkWith(swap, (k) => { if (k === "0") { swap.shift(); } }));
  const named2 = [1, 2, 3]; res.push(walkWith(named2, (k) => { if (k === "0") named2.late = 1; }));
  const proto2 = [1, 2, 3]; res.push(walkWith(proto2, (k) => { if (k === "0") Array.prototype.late2 = 1; }) + "|" + walk(proto2)); delete Array.prototype.late2;
  const frozen = [1, 2, 3]; res.push(walkWith(frozen, (k) => { if (k === "0") Object.freeze(frozen); }));
  const holed = [1, 2, 3]; res.push(walkWith(holed, (k) => { if (k === "0") { delete holed[1]; Array.prototype[1] = "p"; } }) ); delete Array.prototype[1];
  // Control flow, break, continue, labels, a walk inside a walk over the same array, and a member
  // as the variable.
  let broke = ""; for (const k in a4) { if (k === "2") break; broke += k; } res.push(broke);
  let nested = ""; for (const i in a4) for (const j in a4) { if (j > i) continue; nested += i + j + ";"; } res.push(nested);
  let labeled = ""; outer: for (const i in a4) { for (const j in a4) { if (j === "1") continue outer; labeled += i + j; } } res.push(labeled);
  const target = {}; for (target.k in a4); res.push(target.k + typeof target.k);
  let leaked; for (var vk in a4); leaked = vk; res.push(leaked);
  // Every other kind of subject.
  res.push(walk("abc") + "|" + walk(new String("ab")) + "|" + walk(new Uint8Array(3)) + "|" + walk((function () { return arguments; })(1, 2)));
  res.push(walk(null) + "|" + walk(undefined) + "|" + walk(5) + "|" + walk(true) + "|" + walk({ 2: 1, 1: 1, b: 1, a: 1 }));
  // The order a proxy's traps are asked in is the engine's to choose, what the walk gives is not.
  const trace = []; const proxy = new Proxy([1, 2], { ownKeys(t) { trace.push("ownKeys"); return Reflect.ownKeys(t); }, getOwnPropertyDescriptor(t, k) { trace.push("gopd"); return Reflect.getOwnPropertyDescriptor(t, k); } });
  res.push(walk(proxy) + "|" + (trace[0] === "ownKeys"));
  // A generator suspended in the middle of one, resumed after the array was changed, an async
  // function too.
  function* gen(array) { for (const k in array) yield k; }
  const g1 = [1, 2, 3, 4], it = gen(g1), firsts = [it.next().value]; g1.length = 3; firsts.push(it.next().value); delete g1[2]; firsts.push(it.next().done); res.push(firsts.join());
  res.push([...gen([5, 6, 7])].join() + "|" + [...gen(Object.assign([1], { x: 1 }))].join());
  let asyncSeen = ""; (async () => { for (const k in [1, 2, 3]) { await null; asyncSeen += k; } })(); res.push(asyncSeen);
  // Every name is a string that is the same as the one a program writes.
  const names = []; for (const k in a4) names.push(k); res.push(String(names[3] === "3") + String(names[0] === "0") + names.map((k) => k.length).join(""));
  // Enough indices that the text of the larger ones is not a small number.
  const wide = new Array(300).fill(0); let last = ""; let count = 0; for (const k in wide) { last = k; count++; } res.push(last + ":" + count);
  if (r === 0 || r === 2999) out.push(res.join("\n"));
}
print(out.join("\n==\n"));
