// Built-ins called through a shim that allocates nothing, runs no JavaScript, enters no realm and
// roots nothing.
function t(a, b) { if (String(a) !== String(b)) { print("WRONG " + a + " vs " + b); wrong++; } }
var wrong = 0;
function run() {
  const s = "abcabc";
  t(s.indexOf("c"), 2); t(s.indexOf("z"), -1); t(s.indexOf(""), 0);
  t(s.indexOf("abc"), 0); t(s.includes("bc"), true); t(s.includes("zz"), false);
  t(s.includes(""), true);
  t("".indexOf(""), 0); t("".indexOf("a"), -1); t("".includes(""), true);
  // a rope, built by concatenation, so the intrinsic must decline and the built-in answer
  let rope = "a"; for (let i = 0; i < 12; i++) rope = rope + rope;
  t(rope.indexOf("aa"), 0); t(rope.includes("b"), false);
  // not a string receiver, and not a string needle
  t((12345).toString().indexOf("3"), 2);
  t(s.indexOf(3), -1);
  t("a3b".indexOf(3), 1);
  // a position argument keeps the ordinary path
  t(s.indexOf("a", 1), 3);
  t(s.includes("a", 4), false);
  // includes with a regexp must throw
  let threw = false; try { s.includes(/a/); } catch (e) { threw = e instanceof TypeError; }
  t(threw, true);
  return wrong;
}
for (var k = 0; k < 4000; k++) run();
print(wrong === 0 ? "semantics ok" : "semantics WRONG " + wrong);
