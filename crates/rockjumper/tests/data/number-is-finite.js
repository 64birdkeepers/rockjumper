// `Number.isFinite(value)` answered in compiled code for whatever comes: finite and other
// numbers, and every value that is no number, false with nothing converted, so no method of an
// object is called and no symbol or bigint is refused.
var numberIsFiniteResult = (function () {
  var failures = [];
  function expect(got, want, what) {
    if (got !== want && failures.length < 20) failures.push(what + ': ' + got + ' !== ' + want);
  }
  var calls = 0;
  var object = {
    valueOf: function () { calls++; return 1; },
    toString: function () { calls++; return '1'; },
  };
  var values = [0, 1, -1, 1.5, -0, 2147483648, 1e308, -1e308, 5e-324, NaN, Infinity, -Infinity,
    '1', '', 'x', null, undefined, true, false, object, [1], 10n, Symbol('s'), new Number(1),
    function () {}, 4294967295];
  var answers = [true, true, true, true, true, true, true, true, true, false, false, false,
    false, false, false, false, false, false, false, false, false, false, false, false,
    false, true];
  var isFinite = Number.isFinite;
  function direct(value) { return Number.isFinite(value); }
  function aliased(value) { return isFinite(value); }
  function counted(n) {
    var s = 0;
    for (var i = 0; i < n; i++) { if (Number.isFinite(i)) s++; }
    return s;
  }
  function halves(n) {
    var s = 0;
    for (var i = 0; i < n; i++) { if (isFinite(i / 2)) s++; }
    return s;
  }
  function none() { return Number.isFinite(); }
  function two(value) { return Number.isFinite(value, 1); }
  function round(n) {
    var which = n % values.length;
    expect(direct(values[which]), answers[which], 'value ' + which);
    expect(aliased(values[which]), answers[which], 'value ' + which + ' through a variable');
    expect(two(values[which]), answers[which], 'value ' + which + ' with a second argument');
  }
  for (var n = 0; n < 12000; n++) round(n);
  expect(calls, 0, 'nothing is converted');
  expect(counted(5000), 5000, 'a counting loop');
  expect(halves(5000), 5000, 'a loop of doubles');
  for (n = 0; n < 3000; n++) expect(none(), false, 'no argument');
  // A site that only met numbers, and then the rest.
  function grows(value) { return Number.isFinite(value); }
  for (n = 0; n < 5000; n++) expect(grows(n), true, 'numbers only');
  for (n = 0; n < 5000; n++) {
    var at = n % values.length;
    expect(grows(values[at]), answers[at], 'then value ' + at);
  }
  // The built-in replaced is what runs, and put back it answers again.
  var original = Number.isFinite;
  Number.isFinite = function () { return 'mine'; };
  expect(direct(1), 'mine', 'a replaced built-in');
  expect(aliased(Infinity), false, 'the variable keeps the built-in');
  Number.isFinite = original;
  for (n = 0; n < 3000; n++) {
    expect(direct(n & 1 ? n : 'n'), (n & 1) === 1, 'the built-in put back');
  }
  return failures.length === 0 ? 'number is finite ok' : failures.join('; ');
})();
