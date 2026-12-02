// A strict write into a hole of a non-extensible array from compiled code, which must throw.
function put(a, index, value) { 'use strict'; return a[index] = value; }
function refused(a, index, value) { try { put(a, index, value); return 0; } catch (error) { return error instanceof TypeError ? 1 : 5; } }
function Point(n) { this.x = n; }
function make(n) { return new Point(n); }
var checksum = 0, warm = [1, 2];
for (var i = 0; i < 3000; i++) { put(warm, i & 1, i); checksum += make(i).x & 3; }
for (var j = 0; j < 20; j++) {
  var closed = Object.preventExtensions(new Array(2));
  checksum = checksum * 3 + refused(closed, j & 1, j) + (Object.hasOwn(closed, j & 1) ? 7 : 0);
}
Point.prototype = null;
var fallback = make(11);
checksum = checksum * 3 + (Object.getPrototypeOf(fallback) === Object.prototype ? 1 : 2) + fallback.x;
print(checksum);
