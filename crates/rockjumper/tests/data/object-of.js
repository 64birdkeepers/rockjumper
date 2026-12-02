// `Object(x)` from compiled code, the value for an object, a fresh object for nullish values, a
// wrapper for primitives, and a rebound name.
var objectOfResult = (function () {
  var out = [];
  var ll = Object;
  function toObject(n) { return ll(n); }
  function described(value) {
    var made = toObject(value);
    var kind = typeof made + ':' + (made === value) + ':' + (Object.getPrototypeOf(made) === Object.prototype);
    if (made !== value && made !== null && typeof made.valueOf === 'function' && value != null) {
      var inner = made.valueOf();
      kind += ':' + (typeof inner === 'symbol' ? 'symbol' : String(inner));
    }
    return kind;
  }
  var plain = { a: 1 }, array = [1, 2], fn = function () {}, symbol = Symbol('s');
  var values = [plain, array, fn, null, undefined, 1, 2.5, 'text', '', true, false, symbol, 7n, new Date(0), /re/];
  var seen = [];
  for (var round = 0; round < 300; round++) {
    var row = [];
    for (var i = 0; i < values.length; i++) row.push(described(values[i]));
    if (round === 299) seen = row;
  }
  out.push(seen.join(' '));
  // Each `undefined` and `null` its own fresh object.
  var a = toObject(null), b = toObject(null), c = toObject(undefined);
  a.x = 1;
  out.push((a !== b) + ':' + (b !== c) + ':' + Object.keys(b).length + ':' + ('x' in a) + ':' + ('x' in b));
  // A string's wrapper answers for its indices and length.
  var wrapper = toObject('abc');
  out.push(wrapper.length + ':' + wrapper[1] + ':' + (1 in wrapper) + ':' + Object.keys(wrapper).join(','));
  // The name rebound while a compiled loop calls it.
  var count = 0;
  for (var round = 0; round < 400; round++) {
    if (round === 200) ll = function (n) { return { wrapped: n }; };
    var made = toObject(round);
    if (typeof made === 'object' && made.wrapped === round) count++;
  }
  out.push(count);
  ll = Object;
  // Two arguments, and none, the constructor's own answers.
  function two(x, y) { return Object(x, y); }
  function none() { return Object(); }
  var twos = '';
  for (var round = 0; round < 300; round++) {
    var t = two(round % 2 ? plain : 3, 4), n = none();
    if (round >= 298) twos += (t === plain) + ':' + typeof t + ':' + Object.keys(n).length + ',';
  }
  out.push(twos);
  return out.join(' | ');
})();
