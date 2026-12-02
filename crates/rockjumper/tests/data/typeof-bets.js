// `typeof` bet on the one kind its site answered (`Builder::one_type_of_answer`), and left where
// another comes.
function equals(a, b) {
  if (typeof a != typeof b) return false;
  switch (typeof a) {
  case "object":
    if (!a) return !b;
  case "function":
    switch (typeof b) {
    case "object":
    case "function":
      return a.equals(b);
    default:
      return false;
    }
  default:
    return a == b;
  }
}
function kind(x) { return typeof x; }
function kindOfUndefined(x) { return typeof x; }
function kindOfBoolean(x) { return typeof x; }
function kindOfString(x) { return typeof x; }
function kindOfSymbol(x) { return typeof x; }
function kindOfBigint(x) { return typeof x; }
function kindOfObject(x) { return typeof x; }
var typeofBetsResult = (function () {
  var out = [], same = 0;
  for (var i = 0; i < 3000; i++) {
    if (equals(i % 7, i % 5)) same++;
    kind(i); kindOfUndefined(undefined); kindOfBoolean(i % 2 == 0); kindOfString("s" + i);
    kindOfSymbol(Symbol.iterator); kindOfBigint(BigInt(i)); kindOfObject(i % 2 ? {} : null);
  }
  out.push(same, kind(1.5), kind("now a string"), kind({}), kind(function () {}), kind(1));
  out.push(kindOfUndefined(0), kindOfBoolean(null), kindOfString(2n), kindOfSymbol("x"), kindOfBigint(true));
  out.push(kindOfObject(function () {}), kindOfObject([]));
  var key = { equals: function (other) { return other === key; } };
  out.push(equals(3, 3), equals(3, "3"), equals("a", "a"), equals(key, key), equals(key, {}), equals(null, null), equals(null, {}));
  return out.join(",");
})();
