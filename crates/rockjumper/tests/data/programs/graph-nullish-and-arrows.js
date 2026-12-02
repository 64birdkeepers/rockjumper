// `a ?? b` keeping `a` unless nullish, and an arrow resumed in the interpreter after losing a bet.
function pick(o) { return o.a ?? o.b ?? 7; }
function opt(o) { return o.list?.[0] ?? -1; }
function Owner(scale) {
  this.scale = scale;
  this.apply = (x) => x * this.scale + (x > 2e9 ? 0.5 : 0);   // the double path, a deopt
}
function call(f, x) { return f(x); }
var s = 0, owners = [new Owner(2), new Owner(3)];
for (var i = 0; i < 20000; i++) {
  s += pick({ a: i % 3 ? i : null, b: i % 5 ? 1 : undefined }) + opt(i % 4 ? { list: [i] } : {});
  s += call(owners[i & 1].apply, i);
}
s += call(owners[0].apply, 3e9);
print(s);
