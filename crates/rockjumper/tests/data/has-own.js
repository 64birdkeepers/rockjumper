// `hasOwnProperty` from compiled code answered by the shared table for ordinary objects, and the
// engine for everything else.
var hasOwnResult = (function () {
  var out = [];
  var hop = Object.prototype.hasOwnProperty;
  function viaCall(o, k) { return hop.call(o, k); }
  function viaMethod(o, k) { return o.hasOwnProperty(k); }
  function wrapped(o) { return hop.call(o, '__wrapped__'); }
  function b(x) { return x ? 1 : 0; }

  var sym = Symbol('s'), other = Symbol('t');
  var proto = { inherited: 1, get getter() { return 1; } };
  proto[other] = 1;
  var plain = Object.create(proto);
  plain.a = 1;
  plain[sym] = 2;
  plain.__wrapped__ = 3;
  var withGetter = Object.create(proto, { own: { get: function () { return 2; }, enumerable: true } });
  var bare = Object.create(null);
  bare.a = 1;
  var Point = class { constructor() { this.x = 1; } m() { return 1; } };
  var numbered = { '1.5': 1, '01': 2, '-0': 3, 0: 4 };
  var cases = [
    [plain, 'a'], [plain, 'inherited'], [plain, 'getter'], [plain, 'missing'], [plain, sym], [plain, other],
    [plain, '__wrapped__'], [withGetter, 'own'], [withGetter, 'getter'], [withGetter, 'inherited'],
    [bare, 'a'], [bare, 'b'],
    [[1, , 3], 0], [[1, , 3], 1], [[1, , 3], '2'], [[1, , 3], 'length'], [[1, 2], 'push'],
    ['abc', 'length'], ['abc', 1], ['abc', '5'], [5, 'toFixed'], [true, 'valueOf'],
    [function f() {}, 'prototype'], [() => 1, 'prototype'], [function g() {}, 'name'], [Math.max, 'length'],
    [numbered, '1.5'], [numbered, '01'], [numbered, '-0'], [numbered, 0], [numbered, '0'], [numbered, 1],
    [globalThis, 'Array'], [globalThis, 'nothingHere'], [new Point(), 'x'], [new Point(), 'm'], [Point.prototype, 'm'],
    [new Map(), 'size'], [/re/g, 'lastIndex'], [/re/g, 'flags'], [new Error('e'), 'message'],
  ];
  var seen = [];
  for (var round = 0; round < 300; round++) {
    var row = '';
    for (var i = 0; i < cases.length; i++) {
      var c = cases[i];
      row += b(viaCall(c[0], c[1]));
      try {
        row += b(viaMethod(c[0], c[1]));
      } catch (error) {
        row += 'E';
      }
    }
    if (round === 0 || round === 299) seen.push(row);
  }
  out.push(seen.join(' '));

  // Names added and deleted while the loop runs, a layout's own names never change, so each
  // answer after a change is a new layout's.
  var o = { a: 1 };
  var trail = '';
  for (var round = 0; round < 400; round++) {
    if (round === 100) o.b = 2;
    if (round === 200) delete o.a;
    if (round === 300) {
      o.a = 3;
      delete o.b;
      o.__wrapped__ = 1;
    }
    var r = b(viaCall(o, 'a')) + '' + b(viaCall(o, 'b')) + b(wrapped(o));
    if (round % 50 === 0) trail += r + ',';
  }
  out.push(trail);

  // The prototype gaining and losing the names asked about, nothing of the child's own changes.
  var parent = {};
  var child = Object.create(parent);
  child.mine = 1;
  var inherited = '';
  for (var round = 0; round < 300; round++) {
    if (round === 100) parent.mine = 5;
    if (round === 150) parent.theirs = 1;
    if (round === 200) delete parent.mine;
    var r = b(viaCall(child, 'mine')) + '' + b(viaCall(child, 'theirs')) + b(viaCall(parent, 'theirs'));
    if (round % 50 === 0) inherited += r + ',';
  }
  out.push(inherited);

  // A getter defined over a slot of the object's own, and a slot over a getter, still its own.
  var reconfigured = { a: 1 };
  var flips = '';
  for (var round = 0; round < 300; round++) {
    if (round === 100) Object.defineProperty(reconfigured, 'a', { get: function () { return 9; }, configurable: true });
    if (round === 200) Object.defineProperty(reconfigured, 'a', { value: 2, configurable: true });
    if (round % 50 === 0) flips += b(viaCall(reconfigured, 'a')) + '' + reconfigured.a + ',';
    else viaCall(reconfigured, 'a');
  }
  out.push(flips);

  // A proxy answers for itself, its trap called each time.
  var traps = 0;
  var proxy = new Proxy({ a: 1 }, {
    getOwnPropertyDescriptor: function (target, key) {
      traps++;
      return Reflect.getOwnPropertyDescriptor(target, key);
    },
  });
  var proxied = '';
  for (var round = 0; round < 300; round++) {
    var r = viaCall(round % 3 ? plain : proxy, round % 2 ? 'a' : 'zz');
    if (round >= 290) proxied += b(r);
  }
  out.push(proxied + ':' + traps);

  // The key converted first, with its effects, and then the receiver, which throws for null.
  var log = [];
  var key = { toString: function () { log.push('key'); return 'a'; } };
  var conversions = 0, thrown = 0;
  for (var round = 0; round < 300; round++) {
    var target = round % 100 === 99 ? null : plain;
    try {
      var r = viaCall(target, round % 10 === 9 ? key : 'a');
      if (round >= 295) log.push(b(r));
    } catch (error) {
      thrown++;
      log.push(error.constructor.name);
    }
  }
  for (var i = 0; i < log.length; i++) if (log[i] === 'key') conversions++;
  out.push(conversions + ' ' + thrown + ' ' + log.slice(-9).join(','));

  // Strings that spell a name without being the one the layout holds.
  var pa = 'a';
  var names = ['ab', pa + 'b', 'xab'.slice(1), String.fromCharCode(97, 98), ['a', 'b'].join(''), 'a' + pa];
  var spelled = { ab: 1 };
  var forwarded = '';
  for (var round = 0; round < 300; round++) {
    var r = viaCall(spelled, names[round % 6]);
    if (round >= 294) forwarded += b(r);
  }
  out.push(forwarded);

  // A layout one object holds alone, past the size layouts are shared up to.
  var big = {};
  for (var i = 0; i < 1100; i++) big['k' + i] = i;
  var bigTrail = '';
  for (var round = 0; round < 300; round++) {
    if (round === 150) {
      delete big.k5;
      big.extra = 1;
    }
    if (round === 225) big.k5 = 5;
    var r = b(viaCall(big, 'k5')) + '' + b(viaCall(big, 'extra')) + b(viaCall(big, 'k1099')) + b(viaCall(big, 'k1100'));
    if (round === 149 || round === 224 || round === 299) bigTrail += r + ',';
  }
  out.push(bigTrail);

  // A function's own names by constant key while the name is added, and sloppy `caller` and
  // `arguments` beside strict ones.
  function sloppyFn(a) { return a; }
  function strictFn(a) { 'use strict'; return a; }
  var Holder = function () {};
  class Static { static field = 1; static method() { return 1; } }
  var bound = sloppyFn.bind(null, 1);
  var arrow = function () { return () => 1; }();
  function placeholder(f) { return hop.call(f, 'placeholder'); }
  function callerOf(f) { return hop.call(f, 'caller'); }
  function argumentsOf(f) { return hop.call(f, 'arguments'); }
  function named(f) { return hop.call(f, 'name') ? 1 : 0; }
  function prototypeOf(f) { return hop.call(f, 'prototype') ? 1 : 0; }
  var functions = [sloppyFn, strictFn, Holder, Static, bound, arrow, Math.max, Object, plain];
  var functionTrail = '';
  for (var round = 0; round < 400; round++) {
    if (round === 200) Holder.placeholder = Holder;
    if (round === 300) delete Holder.placeholder;
    var row = '';
    for (var i = 0; i < functions.length; i++) {
      var f = functions[i];
      var names = Object.getOwnPropertyNames(f);
      row += b(placeholder(f)) + '' + b(callerOf(f) === names.includes('caller')) + b(argumentsOf(f) === names.includes('arguments')) + named(f) + prototypeOf(f) + b(wrapped(f)) + b(hop.call(f, 'field')) + b(viaCall(f, 'method')) + '.';
    }
    if (round % 100 === 99 || round === 0) functionTrail += row + ',';
  }
  out.push(functionTrail);

  // An `arguments` object, mapped and not.
  function sloppy(a) { return b(viaCall(arguments, 0)) + '' + b(viaCall(arguments, 'length')) + b(viaCall(arguments, 'callee')) + b(viaCall(arguments, 3)); }
  function strict(a) { 'use strict'; return b(viaCall(arguments, 0)) + '' + b(viaCall(arguments, 'length')) + b(viaCall(arguments, 'callee')) + b(viaCall(arguments, 3)); }
  var argued = '';
  for (var round = 0; round < 300; round++) {
    var r = sloppy(1, 2) + strict(1, 2);
    if (round === 299) argued = r;
  }
  out.push(argued);
  return out.join(' | ');
})();
