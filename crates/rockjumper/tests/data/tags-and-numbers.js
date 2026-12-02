// `Object.prototype.toString` on every kind of value and tag, and numbers printed before and after
// a collection.
var toString = Object.prototype.toString;
var seen = [];
function tag(value) { return toString.call(value); }
var values = [undefined, null, [], {}, "s", 1, 1.5, true, Symbol("q"), 10n, function () {}, new Date(0), /x/,
    new Error("e"), (function () { return arguments; })(), new Map(), new Set(), Promise.resolve(), Math, JSON,
    new Proxy([], {}), new Proxy({}, {}), Object.create(null), new Uint8Array(2), new String("w"), new Number(2)];
for (var round = 0; round < 3; round++) {
  for (var i = 0; i < values.length; i++) seen.push(tag(values[i]));
}
var custom = { [Symbol.toStringTag]: "Custom" };
seen.push(tag(custom));
class Tagged { get [Symbol.toStringTag]() { return "Getter:" + typeof this; } }
seen.push(tag(new Tagged()));
Object.defineProperty(String.prototype, Symbol.toStringTag, { get() { return "Wrapped:" + typeof this; }, configurable: true });
seen.push(tag("prim"));
delete String.prototype[Symbol.toStringTag];
Number.prototype[Symbol.toStringTag] = "Num";
seen.push(tag(3));
delete Number.prototype[Symbol.toStringTag];
seen.push(tag(3));
seen.push(tag([]) === "[object Array]", tag([]) === tag([1]));
var printed = [];
for (var r = 0; r < 3; r++) {
  for (var n of [1023, 1024, 4096, -5000, 123456789, 2147483647, -2147483648, 0.5, -0, NaN, Infinity, 1e21, 2 ** 53, 0.1 + 0.2]) {
    printed.push(String(n), "x" + n, `${n}`);
  }
  for (var k = 0; k < 20000; k++) printed.length < 1e6 && (k % 997 === 0) && printed.push("" + (k + 5000));
}
var joined = seen.join("|") + "#" + printed.join(",");
var hash = 0;
for (var i = 0; i < joined.length; i++) hash = (Math.imul(hash, 31) + joined.charCodeAt(i)) | 0;
var tagsResult = joined.length + ":" + hash + ":" + seen.slice(-8).join("|");
