// Names a direct `eval` made, looked up through the scope chain from compiled code, and calls
// through a `with` object.
var g = 5;
function mk() { return eval("(function (x) { return typeof nope + typeof x + (x + g) + (typeof Math) + String(x); })"); }
var f = mk();
var obj = { m() { return this === obj; } };
var h = eval("(function () { with (obj) { return m(); } })");
// A local of the function the `eval` ran in, found through the closure's scope chain handed to the
// engine tagged.
function scoped(k) { var local = k * 3; return eval("(function (x) { return local + x; })"); }
var near = scoped(7);
var s = "", t = 0;
for (var i = 0; i < 3000; i++) { s = f(i); t += h() ? 1 : 0; var k = { [i % 3]: i }; t += k[i % 3] + near(i); }
print(s, t);
