// Globals written from compiled code, slots, globals added meanwhile, setters, undeclared sloppy
// names and script `let`.
var a = 0, heap = [];
b = 1; // configurable, so that a setter can replace it
let lex = 0;
function step(i) { a = a + i; b = (b * 31 + i) | 0; t2 += b; lex = lex + 1; heap = i & 7 ? heap : []; return a; }
function late(i) { undeclared = i; return undeclared; }
var t = 0, t2 = 0;
for (var i = 0; i < 40000; i++) {
  t += step(i) + late(i);
  if (i === 20000) globalThis.addedLater = 1;
  if (i === 30000) Object.defineProperty(globalThis, "b", { get() { return 5; }, set(v) { t += 1; }, configurable: true });
}
print(t, t2, a, b, lex, undeclared, heap.length);
