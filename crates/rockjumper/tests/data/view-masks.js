// Bounds checks against constant power-of-two views made as mask tests (`Op::CheckBounds`), at and
// past the edges.
var viewMasksResult = (function () {
  const heap = new ArrayBuffer(1 << 25);
  const HEAP8 = new Int8Array(heap), HEAPU16 = new Uint16Array(heap), HEAP32 = new Int32Array(heap);
  for (let i = 0; i < 64; i++) { HEAP8[i] = i; HEAP8[(1 << 25) - 1 - i] = -i; HEAPU16[(1 << 24) - 1 - i] = i * 1000; }
  function read8(i) { return HEAP8[i] | 0; }
  function write8(i, v) { const old = HEAP8[i]; HEAP8[i] = v; const now = HEAP8[i] | 0; HEAP8[i] = old; return now; }
  function read16(i) { return HEAPU16[i] | 0; }
  function read32(i) { return HEAP32[i] | 0; }
  function sum8(from, to) { let s = 0; for (let i = from; i < to; i++) s = (s + (HEAP8[i] | 0)) | 0; return s; }
  const edges = (length) => [0, 1, length - 1, length, length + 1, -1, -length, 2 * length, 0x7fffffff];
  function cases() {
    const out = [];
    for (const i of edges(1 << 25)) out.push(read8(i), write8(i, 5));
    for (const i of edges(1 << 24)) out.push(read16(i));
    for (const i of edges(1 << 23)) out.push(read32(i));
    out.push(sum8(0, 64), sum8((1 << 25) - 8, (1 << 25) + 8), sum8(-4, 4));
    return out.join(",");
  }
  const reference = cases();
  let same = true;
  for (let i = 0; i < 4000 && same; i++) same = cases() === reference;
  return same ? "view masks ok" : "view masks failed " + cases() + " against " + reference;
})();
