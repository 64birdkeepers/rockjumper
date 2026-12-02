'use strict';
// Bound functions with arguments of their own, called from compiled code at sites that meet many
// of them: the bound `this`, the bound arguments and then the caller's, for one bound argument
// and for more than the compiled way lays out itself, with few and with many of the caller's,
// through a bound function of a bound function, of a native, of `call` and of a generator, and
// down a chain deeper than the stack, which is refused as any other recursion that deep is.
var boundArgumentsResult = (function () {
  var failures = [];
  function expect(got, want, what) {
    if (got !== want && failures.length < 20) failures.push(what + ': ' + got + ' !== ' + want);
  }
  function show() {
    var out = (this && this.tag ? this.tag : typeof this) + ':' + arguments.length;
    for (var i = 0; i < arguments.length; i++) out += ',' + arguments[i];
    return out;
  }
  function sum(a, b, c) { return this.base + a + (b | 0) + (c | 0); }
  function sloppy() { return typeof this; }
  var sloppyThis = new Function('return typeof this + ":" + arguments.length;');
  var targets = [];
  for (var t = 0; t < 8; t++) targets.push({ tag: 't' + t, base: t });

  // One bound argument, eight functions at one site.
  var one = [];
  for (t = 0; t < 8; t++) one.push(show.bind(targets[t], 'b' + t));
  // From none to twelve bound arguments, past what is laid out in place.
  var many = [];
  for (t = 0; t <= 12; t++) {
    var args = [targets[t & 7]];
    for (var a = 0; a < t; a++) args.push('b' + a);
    many.push(show.bind.apply(show, args));
  }
  // Bound again, with and without more arguments, and three deep.
  var twice = [];
  for (t = 0; t < 8; t++) {
    twice.push(t & 1 ? one[t].bind(null, 'c' + t) : one[t].bind(null));
  }
  var thrice = twice.map(function (f, at) { return f.bind(undefined, 'd' + at, 'e'); });
  // Numbers through a body that reads its parameters.
  var sums = [];
  for (t = 0; t < 8; t++) sums.push(sum.bind(targets[t], 10 * t));
  // A native, `call` itself, a sloppy body given a primitive, and a generator.
  var natives = [
    Math.max.bind(null, 3), Math.min.bind(null, 3), String.prototype.concat.bind('s', 'x'),
    Array.prototype.concat.bind([0], [1]),
  ];
  var nativeAnswers = ['3', '1', 'sx2', '0,1,3'];
  var called = Function.prototype.call.bind(show, targets[1], 'first');
  var primitive = sloppyThis.bind(7, 1);
  function* counted(a, b) { yield a + b; yield this.tag; }
  var generating = counted.bind(targets[2], 40);

  function expected(tag, bound, passed) {
    var all = bound.concat(passed);
    return tag + ':' + all.length + (all.length ? ',' + all.join(',') : '');
  }
  function round(n) {
    var which = n & 7;
    expect(one[which](n), 't' + which + ':2,b' + which + ',' + n, 'one bound argument');
    expect(one[which](), 't' + which + ':1,b' + which, 'one bound, none passed');
    expect(one[which](n, 2, 3, 4), 't' + which + ':5,b' + which + ',' + n + ',2,3,4',
           'one bound, four passed');
    var count = n % 13, bound = [];
    for (var a = 0; a < count; a++) bound.push('b' + a);
    var tag = 't' + (count & 7);
    expect(many[count](n, 'z'), expected(tag, bound, [n, 'z']), count + ' bound arguments');
    expect(many[count](), expected(tag, bound, []), count + ' bound, none passed');
    var tail = which & 1 ? ',c' + which : '';
    var front = ',b' + which + tail;
    expect(twice[which](n), 't' + which + ':' + (which & 1 ? 3 : 2) + front + ',' + n,
           'bound twice');
    expect(thrice[which](n),
           't' + which + ':' + (which & 1 ? 5 : 4) + front + ',d' + which + ',e,' + n,
           'bound three times');
    expect(sums[which](n, 1), which + 10 * which + n + 1, 'a sum');
    expect(String(natives[n & 3](n & 3)), nativeAnswers[n & 3], 'a native bound');
    expect(called(n), 't1:2,first,' + n, 'call bound');
    expect(primitive(n, 2), 'object:3', 'a sloppy body and a primitive');
    var made = generating(n);
    expect(made.next().value, 40 + n, 'a generator bound');
    expect(made.next().value, 't2', 'a generator bound, its this');
  }
  for (var n = 0; n < 6000; n++) round(n);

  // Seventeen and forty of the caller's, past what is laid out in place.
  var wide = [];
  for (n = 0; n < 40; n++) wide.push(n);
  for (n = 0; n < 300; n++) {
    var f = one[n & 7];
    var head = 't' + (n & 7) + ':';
    expect(f(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16),
           head + '18,b' + (n & 7) + ',0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16',
           'seventeen passed');
    expect(f.apply(null, wide), head + '41,b' + (n & 7) + ',' + wide.join(','), 'forty passed');
  }

  // A chain far deeper than the stack is a RangeError, or answers, and never anything else.
  var deep = show.bind(targets[0], 'x');
  for (n = 0; n < 200000; n++) deep = deep.bind(null, n & 1 ? 'y' : undefined);
  var outcome;
  try {
    outcome = typeof deep('z');
  } catch (error) {
    outcome = error instanceof RangeError ? 'RangeError' : 'other ' + error;
  }
  expect(outcome === 'RangeError' || outcome === 'string', true,
         'a chain deeper than the stack: ' + outcome);
  // A throw from the target comes through with the area given back.
  function thrower(a, b) {
    if (b > 2990) throw new Error('thrown ' + a + b);
    return b;
  }
  var throwing = [thrower.bind(null, 'p'), thrower.bind(null, 'q')];
  var caught = 0;
  for (n = 0; n < 3000; n++) {
    try {
      throwing[n & 1](n);
    } catch (error) {
      caught++;
      expect(error.message, 'thrown ' + (n & 1 ? 'q' : 'p') + n, 'a throw through a bound call');
    }
  }
  expect(caught, 9, 'throws caught');
  return failures.length === 0 ? 'bound arguments ok' : failures.join('; ');
})();
