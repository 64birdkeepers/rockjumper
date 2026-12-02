var log = [];
class B2 { constructor(x) { this.v = x * 3; this.nt = new.target.name; } }
class M2 extends B2 { m = this.v + 2; constructor(x, y) { super(x + y); this.y = y * 2; } }
class D2 extends M2 { constructor(x) { super(x, 1); this.w = this.v + 1; } }
class L2 extends D2 {}
function show(o) { return Object.keys(o).sort().map(k => k + "=" + o[k]).join(",") + "|" + o.constructor.name; }
function mkD(x) { return show(new D2(x)); }
function mkL(x) { return show(new L2(x)); }
function mkM(x, y) { var m = new M2(x, y); return m.v + m.y + m.m; }
for (var i = 0; i < 400; i++) { mkD(i); mkL(i); mkM(i, i); }
log.push(mkD(5), mkL(6), mkM(1, 2));
log.push(mkD("s"));  // a string, deopting in M2 from D2, x * 3 in B2
log.push(mkL(0.5));  // a double, deopting in B2 under M2, D2 and L2
log.push(mkM(2, "q"));       // y * 2 after super, NaN
log.push(mkD({ valueOf() { log.push("valueOf"); return 4; } }));
var derivedResult = log.join(" / ");
