// Closures named by their binding, arrows, methods, accessors, class fields and default exports, in
// the layout's name slot.
const log = [];
const f = (a) => a;
const g = function (a) { return a; };
function h(a) { return a; }
const o = { m() { return 1; }, get gg() { return 2; }, set ss(v) {}, n: () => 3, ["c" + "k"]() { return 4; } };
class C { static sm() {} im() {} get p() { return 1; } static field = () => 5; }
log.push(f.name, g.name, h.name, o.m.name, o.n.name, o.ck.name, C.sm.name, C.prototype.im.name);
log.push(Object.getOwnPropertyDescriptor(o, "gg").get.name, Object.getOwnPropertyDescriptor(o, "ss").set.name);
log.push(Object.getOwnPropertyDescriptor(C.prototype, "p").get.name, C.field.name);
// The descriptor the name ends up with, which the fast path must not change.
const d = Object.getOwnPropertyDescriptor(f, "name");
log.push(d.value, d.writable, d.enumerable, d.configurable);
// A function whose layout moved on before it is named, the general way, not the slot.
function named() { const k = (a) => a; k.extra = 1; return k.name; }
log.push(named());
// And one renamed afterwards, which must win.
const r = (a) => a;
Object.defineProperty(r, "name", { value: "renamed", configurable: true });
log.push(r.name);
// Under load, so the sites and any compiled form see it a million times.
let total = 0;
for (let i = 0; i < 400000; i++) {
  const k = (a) => a + i;
  const p = { q() { return i; } };
  total = (total + k.name.length + p.q.name.length) | 0;
}
print("closure-names " + total + " " + log.join(","));
