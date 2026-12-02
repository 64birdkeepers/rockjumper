// One read site over many layouts (`Op::LoadMegamorphic`), and every answer a table entry gives,
// primitives included.
function Base() {}
Base.prototype.shared = 5;
Object.defineProperty(Base.prototype, "got", { get() { return this.a === undefined ? 1 : 2; } });
const kinds = [];
for (let k = 0; k < 24; k++) {
  const o = new Base();
  o.a = k;
  if (k & 1) o.b = k * 2;
  if (k & 2) o.c = k * 3;
  if (k & 4) { o.d = k; o.e = k + 1; o.f = k + 2; }
  o["x" + k] = k;
  kinds.push(o);
}
const names = ["a", "b", "c", "d", "e", "f", "shared", "missing", "got"];
function readA(o) { return o.a; }
function readF(o) { return o.f; }
function readShared(o) { return o.shared; }
function readMissing(o) { return o.missing; }
function readGot(o) { return o.got; }
function readLength(o) { return o.length; }
function keyed(o, k) { return o[k]; }
let sum = 0;
const odd = [7, "seven", true, 7.5];
for (let i = 0; i < 300000; i++) {
  const o = kinds[i % kinds.length];
  sum = (sum + readA(o) + (readF(o) | 0) + readShared(o) + (readMissing(o) === undefined ? 1 : 0) + readGot(o)) | 0;
  sum = (sum + (keyed(o, names[i % names.length]) | 0)) | 0;
  if (i % 97 === 0) sum = (sum + (readLength(odd[i % odd.length]) | 0) + (readA(odd[i % odd.length]) === undefined ? 3 : 0)) | 0;
}
print(sum);
