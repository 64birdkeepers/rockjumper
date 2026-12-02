// One text evaluated again by direct `eval`, in strict and sloppy callers, with closures, `this`,
// `arguments` and other scopes.
var out = [];
var text = "var made = []; let n = 0; function bump() { return ++n; } made.push(bump(), bump()); " +
  "var tag = typeof this === 'object' && this !== null ? this.tag : String(this); " +
  "({ made: made, last: bump(), tag: tag, args: typeof arguments === 'undefined' ? -1 : arguments.length, fn: bump })";
class Loader {
  constructor() { this.tag = 'loader'; }
  load() { 'use strict'; return eval(text); }
}
var loader = new Loader(), results = [];
for (var i = 0; i < 10; i++) { var r = loader.load(); results.push(r.made.join('') + r.last + r.tag + r.args + r.fn()); }
out.push(results.join(','));
function sloppy(a, b) { eval("var declared = (typeof declared === 'number' ? declared : 0) + a + b;"); return declared; }
var sums = [];
for (var i = 0; i < 5; i++) sums.push(sloppy(i, 1));
out.push(sums.join(','));
function* gen() { yield eval("1 + 1"); yield eval("typeof yieldy === 'undefined' ? 'no' : 'yes'"); }
function strictCaller() { 'use strict'; return eval("typeof this"); }
function sloppyCaller() { return eval("typeof this"); }
var kinds = [];
for (var i = 0; i < 3; i++) { kinds.push([...gen()].join('/'), strictCaller(), sloppyCaller()); }
out.push(kinds.join(','));
class Secret { #hidden = 42; peek() { return eval('this.#hidden'); } }
var secrets = [];
for (var i = 0; i < 3; i++) secrets.push(new Secret().peek());
out.push(secrets.join(','));
var broken = 'var = 1', errors = [];
for (var i = 0; i < 3; i++) { try { (function () { 'use strict'; eval(broken); })(); } catch (e) { errors.push(e.constructor.name); } }
out.push(errors.join(','));
var source = '';
for (var i = 0; i < 3; i++) source = (function () { 'use strict'; return eval('(function named(x) { return x * 2; })'); })().toString();
out.push(source);
var evalCacheResult = out.join(' | ');
