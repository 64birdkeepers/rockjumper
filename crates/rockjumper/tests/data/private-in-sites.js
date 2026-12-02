'use strict';
// `#x in o` at one site, against what the brand check answers: found and missing at one layout
// and at several, a primitive throwing, a proxy that has no private names of its own and one a
// base constructor stamped, two evaluations of one class, private methods and accessors, a layout
// learned missing that gains the name later, and a dictionary.
var privateInSitesResult = (function () {
  var failures = [];
  function expect(got, want, what) {
    if (got !== want && failures.length < 20) failures.push(what + ': ' + got + ' !== ' + want);
  }
  class A { #x = 1; static has(o) { return #x in o; } }
  class B { #x = 2; static has(o) { return #x in o; } }
  class M {
    #m() {}
    get #g() { return 1; }
    static hasM(o) { return #m in o; }
    static hasG(o) { return #g in o; }
  }
  function make(kind) {
    var a = new A();
    if (kind === 1) a.extra = 1;
    if (kind === 2) { a.p = 1; a.q = 2; }
    return a;
  }
  var kinds = [make(0), make(1), make(2), {}, { x: 1 }, [], function () {}, new B(), new M(),
    Object.create(A.prototype)];
  var wants = [true, true, true, false, false, false, false, false, false, false];
  for (var round = 0; round < 3000; round++) {
    for (var i = 0; i < kinds.length; i++) expect(A.has(kinds[i]), wants[i], 'A.has ' + i);
    expect(B.has(new B()), true, 'B');
    expect(B.has(new A()), false, 'B of A');
    expect(M.hasM(new M()), true, 'method');
    expect(M.hasG(new M()), true, 'getter');
    expect(M.hasM(kinds[0]), false, 'method missing');
  }
  // One layout only, found every time, then one never seen.
  var one = new A(), found = 0;
  for (var k = 0; k < 20000; k++) if (A.has(one)) found++;
  expect(found, 20000, 'one layout');
  expect(A.has({ y: 1, z: 2 }), false, 'a new layout');
  // A primitive is a TypeError, never false.
  var thrown = 0;
  for (var k = 0; k < 2000; k++) {
    try { A.has(k % 2 ? 1 : 'x'); } catch (e) { if (e instanceof TypeError) thrown++; }
  }
  expect(thrown, 2000, 'primitives');
  // A proxy has none of its target's, and has its own once a constructor stamped it.
  class Base { constructor(o) { return o; } }
  class Stamp extends Base { #s = 1; static has(o) { return #s in o; } }
  var proxied = new Proxy(new A(), {});
  for (var k = 0; k < 3000; k++) expect(A.has(proxied), false, 'proxy');
  var stampedProxy = new Proxy({}, {});
  new Stamp(stampedProxy);
  expect(Stamp.has(stampedProxy), true, 'stamped proxy');
  // Two evaluations of one class have different names.
  function makeClass() { return class { #y = 1; static has(o) { return #y in o; } }; }
  var C1 = makeClass(), C2 = makeClass();
  for (var k = 0; k < 5000; k++) {
    expect(C1.has(new C1()), true, 'C1');
    expect(C1.has(new C2()), false, 'C1 of C2');
    expect(C2.has(new C1()), false, 'C2 of C1');
  }
  // A layout learned missing that then gains the name, a plain object and a dictionary.
  var later = { a: 1 };
  for (var k = 0; k < 5000; k++) expect(Stamp.has(later), false, 'before the stamp');
  new Stamp(later);
  for (var k = 0; k < 5000; k++) expect(Stamp.has(later), true, 'after the stamp');
  var twin = { a: 2 };
  expect(Stamp.has(twin), false, 'the old layout still missing');
  var dict = {};
  for (var k = 0; k < 200; k++) dict['k' + k] = k;
  for (var k = 0; k < 150; k++) delete dict['k' + k];
  for (var k = 0; k < 3000; k++) expect(Stamp.has(dict), false, 'dictionary before');
  new Stamp(dict);
  for (var k = 0; k < 3000; k++) expect(Stamp.has(dict), true, 'dictionary after');
  return failures.length === 0 ? 'private in ok' : failures.join('\n');
})();
