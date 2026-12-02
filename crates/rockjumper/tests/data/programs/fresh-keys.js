// Reads and writes by strings that are not canonical, slices of a text, so each is a new string
// with a name's text, on every kind of receiver the twin path must answer for or leave alone.
const text = " a b length prototype caller 12 012 1.5 -0 x y z ghost toString __proto__ big0 big999 ";
function fresh(name) {
  const at = text.indexOf(" " + name + " ") + 1;
  return text.slice(at, at + name.length);
}
const out = [];
function show(label, value) { out.push(label + ": " + JSON.stringify(value)); }
function read(o, name) { try { const v = o[fresh(name)]; return typeof v === "function" ? "fn " + v.name : v; } catch (e) { return e.constructor.name; } }
function write(o, name, v) { try { o[fresh(name)] = v; return "ok"; } catch (e) { return e.constructor.name; } }
function writeStrict(o, name, v) { "use strict"; try { o[fresh(name)] = v; return "ok"; } catch (e) { return e.constructor.name; } }

for (let round = 0; round < 3; round++) {
  const small = { a: 1, b: 2 };
  const proto = { x: "inherited", get y() { return "getter " + this.a; }, set z(v) { this.zz = v; } };
  const child = Object.create(proto);
  child.a = "own";
  const big = {};
  for (let i = 0; i < 1500; i++) big["big" + i] = i;
  const array = [10, 20, 30];
  const fn = function named() {};
  const typed = new Float64Array(4);
  const wrapper = new String("abc");
  const frozen = Object.freeze({ a: 1 });
  const readonly = Object.defineProperty({}, "a", { value: 1, writable: false });
  const proxy = new Proxy({}, { get: (t, k) => "trap " + typeof k + " " + k, set: (t, k, v) => { t[k] = v; return true; } });
  const nulled = Object.create(null);
  nulled.a = "null proto";

  show("small", [read(small, "a"), read(small, "b"), read(small, "ghost"), read(small, "toString")]);
  show("child", [read(child, "a"), read(child, "x"), read(child, "y"), read(child, "ghost")]);
  show("own accessors", [read(proto, "y"), write(proto, "z", 4), proto.zz, read(proto, "z")]);
  show("big", [read(big, "big0"), read(big, "big999"), read(big, "ghost")]);
  show("array", [read(array, "length"), read(array, "12"), read(array, "012"), write(array, "length", 1), array.length]);
  show("fn", [read(fn, "prototype") !== undefined, read(fn, "caller"), read(fn, "length")]);
  show("typed", [write(typed, "1.5", 9), read(typed, "1.5"), write(typed, "-0", 9), read(typed, "-0"), typed.length]);
  show("wrapper", [read(wrapper, "length"), read(wrapper, "12")]);
  show("proxy", [read(proxy, "a"), write(proxy, "b", 5), read(proxy, "ghost")]);
  show("null proto", [read(nulled, "a"), read(nulled, "toString")]);
  // Objects with internal slots, whose names are their layouts' too.
  const date = new Date(0); date.a = "date a";
  const error = new Error("e"); error.a = "error a";
  const regexp = /r/g; regexp.a = "regexp a";
  const generator = (function* () { yield 1; })(); generator.a = "generator a";
  const map = new Map(); map.a = "map a";
  show("slotted", [read(date, "a"), read(error, "a"), read(regexp, "a"), read(generator, "a"), read(map, "a"),
    write(date, "b", 1), date.b, write(regexp, "x", 2), regexp.x, read(regexp, "y"), read(error, "toString")]);
  // Writes, an own field, an addition, through a setter, refused ones.
  show("writes", [write(small, "a", 9), small.a, write(small, "x", 7), small.x, write(child, "z", 3), child.zz, Object.hasOwn(child, "z")]);
  show("refused", [write(frozen, "a", 2), frozen.a, write(frozen, "b", 2), frozen.b, write(readonly, "a", 2), readonly.a]);
  show("strict refused", [writeStrict(frozen, "a", 2), writeStrict(frozen, "b", 2), writeStrict(readonly, "a", 2), writeStrict(small, "b", 4)]);
  show("big writes", [write(big, "big999", -1), big.big999, write(big, "ghost", "added"), big.ghost]);
  // A key that names an index on an ordinary object, with its text canonical too, as a literal
  // makes it, so that the twin found is an index's and must not be read as a name.
  const literal = ["12", "012", "1.5", "-0"];
  const indexed = {};
  show("indexed", [write(indexed, "12", "twelve"), indexed[12], read(indexed, "12"), write(indexed, "012", "o"), Object.keys(indexed), literal.length]);
  show("proto key", [write({}, "__proto__", 1), read({}, "__proto__") === Object.prototype]);
  // Deleted, then read again.
  delete small.a;
  show("deleted", [read(small, "a"), write(small, "a", "back"), read(small, "a")]);
}
print(out.join("\n"));
