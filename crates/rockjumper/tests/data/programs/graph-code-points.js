// `codePointAt` in compiled code over narrow and wide strings, surrogates and edges, and
// `Array.isArray` of all kinds.
function points(s) { let h = 0; for (let i = -1; i <= s.length; i++) { const c = s.codePointAt(i); h = (h * 31 + (c === undefined ? 7 : c)) | 0; } return h; }
function arrays(xs) { let n = 0; for (const x of xs) if (Array.isArray(x)) n++; return n; }
const texts = ["plain ascii text", "grüße \u{1F600} and \u{1F4A9}", "\uD800 lone \uDC00 halves \uD83D", "\u{1F600}"];
const things = [[], [1], {}, "a", 1, null, undefined, new Proxy([], {}), new Proxy({}, {}), new Array(3)];
let t = 0;
for (let r = 0; r < 5000; r++) { for (const s of texts) t = (t + points(s)) | 0; t += arrays(things); }
print(t);
