// Two strings joined in compiled code (`RuntimeCall::JoinStrings`) and the bet's edges, numbers,
// ropes and empty operands.
function join(a, b) { return a + b; }
function words(n) {
  const parts = ["ab", "", "cdefghijklmnopq", "x", "longer than fifteen units", "été", "日本"];
  let out = 0, text = "";
  for (let i = 0; i < n; i++) {
    const s = join(parts[i % parts.length], parts[(i * 3 + 1) % parts.length]);
    out = (out * 31 + s.length + s.charCodeAt(s.length >> 1 || 0)) | 0;
    if (i % 97 === 0) text = join(text, s);
  }
  return out + ":" + text.length + ":" + text.slice(0, 40);
}
function chars(s) {
  let joined = "";
  for (let i = 0; i < s.length; i++) joined = joined + s.charAt(i) + s[s.length - 1 - i];
  return joined;
}
function mixed(n) {
  let out = "";
  for (let i = 0; i < n; i++) out = join(String(i % 10), "-") + (i < n - 3 ? "" : join(i, 1));
  return out;
}
let answer = words(50000) + "|" + chars("abcdefghijklmnopqrstuvwxyz0123456789").length + "|" + chars("short") + "|" + mixed(3000);
let big = "x";
for (let i = 0; i < 28; i++) big = big + big;
try {
  for (let i = 0; i < 8; i++) big = join(big, big);
  answer += "|no error";
} catch (e) {
  answer += "|" + (e instanceof RangeError);
}
print(answer);
