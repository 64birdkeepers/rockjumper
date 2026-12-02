// A method call split on the receiver's layout (`Builder::split_by_layout`), and arguments that add
// properties in between.
var splitResult = (function () {
  class A { constructor() { this.k = 1; } m(x) { return 1 + (x | 0); } }
  class B { constructor() { this.k = 2; } m(x) { return 20 + (x | 0); } }
  class C { constructor() { this.k = 3; } m(x) { return 300 + (x | 0); } }
  class D { constructor() { this.k = 4; } m(x) { return 4000 + (x | 0); } }
  function plain(o, i) { return o.m(i); }
  function adding(o, p, i) { return o.m((i & 1) ? (p.extra = i) : i); }
  var objects = [new A(), new B(), new C()];
  var out = 0, added = 0;
  for (var i = 0; i < 6000; i++) {
    var o = objects[i % 3];
    out = (out + plain(o, i)) | 0;
    if (i > 4000) {
      var fresh = [new A(), new B(), new C()][i % 3];
      out = (out + adding(fresh, fresh, i)) | 0;
      if (fresh.extra !== undefined) added++;
    } else {
      out = (out + adding(o, objects[(i + 1) % 3], i)) | 0;
    }
    if (i > 5000) out = (out + plain(new D(), i)) | 0;
  }
  return out + ":" + added;
})();
