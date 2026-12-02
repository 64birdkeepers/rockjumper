// `Array.prototype.concat` over plain runs and every case the specification's walk must take.
const out = [];
const show = (a) => JSON.stringify(a) + ":" + a.length + ":" + Object.keys(a).length;
for (let r = 0; r < 2000; r++) {
  const res = [];
  res.push(show([1, 2].concat([3, 4], 5, "x", [[6]], [])));
  res.push(show([1.5].concat([2], [NaN, -0])));
  res.push(show([].concat([], [])));
  res.push(show([1, , 3].concat([4])));
  const spreadOff = [7, 8]; spreadOff[Symbol.isConcatSpreadable] = false; res.push(show([0].concat(spreadOff)));
  const arrayLike = { length: 2, 0: "a", 1: "b", [Symbol.isConcatSpreadable]: true }; res.push(show([0].concat(arrayLike)));
  class Sub extends Array {} const sub = Sub.from([1, 2]); const joined = sub.concat([3]); res.push(show(joined) + (joined instanceof Sub));
  const mixed = [{ a: 1 }, null, undefined].concat([true], 3n); res.push(String(mixed) + ":" + mixed.length + ":" + typeof mixed[4]);
  res.push(show([1, 2].concat(new Uint8Array([9, 9]))));
  if (r === 0 || r === 1999) out.push(res.join(" | "));
}
Array.prototype[Symbol.isConcatSpreadable] = false;
out.push(show([1].concat([2])));
delete Array.prototype[Symbol.isConcatSpreadable];
Object.prototype[Symbol.isConcatSpreadable] = true;
out.push(show([1].concat([2], { length: 1, 0: "z" })));
delete Object.prototype[Symbol.isConcatSpreadable];
out.push(show([1].concat([2])));
print(out.join("\n"));
