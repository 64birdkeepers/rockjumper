// Arithmetic at sites that met `undefined`, `null` and booleans, converted in place, then strings,
// objects and bigints.
var oddballArithmeticResult = (function () {
  var out = [];
  // A curried wrapper's `length -= holdersCount`, `holdersCount` undefined unless curried.
  function hybrid(curried, a, b) {
    var length = arguments.length, holdersCount;
    if (curried) holdersCount = 1;
    length -= holdersCount;
    return curried && length < 3 ? length : a * b;
  }
  var sum = 0;
  for (var i = 0; i < 3000; i++) sum += hybrid(i % 50 === 0, i, 2);
  out.push(sum);

  function each(x, y) {
    return [x - y, x * y, x / y, x % y, x ** y].map(String).join(',');
  }
  var operands = [undefined, null, true, false, 3, 2.5, -0];
  var seen = [];
  for (var round = 0; round < 400; round++) {
    var x = operands[round % 7], y = operands[(round * 3 + 1) % 7];
    var answer = each(x, y);
    if (round >= 393) seen.push(answer);
  }
  out.push(seen.join(' / '));
  // The same site given what it has not met, a string, an object with `valueOf`, a bigint.
  out.push(each('7', 2), each({ valueOf: function () { return 6; } }, null), each(true, '0x10'));
  try {
    out.push(each(5n, undefined));
  } catch (error) {
    out.push(error.constructor.name);
  }
  out.push(each(undefined, 4));

  // Strings of digits, the short way up to fifteen, Rust's parser past it, and what is no digit.
  var texts = ['0', '7', '007', '12', '123456789012345', '1234567890123456', '99999999999999999999', '', ' 12', '12 ', '1e3', '-5', '+5', '0x1f', '١٢', '12a', '.5', '5.'];
  var converted = [];
  for (var round = 0; round < 300; round++) {
    var text = texts[round % texts.length];
    var number = text % 1 === 0 ? text - 0 : text * 1;
    if (round >= 300 - texts.length) converted.push(String(number));
  }
  out.push(converted.join(','));
  // An index test over the keys `Object.keys` gives.
  function isIndex(n, t) {
    var r = typeof n;
    t = t == null ? 9007199254740991 : t;
    return !!t && ('number' == r || ('symbol' != r && /^(?:0|[1-9]\d*)$/.test(n))) && n > -1 && n % 1 == 0 && n < t;
  }
  var keys = Object.keys({ 0: 1, 1: 1, 12: 1, name: 1, length: 1, 4294967294: 1 }).concat(['00', '3', 7, -1, 1.5]);
  var indices = 0;
  for (var round = 0; round < 3000; round++) if (isIndex(keys[round % keys.length], round % 2 ? 13 : undefined)) indices++;
  out.push(indices);
  return out.join(' | ');
})();
