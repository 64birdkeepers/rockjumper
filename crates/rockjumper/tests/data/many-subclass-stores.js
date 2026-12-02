// A base constructor under a dozen subclasses whose stores land whatever the layout, compiled,
// inlined or not.
class Base {
  constructor(a, b) {
    this.p0 = a;
    this.p1 = b;
    this.p2 = a + b;
    this.p3 = 0;
    this.p4 = undefined;
    this.p5 = (a & 1) === 0;
    this.p6 = 'x' + (a % 3);
    this.p7 = a * 2;
    this.p8 = null;
    this.p9 = b - a;
    this.p10 = a / 4;
    this.p11 = [a];
  }
}

var kinds = [];
for (let k = 0; k < 12; k++) {
  kinds.push(class extends Base {
    constructor(a, b) {
      super(a, b);
      this.k = k;
    }
  });
}

function make(i) {
  var C = kinds[i % kinds.length];
  return new C(i, i + 1);
}

function total(o) {
  return o.p0 + o.p1 + o.p2 + o.p3 + o.p7 + o.p9 + o.p10 + o.p11[0] + (o.k || 0) + (o.p5 ? 1 : 0) + o.p6.length
    + (o.p4 === undefined ? 1 : 0) + (o.p8 === null ? 1 : 0);
}

var sum = 0;
for (var i = 0; i < 3000; i++) sum += total(make(i));
// `new Base` itself beside them, a layout the sites have met least.
for (var i = 0; i < 300; i++) sum += total(new Base(i, 2));
// A subclass that stores a name the base adds before `super` returns it, an overwrite, not an
// addition, at the base's site for this layout.
class Preset extends Base {
  constructor(a) {
    super(a, 0);
    this.p3 = 7;
  }
}
Object.defineProperty(Preset.prototype, 'p8', { value: 'kept', writable: false });
var preset = 0;
for (var i = 0; i < 200; i++) {
  try {
    var o = new Preset(i);
    preset += o.p3;
  } catch (e) {
    preset += 1000;
  }
}

// Each made at a site of its own, where `new` is written out with the base in it and the layout
// is known at every one of the base's sites.
function first(i) {
  return new kinds[0](i, 1);
}
function sixth(i) {
  return new kinds[5](i, 2);
}
function plain(i) {
  return new Base(i, 3);
}
var direct = 0;
for (var i = 0; i < 2000; i++) direct += total(first(i)) + total(sixth(i)) + total(plain(i));

var manySubclassStoresResult = sum + ' ' + preset + ' ' + direct;
