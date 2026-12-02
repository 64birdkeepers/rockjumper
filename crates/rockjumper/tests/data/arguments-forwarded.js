// `f.apply(t, arguments)` and `Reflect.apply(f, t, arguments)` in functions with parameters,
// which hand on the caller's words where the body is strict and build the object otherwise. The
// words are what the caller passed, whatever the body assigned to its parameters since, while a
// sloppy body's mapped `arguments` follows them. A sloppy body whose parameters the program
// writes nowhere hands the words on too, its object made by a write through it, a call it is
// given to or a read after. The names `p`, `q`, `r` and `w` are written only where a case says.
// An object made earlier, a function that is not callable, an `apply` of the function's own and
// a call of something else all go the long way.
var argumentsForwardedResult = (function () {
  var failures = [];
  function expect(got, want, what) {
    if (got !== want && failures.length < 20) failures.push(what + ': ' + got + ' !== ' + want);
  }
  function show() {
    'use strict';
    var out = (this && this.tag ? this.tag : typeof this) + ':' + arguments.length;
    for (var i = 0; i < arguments.length; i++) out += ',' + arguments[i];
    return out;
  }
  var ReflectApply = Reflect.apply;
  var receiver = { tag: 'r' };

  function strictOne(a) { 'use strict'; return show.apply(this, arguments); }
  function strictTwo(a, b) { 'use strict'; return show.apply(this, arguments); }
  function strictAssigned(a, b) {
    'use strict';
    a = 'changed';
    b = a;
    return show.apply(this, arguments);
  }
  function strictCaptured(a) {
    'use strict';
    var set = function () { a = 'inner'; };
    set();
    return show.apply(this, arguments) + '|' + a;
  }
  function strictReflect(a) { 'use strict'; return Reflect.apply(show, this, arguments); }
  function strictPrimordial(a, b) { 'use strict'; return ReflectApply(show, this, arguments); }
  function strictPrimordialAssigned(a) {
    'use strict';
    a = 'changed';
    return ReflectApply(show, this, arguments);
  }
  function sloppyAssigned(a, b) { a = 'changed'; return show.apply(this, arguments); }
  function sloppyPrimordialAssigned(a, b) {
    a = 'changed';
    return ReflectApply(show, this, arguments);
  }
  function sloppyNone() { return ReflectApply(show, this, arguments); }
  function sloppyUnwritten(p, q) { return show.apply(this, arguments); }
  function sloppyUnwrittenReflect(p) { return Reflect.apply(show, this, arguments); }
  function sloppyUnwrittenPrimordial(p, q) { return ReflectApply(show, this, arguments) + '|' + q; }
  function sloppyThroughObject(p) {
    arguments[0] = 'through';
    return show.apply(this, arguments) + '|' + p;
  }
  function touch(list) { list[0] = 'touched'; }
  function sloppyGivenAway(p, q) {
    touch(arguments);
    return ReflectApply(show, this, arguments) + '|' + p;
  }
  function sloppyMadeAfter(p) {
    var forwarded = show.apply(this, arguments);
    var held = arguments;
    held[0] = 'late';
    return forwarded + '|' + p;
  }
  function sloppyWrittenInside(w) {
    (function () { w = 'inner'; })();
    return show.apply(this, arguments) + '|' + w;
  }
  function sloppyDuplicate(r, r) { return show.apply(this, arguments) + '|' + r; }
  function sloppyDeclared(d1) {
    function d1() {}
    return ReflectApply(show, this, arguments).slice(0, 15) + '|' + typeof d1;
  }
  function sloppyVar(d2) { var d2 = 'v'; return show.apply(this, arguments) + '|' + d2; }
  function sloppyForIn(d3) { for (var d3 in { k: 1 }) {} return show.apply(this, arguments); }
  function sloppyInBlock(d4) {
    { function d4() {} }
    return show.apply(this, arguments) + '|' + typeof d4;
  }
  function strictMade(a) {
    'use strict';
    var held = arguments;
    held[0] = 'written';
    held.length = 3;
    held[2] = 'added';
    return show.apply(this, arguments) + '|' + ReflectApply(show, this, arguments);
  }
  function strictTarget(target, a) { 'use strict'; return ReflectApply(target, this, arguments); }
  function strictOther(other, a) { 'use strict'; return other(show, this, arguments); }
  function ownApply(a) { 'use strict'; return withApply.apply(this, arguments); }
  function withApply() { return 'never'; }
  withApply.apply = function (t, list) { return 'own:' + list.length + ':' + (t === receiver); };
  var strictDefault = (function () {
    'use strict';
    return function (a, b = 'dflt') {
      a = 'changed';
      return show.apply(this, arguments) + '|' + b;
    };
  })();
  function* strictGenerator(a, b) {
    'use strict';
    a = 'changed';
    yield show.apply(this, arguments);
  }
  // After a yield the words are the ones the generator was called with, and by Reflect.apply too.
  function* strictResumed(a, b) {
    'use strict';
    a = yield 'first';
    b = 'changed';
    yield show.apply(this, arguments);
    yield ReflectApply(show, this, arguments);
  }
  var strictArrowOwner = function (a) {
    'use strict';
    var arrow = (x) => show.apply(this, arguments);
    return arrow('ignored');
  };
  function wrapper(a, b, c) { 'use strict'; return strictTwo.apply(this, arguments); }
  function wrapperReflect(a) {
    'use strict';
    return ReflectApply(strictPrimordial, this, arguments);
  }

  function counts(f, t, list) { return list.length + ':' + (f === show); }
  function round(n) {
    expect(strictOne.call(receiver), 'r:0', 'strict one, none');
    expect(strictOne.call(receiver, n), 'r:1,' + n, 'strict one, one');
    expect(strictOne.call(receiver, n, 2, 3), 'r:3,' + n + ',2,3', 'strict one, three');
    expect(strictTwo.call(receiver, n), 'r:1,' + n, 'strict two, one');
    expect(strictTwo.call(undefined, 1, 2), 'undefined:2,1,2', 'strict two, no receiver');
    expect(strictAssigned.call(receiver, n, 2, 3), 'r:3,' + n + ',2,3', 'strict assigned');
    expect(strictCaptured.call(receiver, n), 'r:1,' + n + '|inner', 'strict captured');
    expect(strictReflect.call(receiver, n, 2), 'r:2,' + n + ',2', 'strict Reflect.apply');
    expect(strictPrimordial.call(receiver, n), 'r:1,' + n, 'strict ReflectApply, one');
    expect(strictPrimordial.call(receiver, n, 2, 3), 'r:3,' + n + ',2,3', 'strict ReflectApply');
    expect(strictPrimordialAssigned.call(receiver, n, 2),
           'r:2,' + n + ',2', 'ReflectApply assigned');
    expect(sloppyAssigned.call(receiver, n, 2), 'r:2,changed,2', 'sloppy assigned');
    expect(sloppyAssigned.call(receiver), 'r:0', 'sloppy assigned, none');
    expect(sloppyPrimordialAssigned.call(receiver, n, 2), 'r:2,changed,2', 'sloppy ReflectApply');
    expect(sloppyNone.call(receiver, n, 2), 'r:2,' + n + ',2', 'sloppy no params');
    expect(sloppyUnwritten.call(receiver, n, 2), 'r:2,' + n + ',2', 'sloppy unwritten');
    expect(sloppyUnwritten.call(receiver), 'r:0', 'sloppy unwritten, none');
    expect(sloppyUnwritten.call(receiver, n), 'r:1,' + n, 'sloppy unwritten, fewer');
    expect(sloppyUnwritten.call(receiver, n, 2, 3), 'r:3,' + n + ',2,3', 'sloppy unwritten, more');
    expect(sloppyUnwrittenReflect.call(receiver, n, 2), 'r:2,' + n + ',2',
           'sloppy unwritten Reflect.apply');
    expect(sloppyUnwrittenPrimordial.call(receiver, n), 'r:1,' + n + '|undefined',
           'sloppy unwritten ReflectApply');
    expect(sloppyThroughObject.call(receiver, n), 'r:1,through|through', 'sloppy written through');
    expect(sloppyThroughObject.call(receiver), 'r:0|undefined', 'sloppy written through, none');
    expect(sloppyGivenAway.call(receiver, n, 2), 'r:2,touched,2|touched', 'sloppy given away');
    expect(sloppyMadeAfter.call(receiver, n), 'r:1,' + n + '|late', 'sloppy made after');
    expect(sloppyWrittenInside.call(receiver, n), 'r:1,inner|inner', 'sloppy written inside');
    expect(sloppyDuplicate.call(receiver, n, 2), 'r:2,' + n + ',2|2', 'sloppy duplicate');
    expect(sloppyDeclared.call(receiver, n), 'r:1,function d1|function', 'sloppy declared');
    expect(sloppyVar.call(receiver, n), 'r:1,v|v', 'sloppy var');
    expect(sloppyForIn.call(receiver, n), 'r:1,k', 'sloppy for in');
    expect(sloppyInBlock.call(receiver, n), 'r:1,' + n + '|number', 'sloppy block function');
    expect(strictMade.call(receiver, n), 'r:3,written,undefined,added|r:3,written,undefined,added',
           'made earlier');
    expect(strictTarget.call(receiver, show, n), 'r:2,' + show + ',' + n,
           'target from a parameter');
    expect(strictOther.call(receiver, counts, n),
           '2:true', 'another function called');
    expect(ownApply.call(receiver, n, 2), 'own:2:true', 'an apply of its own');
    expect(strictDefault.call(receiver, n), 'r:1,' + n + '|dflt', 'a default');
    expect(strictGenerator.call(receiver, n, 2).next().value, 'r:2,' + n + ',2', 'a generator');
    var resumed = strictResumed.call(receiver, n, 2, 3);
    resumed.next();
    expect(resumed.next('sent').value, 'r:3,' + n + ',2,3', 'a generator resumed');
    expect(resumed.next().value, 'r:3,' + n + ',2,3', 'a generator resumed, Reflect.apply');
    expect(strictArrowOwner.call(receiver, n, 2), 'r:2,' + n + ',2', 'an arrow in it');
    expect(wrapper.call(receiver, n, 2, 3), 'r:3,' + n + ',2,3', 'forwarded twice');
    expect(wrapperReflect.call(receiver, n, 2), 'r:2,' + n + ',2', 'forwarded twice by Reflect');
  }
  for (var n = 0; n < 6000; n++) round(n);

  // What is not a function is refused as apply and Reflect.apply refuse it, compiled or not.
  function refused(run) {
    try {
      run();
      return 'no error';
    } catch (error) {
      return error instanceof TypeError ? 'TypeError' : 'other';
    }
  }
  for (n = 0; n < 200; n++) {
    expect(refused(function () { strictTarget.call(receiver, 5, 1); }),
           'TypeError', 'a number as the target');
    expect(refused(function () { strictTarget.call(receiver, {}, 1); }),
           'TypeError', 'an object as the target');
  }
  // A site that has only forwarded meets another function, and a replaced Reflect.apply.
  expect(strictOther.call(receiver, ReflectApply, 7),
         'r:2,' + ReflectApply + ',7', 'the same site, Reflect.apply');
  var kept = Reflect.apply;
  Reflect.apply = function () { return 'replaced'; };
  expect(strictReflect.call(receiver, 1), 'replaced', 'Reflect.apply replaced');
  Reflect.apply = kept;
  expect(strictReflect.call(receiver, 1), 'r:1,1', 'Reflect.apply back');
  return failures.length === 0 ? 'arguments forwarded ok' : failures.join('; ');
})();
