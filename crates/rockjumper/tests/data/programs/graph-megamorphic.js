// A read site over twelve layouts answered by the shared table, then a prototype value changed and
// the prototypes reshaped.
var protoOf = { kind: 100, shared() { return 1; } };
function make(i) {
  var o = Object.create(i % 4 === 0 ? protoOf : Object.prototype);
  for (var k = 0; k < (i % 12); k++) o["f" + k] = k;       // twelve layouts
  o.v = i; if (i % 5 === 0) o.w = 5;
  if (i % 9 === 0) o.f6 = 2.5;                             // an own double in a slot past the three
  return o;
}
var objs = []; for (var i = 0; i < 240; i++) objs.push(make(i));
function read(o) { return o.v + (o.kind | 0) + (o.w === undefined ? 1 : o.w) + (o.f6 === undefined ? 0 : o.f6); }
var s = 0;
for (var r = 0; r < 200; r++) for (var i = 0; i < objs.length; i++) s += read(objs[i]);
protoOf.kind = 7;                                          // a prototype's value changes
for (var i = 0; i < objs.length; i++) s += read(objs[i]);
Object.defineProperty(protoOf, "w", { value: 9 });          // the prototypes reshape, absences move
for (var i = 0; i < objs.length; i++) s += read(objs[i]);
print(s);
