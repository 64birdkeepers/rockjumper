// Property additions in compiled constructors past the object's own slots, growing its run, then
// overwrites and late additions.
class Info {
  constructor() { this.isHit = false; this.hitCount = 0; this.shape = null; this.position = null; this.normal = null; this.color = null; this.distance = null; }
}
class Other { constructor(x) { this.x = x; } }
function test(i) {
  var info = new Info();
  info.hitCount = i;
  if (i % 3 == 0) { info.isHit = true; info.distance = i * 0.5; info.shape = new Other(i); }
  return info;
}
var s = 0;
for (var i = 0; i < 20000; i++) {
  var r = test(i);
  s += r.hitCount + (r.isHit ? r.distance + r.shape.x : 0);
  r.extra = i;  // an addition after construction
  s += r.extra;
}
print(s);
