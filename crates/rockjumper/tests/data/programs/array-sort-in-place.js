// `Array.prototype.sort` in place over packed runs, and comparators that change the array, holes,
// array-likes, frozen arrays and NaN.
const out = [];
const show = (a) => JSON.stringify(a) + ":" + a.length + ":" + Object.keys(a).join(".");
for (let r = 0; r < 1000; r++) {
  const res = [];
  res.push(show([5, 1, 4, 2, 3].sort((a, b) => a - b)));
  res.push(show([10, 9, 1, 100].sort()));
  res.push(show([3, undefined, 1, undefined, 2].sort((a, b) => a - b)));
  res.push(show([3, , 1, , 2].sort((a, b) => a - b)));
  res.push(show(["b", "a", "c"].sort((a, b) => (a < b ? -1 : a > b ? 1 : 0))));
  const stable = [{ k: 1, v: "a" }, { k: 0, v: "b" }, { k: 1, v: "c" }, { k: 0, v: "d" }];
  res.push(stable.sort((a, b) => a.k - b.k).map((x) => x.v).join(""));
  const shrinking = [5, 4, 3, 2, 1]; res.push(show(shrinking.sort((a, b) => { shrinking.length = 3; return a - b; })));
  const growing = [3, 1, 2]; res.push(show(growing.sort((a, b) => { if (growing.length < 6) growing.push(9); return a - b; })));
  const holing = [3, 1, 2, 5]; res.push(show(holing.sort((a, b) => { delete holing[1]; return a - b; })));
  const like = { length: 3, 0: "z", 1: "x", 2: "y" }; Array.prototype.sort.call(like); res.push(JSON.stringify(like));
  res.push(show([2.5, 1, NaN, -0, 0].sort((a, b) => a - b)));
  try { Object.freeze([2, 1]).sort(); res.push("no throw"); } catch (e) { res.push(e.constructor.name); }
  res.push(show([1, 2, 3].sort(() => NaN)));
  if (r === 0 || r === 999) out.push(res.join(" | "));
}
print(out.join("\n"));
