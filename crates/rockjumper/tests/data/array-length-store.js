// `a.length = n` at plain array sites, shortened in the code, and longer lengths, frozen, sealed,
// subclass, sparse and setter cases in the engine.
function setLength(a, n) {
  a.length = n;
}
function setLengthStrict(a, n) {
  'use strict';
  a.length = n;
}

var sum = 0;
for (var i = 0; i < 5000; i++) {
  var a = [1, 2, 3, 4, 5, 6];
  setLength(a, i % 7);
  sum += a.length * 10 + (a[0] | 0) + (a[a.length - 1] | 0);
  a.push(9);
  sum += a[a.length - 1] + (a[6] === undefined ? 1 : 0);
  var d = [0.5, 1.5, 2.5];
  setLengthStrict(d, 1);
  sum += d.length + d[0];
}

var out = [sum];
// Restated, lengthened, and lengths that are no lengths.
var b = [1, 2, 3];
setLength(b, 3);
setLength(b, 5);
out.push(b.length + ':' + (3 in b) + ':' + b[4]);
for (var bad of [-1, 1.5, 2 ** 32, NaN]) {
  try {
    setLength([1, 2], bad);
    out.push('no error');
  } catch (e) {
    out.push(e.constructor.name);
  }
}
var c = [1, 2, 3];
setLength(c, '1');
out.push(c.length + ':' + c[0]);

// Frozen, refused quietly, and in strict code with a TypeError. Sealed, the elements stay.
var f = Object.freeze([1, 2, 3]);
setLength(f, 1);
out.push(f.length);
try {
  setLengthStrict(f, 1);
  out.push('no error');
} catch (e) {
  out.push(e.constructor.name);
}
var s = Object.seal([1, 2, 3]);
setLength(s, 1);
out.push(s.length + ':' + s[2]);
// A non-configurable element stops the shortening just past it.
var n = [1, 2, 3, 4];
Object.defineProperty(n, 1, { value: 7, writable: true, enumerable: true, configurable: false });
setLength(n, 0);
out.push(n.length + ':' + n[1]);

// A subclass's array, a sparse one, and an object with a setter for `length`.
class List extends Array {}
var l = List.of(1, 2, 3, 4);
setLength(l, 2);
out.push(l.length + ':' + l[1] + ':' + (l instanceof List));
var sparse = [];
sparse[100000] = 1;
sparse[5] = 2;
setLength(sparse, 6);
out.push(sparse.length + ':' + sparse[5] + ':' + sparse[100000]);
var seen = [];
var fake = { set length(v) { seen.push(v); } };
setLength(fake, 4);
out.push(seen.join(','));

var arrayLengthStoreResult = out.join(' ');
