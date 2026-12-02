// Typed array elements through their windows, every kind, store conversions, offsets, detached and
// resized buffers and clamping.
function fill(a, n) { for (var i = 0; i < n; i++) a[i] = i * 37 - 1000.75; }
function sum(a) { var s = 0; for (var i = 0; i < a.length; i++) s += a[i]; return s + (a[a.length] === undefined ? 1 : 2) + (a[-1] === undefined ? 3 : 4); }
function blur(src, dst, w) {
  for (var i = 1; i < w - 1; i++) dst[i] = (src[i - 1] + 2 * src[i] + src[i + 1]) >> 2;
}
var kinds = [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array, Uint32Array, Float32Array, Float64Array];
var t = 0;
for (var r = 0; r < 300; r++) {
  for (var k = 0; k < kinds.length; k++) {
    var a = new kinds[k](64);
    fill(a, 64);
    t += sum(a);
  }
  var s = new Int32Array(256), d = new Int32Array(256);
  for (var i = 0; i < 256; i++) s[i] = (i * 7919) & 1023;
  blur(s, d, 256);
  t += sum(d);
  var f = new Float64Array(4);
  f[0] = NaN; f[1] = -0; f[2] = 1 / 0; f[3] = 2 ** 53;
  t += (f[0] !== f[0] ? 1 : 0) + (1 / f[1] < 0 ? 1 : 0) + (f[2] > 1e308 ? 1 : 0) + f[3] % 97;
  var buf = new ArrayBuffer(64);
  var view = new Uint16Array(buf, 8, 12);
  fill(view, 12);
  t += sum(view) + sum(new Uint8Array(buf));
}
// A buffer detached, and one resized, under a body that has compiled against their windows.
var rb = new ArrayBuffer(32, { maxByteLength: 1024 });
var grown = new Int32Array(rb);
for (var r = 0; r < 500; r++) { fill(grown, grown.length); t += sum(grown); if (r === 250) rb.resize(512); if (r === 400) rb.resize(16); }
var gone = new Float32Array(32);
for (var r = 0; r < 500; r++) { fill(gone, gone.length); t += sum(gone); if (r === 300) gone.buffer.transfer(); }
print(t, gone.length, grown.length);
