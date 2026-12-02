// `==` and `!=` of strings compared as `===` at sites that met only strings, then other values.
let t = 0;
const mix = (v) => {
  let n;
  if (typeof v === "number") n = Math.round(v * 64) | 0;
  else if (v === undefined) n = 7;
  else if (v === null) n = 11;
  else if (typeof v === "boolean") n = v ? 13 : 17;
  else n = String(v).length * 7 + 3;
  t = (t * 31 + n) | 0;
};
const attempt = (f) => { try { mix(f()); } catch (e) { mix(e.constructor.name); } };

function isSeparator(c) { return c == " " || c == "\n" || c == "\x0d"; }
function notSeparator(c) { return c != " " && c != "\t"; }
function same(a, b) { return a == b; }
function differ(a, b) { return a != b; }
function branches(c) { if (c == "a") return 1; if (c == "bb") return 2; if (c != "ccc") return 3; return 4; }
function whole(s, ch) { let n = 0; for (let i = 0; i < s.length; i++) if (s[i] == ch) n++; return n; }
function chars(s, ch) { let n = 0; for (let i = 0; i < s.length; i++) if (s.charAt(i) == ch) n++; return n; }
function wide(c) { return c == "ሴ" || c == "é"; }

// Hot with strings only.
const text = "the quick brown fox\njumps over\x0d the lazy dog ".repeat(20);
for (let i = 0; i < 4000; i++) {
  const c = text[i % text.length];
  mix(isSeparator(c)); mix(notSeparator(c)); mix(same(c, " ")); mix(differ(c, "o")); mix(branches(c.repeat(1 + (i % 4))));
  mix(wide(i & 1 ? "ሴ" : "e")); mix(wide(String.fromCharCode(0xe9)));
  mix(same("ab" + (i & 3), "ab" + ((i >> 1) & 3))); mix(differ("x".repeat(i & 7), "x".repeat((i + 1) & 7)));
}
for (let i = 0; i < 300; i++) { mix(whole(text, " ")); mix(chars(text, "o")); mix(whole(text, "\n")); }
mix(same("", "")); mix(same("", " ")); mix(differ("é", "é"));
mix(same("a".repeat(2 ** 12) + "b", "a".repeat(2 ** 12) + "b"));

// Then what the site did not expect.
for (const v of [32, 0, 1, NaN, -0, null, undefined, true, false, 10n, 32n, Symbol("s"), [" "], ["", ""], [], {}, { toString() { return " "; } },
  { valueOf() { return 32; } }, { valueOf() { return " "; }, toString() { return "x"; } }, new String(" "), new String("o"), new Number(32), new Boolean(true), " ", "o", "32", "0", "1", "\n", "\x0d"]) {
  attempt(() => isSeparator(v)); attempt(() => notSeparator(v)); attempt(() => same(v, " ")); attempt(() => same(" ", v)); attempt(() => differ(v, "o")); attempt(() => branches(v));
  attempt(() => wide(v)); attempt(() => same(v, v)); attempt(() => differ(v, v));
}
attempt(() => same(Symbol("x"), "x"));
attempt(() => same({ valueOf() { throw new RangeError("v"); } }, "x"));
attempt(() => differ("x", { toString() { throw new TypeError("t"); } }));
// A comparison whose operands have effects, each evaluated once.
let reads = 0;
const holder = { get a() { reads++; return " "; }, get b() { reads += 10; return " "; } };
function sides(h) { return h.a == h.b; }
for (let i = 0; i < 3000; i++) mix(sides(holder));
mix(reads);
const odd = { get a() { reads++; return 32; }, get b() { reads += 10; return " "; } };
mix(sides(odd)); mix(reads);
// The site met strings only for a while, then numbers for good, and went back.
function flip(a, b) { return a == b; }
for (let i = 0; i < 3000; i++) mix(flip("k" + (i & 1), "k1"));
for (let i = 0; i < 3000; i++) mix(flip(i & 3, 2));
for (let i = 0; i < 3000; i++) mix(flip("k" + (i & 1), "k1"));
for (let i = 0; i < 100; i++) { mix(flip("7", 7)); mix(flip(7, "7")); mix(flip(null, undefined)); mix(flip({}, "[object Object]")); }

print(t);
