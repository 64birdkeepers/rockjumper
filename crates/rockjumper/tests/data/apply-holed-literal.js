// `f.apply(t, [, a])` and `Reflect.apply(f, t, [, a])` of a literal with holes: the callee gets
// `undefined` in a hole's place, or what a prototype holds there, never the hole itself.
var applyHoledLiteralResult = (function () {
  var failures = [];
  function expect(got, want, what) {
    if (got !== want && failures.length < 20) failures.push(what + ': ' + got + ' !== ' + want);
  }
  // The names `typeof` answers are what a build tells a function by.
  expect(typeof expect, 'function', 'typeof');
  function shown(a, b, c) {
    return arguments.length + ':' + String(a) + ',' + String(b) + ',' + String(c);
  }
  function summed(a, b) { return (a === undefined ? 0 : a) * 10 + (b === undefined ? 0 : b); }
  function leading(v) { return shown.apply(null, [, v]); }
  function middle(v) { return shown.apply(null, [v, , v + 1]); }
  function trailing(v) { return shown.apply(null, [v, , ]); }
  function only() { return shown.apply(null, [, , ]); }
  function reflected(v) { return Reflect.apply(shown, null, [, v]); }
  var apply = Reflect.apply;
  function aliased(v) { return apply(shown, null, [v, , v]); }
  function numbers(v) { return summed.apply(null, [, v]) + Reflect.apply(summed, null, [v, , ]); }
  function pushed(v) { var list = [, v]; list.push(7); return shown.apply(null, list); }
  function round(n) {
    expect(leading(n), '2:undefined,' + n + ',undefined', 'a leading hole');
    expect(middle(n), '3:' + n + ',undefined,' + (n + 1), 'a hole in the middle');
    expect(trailing(n), '2:' + n + ',undefined,undefined', 'a trailing hole');
    expect(only(), '2:undefined,undefined,undefined', 'only holes');
    expect(reflected(n), '2:undefined,' + n + ',undefined', 'Reflect.apply');
    expect(aliased(n), '3:' + n + ',undefined,' + n, 'Reflect.apply by another name');
    expect(numbers(n), n + n * 10, 'numbers');
    expect(pushed(n), '3:undefined,' + n + ',7', 'a holed list pushed to');
  }
  for (var n = 0; n < 6000; n++) round(n);
  // An element of a prototype shows through a hole.
  Array.prototype[0] = 'proto';
  Object.prototype[1] = 'object';
  try {
    for (n = 0; n < 3000; n++) {
      expect(leading(n), '2:proto,' + n + ',undefined', 'a prototype element through a hole');
      expect(middle(n), '3:' + n + ',object,' + (n + 1), 'an Object.prototype element');
      expect(reflected(n), '2:proto,' + n + ',undefined', 'the same by Reflect.apply');
      expect(only(), '2:proto,object,undefined', 'only holes over prototypes');
    }
  } finally {
    delete Array.prototype[0];
    delete Object.prototype[1];
  }
  for (n = 0; n < 3000; n++) round(n);
  return failures.length === 0 ? 'apply holed literal ok' : failures.join('; ');
})();
