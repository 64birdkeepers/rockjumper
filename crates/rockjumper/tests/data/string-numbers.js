// Digit strings at numeric sites converted in place by compiled code, while string orderings stay
// string comparisons.
var stringNumbersResult = (function () {
  var out = [];
  var Ut = /^(?:0|[1-9]\d*)$/;
  function isIndex(n, t) {
    var r = typeof n;
    t = t == null ? 9007199254740991 : t;
    return !!t && ('number' == r || ('symbol' != r && Ut.test(n))) && n > -1 && n % 1 == 0 && n < t;
  }
  var keys = Object.keys({ 0: 1, 1: 1, 12: 1, 345: 1, 6789: 1, 123456789: 1, name: 1 }).concat([7, '007', -1, 1.5]);
  var count = 0;
  for (var round = 0; round < 3000; round++) if (isIndex(keys[round % keys.length], round % 3 ? 400 : undefined)) count++;
  out.push(count);

  function arith(a, b) { return [a - b, a * b, a / b, a % b, a ** b, b - a].join(','); }
  var pairs = [['6', '2'], ['12', 3], [9, '3'], ['0', '5'], ['007', '2'], ['999999999', '1'], [4, 2]];
  var seen = [];
  for (var round = 0; round < 700; round++) {
    var p = pairs[round % pairs.length];
    var answer = arith(p[0], p[1]);
    if (round >= 700 - pairs.length) seen.push(answer);
  }
  out.push(seen.join(' / '));

  // An ordering with a string on one side, each site its own side, and then two strings at
  // the same sites, which compare as strings, `'10' < '9'`.
  function lessLeft(a, b) { return a < b; }
  function moreRight(a, b) { return a > b; }
  function atMostLeft(a, b) { return a <= b; }
  var lefts = ['10', '5', '123', '0', '9', '77'], rights = [9, 50, 122, 0, 10, 77];
  var ordered = '';
  for (var round = 0; round < 600; round++) {
    var i = round % 6;
    var answer = '' + (lessLeft(lefts[i], rights[i]) ? 1 : 0) + (moreRight(rights[i], lefts[i]) ? 1 : 0) + (atMostLeft(lefts[i], rights[i]) ? 1 : 0);
    if (round >= 594) ordered += answer + ',';
  }
  ordered += '|' + (lessLeft('10', '9') ? 1 : 0) + (moreRight('9', '10') ? 1 : 0) + (atMostLeft('10', '9') ? 1 : 0) + (lessLeft('abc', 'abd') ? 1 : 0);
  out.push(ordered);

  // What the in-place conversion leaves for, each at a fresh site that has converted digits.
  var two = String.fromCharCode(0x31, 0x32, 0x100).slice(0, 2);
  var long = '1234567890';
  var rope = '000000000000000000000000' + '12';
  var others = ['1.5', ' 12', '12 ', '1e3', '', '-5', '+5', '0x10', '12a', long, '١٢', two, rope, 'Infinity', '.5', '5.', '1/'];
  var converted = [];
  for (var i = 0; i < others.length; i++) {
    var site = new Function('a', 'b', 'return [a - b, a % b, b * a, a < b, b > a].join(",")');
    for (var round = 0; round < 300; round++) site('8', 2);
    converted.push(site(others[i], 2));
  }
  out.push(converted.join(' / '));
  var valued = { valueOf: function () { return 6; } };
  out.push(arith(valued, '3') + ':' + (lessLeft(valued, 7) ? 1 : 0) + ':' + (moreRight(7, valued) ? 1 : 0));
  try {
    out.push(arith(Symbol('s'), '1'));
  } catch (error) {
    out.push(error.constructor.name);
  }
  try {
    out.push(arith(5n, '1'));
  } catch (error) {
    out.push(error.constructor.name);
  }
  out.push(lessLeft(5n, 6) ? 1 : 0, lessLeft('6', 5n) ? 1 : 0);
  return out.join(' | ');
})();
