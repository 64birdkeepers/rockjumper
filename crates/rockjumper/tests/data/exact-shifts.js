// Division by powers of two compiled as shifts behind a low-bit test, and oddballs cut to
// thirty-two bits, each warmed then broken.
const chrsz = 8;
function units(str) {
  let sum = 0;
  for (let i = 0; i < str.length * chrsz; i += chrsz) sum = (sum * 31 + str.charCodeAt(i / chrsz)) | 0;
  return sum;
}
function sixteenths(str) {
  let sum = 0;
  for (let i = 0; i < str.length * 16; i += 16) sum = (sum * 31 + str.charCodeAt(i / 16)) | 0;
  return sum;
}
function at(str, i) { return str.charCodeAt(i / 4); }
function cut(xs, k) {
  let s = 0;
  for (let i = 0; i < xs.length + 4; i++) s = (s + (xs[i + k] | 0)) | 0;
  return s;
}
const text = "the quick brown fox jumps over the lazy dog".repeat(8);
let out = [];
for (let round = 0; round < 300; round++) out[0] = units(text) ^ sixteenths(text.slice(1));
// An exact quotient, then a fraction (NaN from charCodeAt), a negative, a large one.
for (let round = 0; round < 3000; round++) out[1] = at(text, (round % 40) * 4);
out.push(String(at(text, 6)), String(at(text, -8)), String(at(text, 1 << 30)), at(text, 12));
const ints = [];
for (let i = 0; i < 64; i++) ints.push(i * 2654435761 % 4294967296 | 0);
for (let round = 0; round < 300; round++) out[2] = cut(ints, round % 3);
const mixed = [1, 2.75, -3.5, 4294967296 + 5, -2147483649, NaN, Infinity, undefined, null, true, false, , 7];
out.push(cut(mixed, 0), cut(mixed, 1));
const oddballs = [true, true, false, null, undefined, 3];
out.push(cut(oddballs, 0));
const exactShiftsResult = out.join(",");
