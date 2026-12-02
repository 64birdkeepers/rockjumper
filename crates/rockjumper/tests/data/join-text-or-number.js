// `text + value` at sites that meet strings and numbers both, joined in compiled code: integers,
// doubles, negative zero, NaN and the infinities as their strings, on either side of the text,
// in a chain as a header line is built, and then a value that is neither, which the engine
// converts as it always has.
var joinTextOrNumberResult = (function () {
  var failures = [];
  function expect(got, want, what) {
    if (got !== want && failures.length < 20) failures.push(what + ': ' + got + ' !== ' + want);
  }
  function line(key, value) { return key + ': ' + value + '\r\n'; }
  function after(text, value) { return text + value; }
  function before(value, text) { return value + text; }
  var state = { header: '' };
  function store(key, value) { state.header += key + ': ' + value + '\r\n'; }
  var values = ['text/plain', 2, 'fody', 0, -1, 1.5, 4294967296, -0, NaN, Infinity, -Infinity,
    1e21, 1e-7, '', '0', 123456789];
  var texts = ['text/plain', '2', 'fody', '0', '-1', '1.5', '4294967296', '0', 'NaN', 'Infinity',
    '-Infinity', '1e+21', '1e-7', '', '0', '123456789'];
  function round(n) {
    var which = n & 15, value = values[which], text = texts[which];
    expect(line('k' + which, value), 'k' + which + ': ' + text + '\r\n', 'a line');
    expect(after('a', value), 'a' + text, 'text first');
    expect(before(value, 'z'), text + 'z', 'text last');
    expect(after('', value), text, 'an empty text first');
    expect(before(value, ''), text, 'an empty text last');
  }
  for (var n = 0; n < 8000; n++) round(n);
  for (n = 0; n < 2000; n++) {
    state.header = '';
    store('content-type', 'text/plain');
    store('content-length', n);
    store('server', 'fody');
    expect(state.header,
           'content-type: text/plain\r\ncontent-length: ' + n + '\r\nserver: fody\r\n',
           'three headers');
  }

  // What is neither: converted by the engine, in its order, an object's method called once.
  var calls = 0;
  var object = { toString: function () { calls++; return 'obj'; } };
  var valued = { valueOf: function () { return 7; } };
  var others = [undefined, null, true, false, object, [1, 2], 10n, valued];
  var otherTexts = ['undefined', 'null', 'true', 'false', 'obj', '1,2', '10', '7'];
  for (n = 0; n < 4000; n++) {
    var at = n & 7;
    expect(after('a', others[at]), 'a' + otherTexts[at], 'another value after');
    expect(before(others[at], 'z'), otherTexts[at] + 'z', 'another value before');
    expect(line('k', others[at]), 'k: ' + otherTexts[at] + '\r\n', 'another value in a line');
    expect(after('a', values[n & 15]), 'a' + texts[n & 15], 'and still the first kinds');
  }
  expect(calls, 1500, 'the method ran once a join');
  var symbol = Symbol('s'), refused = 0;
  for (n = 0; n < 200; n++) {
    try {
      after('a', symbol);
    } catch (error) {
      if (error instanceof TypeError) refused++;
    }
  }
  expect(refused, 200, 'a symbol is refused');
  // A site that only ever saw numbers after text, then a string, and one the other way round.
  function grows(text, value) { return text + value; }
  for (n = 0; n < 3000; n++) expect(grows('n', n), 'n' + String(n), 'numbers only');
  for (n = 0; n < 3000; n++) {
    expect(grows('n', n & 1 ? 's' : n), 'n' + (n & 1 ? 's' : String(n)), 'then both');
  }
  function shrinks(text, value) { return text + value; }
  for (n = 0; n < 3000; n++) expect(shrinks('s', 't' + n), 'st' + n, 'strings only');
  for (n = 0; n < 3000; n++) {
    expect(shrinks('s', n & 1 ? 0.5 : 't'), n & 1 ? 's0.5' : 'st', 'then both');
  }
  return failures.length === 0 ? 'join text or number ok' : failures.join('; ');
})();
