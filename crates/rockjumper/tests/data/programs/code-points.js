// `codePointAt` at surrogate pairs and past the end, the body's answer agreeing with the engine's.
const text = "ab\u{1F600}c\uD800\uD800x\uDC00y\uD83D";
function scan(s) {
  let h = 0;
  for (let i = -2; i <= s.length + 1; i++) {
    const c = s.codePointAt(i);
    h = (h * 31 + (c === undefined ? 7 : c)) | 0;
  }
  return h;
}
function both(s) {
  let h = 0;
  for (let i = 0; i < s.length; i++) h = (h * 33 + s.charCodeAt(i) + s.codePointAt(i)) | 0;
  return h;
}
// A receiver that is not a string, an index that is not a whole number, and no index at all, each
// leaves the body's fast answer and takes the engine's.
const odd = [
  String.prototype.codePointAt.call(12345, 2),
  "hello".codePointAt(),
  "hello".codePointAt(1.7),
  "hello".codePointAt("2"),
  "hello".codePointAt(NaN),
  "hello".codePointAt(-0),
];
let total = 0;
for (let r = 0; r < 4000; r++) { total = (total + scan(text) + both(text)) | 0; }
print("code-points " + total + " " + odd.join(",") + " " + text.codePointAt(2).toString(16));
