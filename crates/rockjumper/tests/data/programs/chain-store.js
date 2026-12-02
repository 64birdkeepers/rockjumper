// A chained store keeping its value for the next while a store in the middle takes the engine's
// way.
const proto = { set c(x) { this.seen = (x + 1) * ((x + 2) * ((x + 3) * ((x + 4) * ((x + 5) * ((x + 6) * (x + 7)))))); } };
function fill(o, v) { o.a = o.b = o.c = o.d = -v; return o; }
function DE() { this.shorthandAssign = this.trailingComma = this.parenthesizedAssign = this.parenthesizedBind = this.doubleProto = -1; }
function seen(x) { return (x + 1) * ((x + 2) * ((x + 3) * ((x + 4) * ((x + 5) * ((x + 6) * (x + 7)))))); }
let bad = 0, shown = 0;
for (let i = 0; i < 200000; i++) {
  const o = fill(Object.create(proto), i);
  const p = fill(Object.create(proto), 0.5 * i);
  const q = fill({}, 1);
  const d = new DE();
  if (o.a !== -i || o.b !== -i || o.d !== -i || o.seen !== seen(-i)
      || p.a !== -0.5 * i || p.d !== -0.5 * i || q.a !== -1 || q.d !== -1
      || d.shorthandAssign !== -1 || d.doubleProto !== -1) {
    bad++;
    if (shown++ < 3) print("bad at " + i + ": " + JSON.stringify([o, p, q, d]));
  }
}
print("chain-store bad " + bad);
