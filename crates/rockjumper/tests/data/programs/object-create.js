// `Object.create(p)` of a constant prototype made in place (`Builder::object_create`), fields,
// `null` prototypes and escapes.
const out = [];
function warm(f, ...rest) { for (let r = 0; r < 20; r++) f(500, ...rest); return f(500, ...rest); }

const proto = { m: 1, k() { return this.v === undefined ? 7 : this.v; } };
function reads(n) {
  let s = 0;
  for (let i = 0; i < n; i++) {
    const o = Object.create(proto);
    s += o.m + o.k() + (Object.getPrototypeOf(o) === proto ? 100 : 0) + (proto.isPrototypeOf(o) ? 1000 : 0);
  }
  return s;
}
out.push(warm(reads));
proto.m = 2.5;
out.push(reads(10));
Object.setPrototypeOf(proto, { extra: 3 });
function extras(n) { let s = 0; for (let i = 0; i < n; i++) { const o = Object.create(proto); s += o.extra + o.m; } return s; }
out.push(warm(extras));
delete proto.m;
out.push(reads(3), extras(3));
proto.m = 1;

// Fields written to the made object, and the object kept.
function writes(n) {
  const kept = [];
  let s = 0;
  for (let i = 0; i < n; i++) {
    const o = Object.create(proto);
    o.v = i;
    o.w = i * 2;
    s += o.k() + o.w;
    if (i % 100 === 0) kept.push(o);
  }
  return [s, kept.length, kept[1].v, kept[1].w, kept[1].m, Object.keys(kept[2]).join(","), JSON.stringify(kept[3])].join(":");
}
out.push(warm(writes));

// A `null` prototype.
function bare(n) {
  let s = 0;
  for (let i = 0; i < n; i++) {
    const o = Object.create(null);
    o.x = i;
    s += o.x + (o.toString === undefined ? 1 : 0) + ("hasOwnProperty" in o ? 1000 : 0) + (Object.getPrototypeOf(o) === null ? 10 : 0);
  }
  return s;
}
out.push(warm(bare));
const dict = Object.create(null);
dict.a = 1;
out.push(Object.keys(dict).join(","), String(Object.getPrototypeOf(dict)), typeof dict.valueOf);

// Live at a hand-back, a sum that leaves the integers while the object is held.
function handBack(n, big) {
  let s = 0;
  let last = null;
  for (let i = 0; i < n; i++) {
    const o = Object.create(proto);
    o.v = i;
    s += i === n - 1 ? big : 1;
    last = o;
    s += o.k();
  }
  return [s, last.v, last.m, Object.getPrototypeOf(last) === proto].join(":");
}
out.push(warm(handBack, 1), handBack(10, 2 ** 31 + 0.5), handBack(10, "str"));

// A second argument, `undefined`, which defines nothing, and descriptors, which do.
function second(n, d) {
  let s = 0;
  for (let i = 0; i < n; i++) {
    const o = Object.create(proto, d);
    s += o.m + (o.q === undefined ? 0 : o.q) + Object.keys(o).length;
  }
  return s;
}
function undefinedSecond(n) { let s = 0; for (let i = 0; i < n; i++) s += Object.create(proto, undefined).m; return s; }
out.push(warm(second, undefined), warm(undefinedSecond), second(10, { q: { value: 5, enumerable: true } }), second(10, undefined));

// A prototype that is not an object.
function wrong(n, p) {
  let s = 0;
  for (let i = 0; i < n; i++) {
    try { s += Object.create(p) === null ? 0 : 1; } catch (error) { s += error instanceof TypeError ? 100 : 0; }
  }
  return s;
}
out.push(warm(wrong, proto), wrong(5, 5), wrong(5, undefined), wrong(5, "s"));
function constantWrong(n) { let s = 0; for (let i = 0; i < n; i++) { try { Object.create(5); } catch (error) { s += error.constructor === TypeError ? 1 : 0; } } return s; }
out.push(warm(constantWrong));

// The made object given another prototype, and a class's prototype.
class Point { constructor() { this.x = 1; } norm() { return this.x * 2; } }
function classes(n) {
  let s = 0;
  for (let i = 0; i < n; i++) {
    const o = Object.create(Point.prototype);
    s += (o instanceof Point ? 1 : 0) + (o.x === undefined ? 10 : 0);
    if (i === n - 1) { Object.setPrototypeOf(o, proto); s += o.m * 1000; }
  }
  return s;
}
out.push(warm(classes));

// A callee the code does not hold as a constant, handed in, and another function handed in later.
function handed(n, make) { let s = 0; for (let i = 0; i < n; i++) s += make(proto).m; return s; }
out.push(warm(handed, Object.create), handed(10, (p) => ({ m: p === proto ? 30 : 31 })), handed(10, Object.create));

// `Object.create` replaced after the body was built, then put back.
const create0 = Object.create;
let replaced = 0;
Object.create = function (p) { replaced++; return { m: 40, k() { return p === proto ? 3 : 4; } }; };
out.push(reads(10), replaced, writes(500));
Object.create = create0;
out.push(warm(reads), replaced);
Object.create = undefined;
try { reads(1); } catch (error) { out.push(error.constructor.name); }
Object.create = create0;
out.push(reads(10));

print(out.join(" | "));
