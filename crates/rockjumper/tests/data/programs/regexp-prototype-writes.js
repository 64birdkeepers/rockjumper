// `RegExp.prototype`'s `exec` and flag getters replaced and restored while searches run, each
// replacement heard.
const re = /b/g;
const original = RegExp.prototype.exec;
let calls = 0;
const patched = function (s) { calls++; return original.call(this, s); };
function search() { re.lastIndex = 0; return "abcb".replace(re, "x").length + (re.test("zzbz") ? 1 : 0) + "abab".match(/a/g).length; }
function setExec(f) { RegExp.prototype.exec = f; }
let acc = 0;
for (let i = 0; i < 3000; i++) {
  acc += search();
  if (i % 3 === 0) setExec(patched);
  acc += search();
  if (i % 3 === 0) setExec(original);
  if (i === 1500) Object.defineProperty(RegExp.prototype, "global", { get() { calls += 2; return true; }, configurable: true });
}
print(acc, calls);
