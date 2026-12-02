// Names added to arrays of every kind and to functions, in compiled code and out of it.
class M extends Array { constructor(n) { super(n); this.rows = n; this.columns = n + 1; } }
function tag(a, n) { a.rows = n; a.columns = n * 2; a.label = "x" + n; return a; }
let acc = 0;
for (let k = 0; k < 20000; k++) {
  const a = tag(new Array(k & 7), k);
  acc = (acc + a.rows + a.columns + a.label.length + a.length) | 0;
  const m = new M(k & 3);
  acc = (acc + m.rows * 3 + m.columns + m.length) | 0;
  if (k % 1000 === 0) {
    const f = Object.freeze([1, 2]);
    try { (function () { "use strict"; f.extra = 1; })(); } catch (e) { acc = (acc + 7) | 0; }
    tag(f, 1); acc = (acc + (f.rows === undefined ? 11 : 13)) | 0;
    const p = [4, 5]; const child = Object.create(p);
    tag(p, 3); acc = (acc + child.rows + child.label.length) | 0;
    const b = tag([1, 2, 3], 2); b.length = 1; acc = (acc + b.length + b.rows) | 0;
    function sloppy() {} const strict = function () { "use strict"; };
    sloppy.cache = k; strict.cache = k + 1; acc = (acc + sloppy.cache + strict.cache) | 0;
    try { sloppy.caller = 1; } catch (e) { acc = (acc + 17) | 0; }
  }
}
print(acc);
