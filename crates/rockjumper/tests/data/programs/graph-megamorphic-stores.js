// A store site over twelve layouts through the shared table, and read-only and frozen objects it
// must leave unchanged.
function make(i) {
  var o = {};
  for (var k = 0; k < (i % 12); k++) o["f" + k] = k;
  if (i % 7 === 0) Object.defineProperty(o, "v", { value: -1, writable: false });
  if (i % 11 === 0) Object.freeze(o);
  return o;
}
var objs = []; for (var i = 0; i < 240; i++) objs.push(make(i));
function write(o, i) { o.v = i; o.w = i * 2; return (o.v | 0) + (o.w | 0); }
var s = 0;
for (var r = 0; r < 200; r++) for (var i = 0; i < objs.length; i++) s += write(objs[i], r);
print(s, objs[5].w, objs[7].v, objs[11].w);
