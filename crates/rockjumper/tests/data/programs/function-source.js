// Repeated source inspection of small closures from a large script, as used by bundled tools
// when detecting native functions. Exercise both ASCII and non-ASCII source offsets.
var padding = "padding ".repeat(32768);
var text = "function inspected(value) { /* kept */ return value + 1; }";
var total = 0;
for (var prefix of ["ascii", "é😀"]) {
  var factory = eval("/*" + prefix + padding + "*/(function make() { return " + text + "; })");
  var functions = [];
  for (var i = 0; i < 16; i++) functions.push(factory());
  for (var i = 0; i < 512; i++) {
    var actual = Function.prototype.toString.call(functions[i % functions.length]);
    if (actual !== text) throw new Error("function source changed");
    total += actual.length + actual.charCodeAt(0) + actual.charCodeAt(actual.length - 1);
  }
}
print("function-source " + total);
