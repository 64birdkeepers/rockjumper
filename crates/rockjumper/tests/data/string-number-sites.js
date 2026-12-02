// Bitwise operators and loose equalities met with strings beside numbers, each string read as its
// number in compiled code, and an object, a symbol and a bigint at those sites afterwards.
function bits(p) { return [p | 0, p & 7, p ^ 1, p << 2, p >> 1, p >>> 0, 3 | p].join(); }
function eq(p, n) { return [(p | 0) == p, n == p, p != n, p == n].join(); }
function loose(k, s) { return (k | 0) == s; }
function looser(x, s) { return x * 1 != s; }
function dropped(p) { p >>> 0; p ^ 1; return 1; }
function around(p, o) { const before = o.a; const x = p | 0; return before + ':' + (o.a + x); }
function hash(text) { let h = 0; for (let i = 0; i < text.length; i++) h = (h * 31 + text.charCodeAt(i)) | 0; return h; }
const strings = ['0', '1', '42', '007', '123456789', '1234567890', '4294967296', '-5', ' 12 ', '', '0x1f', '1e3', '1.5', 'abc', 'NaN', 'Infinity', '-0', '\t7\n', '99999999999999999999'];
const held = { a: 1 };
const seen = new Set();
for (let i = 0; i < 300; i++) {
    const row = [];
    for (const s of strings) row.push(bits(s), eq(s, 7), eq(s, 0), loose(i & 1, s), loose(NaN, s), looser(i & 1 ? 2.5 : 7, s), dropped(s), around(s, held));
    seen.add(row.join(';'));
}
let calls = 0;
const counted = { valueOf() { calls++; return 9; } };
// A conversion that runs a program which changes what the code read before it.
const redefining = { valueOf() { Object.defineProperty(held, 'a', { get() { return 100; } }); return 2; } };
const after = [around(redefining, held), bits(counted), eq(counted, 9), loose(9, counted), looser(9, counted), dropped(counted), calls];
for (const o of [5, 2.5, true, null, undefined, [3], '8']) after.push(bits(o), eq(o, 9), loose(3, o), looser(3, o));
for (const bad of [Symbol(), 1n]) {
    try { after.push(bits(bad)); } catch (e) { after.push(e.constructor.name); }
    try { after.push(eq(bad, 1)); } catch (e) { after.push(e.constructor.name); }
    try { after.push(loose(1, bad), looser(1, bad)); } catch (e) { after.push(e.constructor.name); }
}
const stringNumberSitesResult = seen.size + ' ' + [...seen].map(hash).join() + ' ' + after.join(';');
