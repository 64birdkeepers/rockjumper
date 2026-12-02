// A constructor writing its prototype's flag every call, a store of the held value being none,
// until another value is written.
class Vec {
  constructor(x) {
    Vec.prototype.isVec = true;
    this.x = x;
  }
}
var sum = 0, flags = '';
for (var round = 0; round < 3; round++) {
  for (var i = 0; i < 3000; i++) {
    var v = new Vec(i);
    sum += v.x;
    if (!v.isVec) sum = -1;
  }
  // Another value, written where the body does not look, the next `new` puts the flag back.
  Vec.prototype.isVec = round;
  flags += String(Vec.prototype.isVec) + ',';
  new Vec(0);
  flags += String(Vec.prototype.isVec) + ';';
}

// A frozen table's entries and a class's prototype, read in a loop.
var LIMITS = Object.freeze({ low: 3, high: 40, name: 'limits' });
class Box {}
function within(n) {
  return n >= LIMITS.low && n <= LIMITS.high && Box.prototype === Object.getPrototypeOf(new Box());
}
var inside = 0;
for (var i = 0; i < 5000; i++) if (within(i % 50)) inside++;

// A prototype whose flag is written with the same value through a variable, and then deleted, the
// write after the deletion adds it again.
function Thing() {
  Thing.prototype.kind = 'thing';
}
var kinds = '';
for (var i = 0; i < 4000; i++) {
  var t = new Thing();
  if (i === 2000) {
    delete Thing.prototype.kind;
    kinds += String(t.kind) + ',';
    new Thing();
    kinds += t.kind + ',';
  }
}
kinds += new Thing().kind;

var sameValueStoreResult = [sum, flags, inside, kinds].join(' ');
