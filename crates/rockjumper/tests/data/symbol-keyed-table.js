// Additions by symbol through the shared table, and reads of a function's names by key.
var A = Symbol('a'), B = Symbol('b'), C = Symbol('c');

class Iter {
  constructor(x, y, z) {
    this[A] = x;
    this[B] = y;
    this[C] = z;
  }
  sum() {
    return this[A] + this[B] + this[C];
  }
}

var sum = 0;
for (var i = 0; i < 3000; i++) sum += new Iter(i, 1, 2).sum();

// A setter for one of the symbols put on a prototype after the additions were learned, the next
// addition calls it, and the property is not made.
var calls = 0;
Object.defineProperty(Object.prototype, C, { set(v) { calls += v; }, configurable: true });
var missing = 0;
for (var i = 0; i < 200; i++) {
  var made = new Iter(i, 1, 2);
  if (!Object.prototype.hasOwnProperty.call(made, C)) missing++;
}
delete Object.prototype[C];
for (var i = 0; i < 200; i++) sum += new Iter(i, 1, 2).sum();

// An addition refused by an object that may not grow, nothing, quietly, in sloppy code.
function addTo(o, v) {
  o[A] = v;
  return o;
}
for (var i = 0; i < 3000; i++) sum += addTo({}, i)[A];
var closed = Object.preventExtensions({});
addTo(closed, 5);
var refused = closed[A] === undefined && Object.getOwnPropertySymbols(closed).length === 0;

// A class's names read by key, a static getter by symbol, its own and inherited.
class Base {
  static get [Symbol.species]() {
    return this;
  }
}
class Derived extends Base {}
var species = Symbol.species;
function speciesOf(k) {
  return k[species];
}
var hits = 0;
for (var i = 0; i < 3000; i++) {
  var k = i & 1 ? Base : Derived;
  if (speciesOf(k) === k) hits++;
}

// A sloppy function's `caller` and `arguments` are computed, not its layout's.
function sloppy() {
  return 1;
}
var names = ['caller', 'arguments', 'length', 'name'];
function read(f, name) {
  return f[name];
}
var legacy = '';
for (var i = 0; i < 400; i++) {
  var v = read(sloppy, names[i & 3]);
  if (i < 4) legacy += String(v) + ',';
}

var symbolKeyedTableResult = [sum, calls, missing, refused, hits, legacy].join(' ');
