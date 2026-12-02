class Mine extends Uint8Array {}
function make(kind, x) {
  switch (kind) {
    case 0: return new Uint32Array(x);
    case 1: return new Float64Array(x);
    case 2: return new Int8Array(x);
    default: return new Mine(x);
  }
}
var out = [], set = new Set([1, 2, 3]);
for (var r = 0; r < 400; r++) {
  var k = r % 4;
  var src = [r, r + 1, -r, 2.5];
  var a = make(k, src), b = make(k, 3), c = make(k, new Int16Array([7, -8])), d = make(k, new ArrayBuffer(8)), e = make(k, set);
  var f = make(k, { length: 2, 0: 9, 1: '4' });
  var bad; try { make(k, -1); bad = 'none'; } catch (err) { bad = err.constructor.name; }
  if (r % 50 === 0) out.push([k, Array.from(a).join('/'), b.length, Array.from(c).join('/'), d.length, Array.from(e).join('/'), Array.from(f).join('/'), bad, Object.getPrototypeOf(a) === (k === 3 ? Mine.prototype : Object.getPrototypeOf(a)), a instanceof Mine].join(','));
}
out.join(' ; ')
