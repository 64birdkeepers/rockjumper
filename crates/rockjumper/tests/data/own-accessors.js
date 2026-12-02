// Own accessors read and written at polymorphic sites through the shared table, then redefined with
// other functions.
var mods = [];
for (var m = 0; m < 16; m++) {
  var ex = {};
  ex['m' + m] = m;
  (function (v) {
    Object.defineProperty(ex, 'value', { configurable: true, enumerable: true, get: function () { return v; } });
  })(m);
  mods.push(ex);
}
function makeDebug(ns) {
  var override = null;
  function debug() {}
  debug['ns' + (ns.length % 5)] = ns;
  Object.defineProperty(debug, 'enabled', {
    configurable: true,
    get: function () { return override === null ? ns.length > 3 : override; },
    set: function (v) { override = v; }
  });
  return debug;
}
var loggers = [];
for (var i = 0; i < 40; i++) loggers.push(makeDebug('n' + 'x'.repeat(i % 7)));
function read(o) { return o.value; }
function on(d) { return d.enabled; }
function turn(d, v) { d.enabled = v; }
function putStrict(o, v) { 'use strict'; o.value = v; }

var s = 0;
for (var r = 0; r < 40000; r++) {
  s += read(mods[r & 15]);
  if (on(loggers[r % 40])) s++;
}
for (var i = 0; i < 40; i++) turn(loggers[i], i % 2 === 0);
var turned = 0;
for (var r = 0; r < 4000; r++) if (on(loggers[r % 40])) turned++;

// Redefined with other getters, deleted, made a value.
for (var m = 0; m < 16; m++) {
  (function (v) { Object.defineProperty(mods[m], 'value', { get: function () { return v * 10; } }); })(m);
}
var redefined = 0;
for (var r = 0; r < 4000; r++) redefined += read(mods[r & 15]);
delete mods[3].value;
Object.defineProperty(mods[5], 'value', { value: 'plain', writable: true });
var after = [read(mods[3]), read(mods[5]), read(mods[6])].join(',');

// A getter-only pair written, quietly in sloppy code, a TypeError in strict.
var strictErrors = 0;
for (var r = 0; r < 300; r++) {
  try { putStrict(mods[(r % 14) + 6 > 15 ? 6 : (r % 10) + 6], 1); } catch (e) { if (e instanceof TypeError) strictErrors++; }
}

// An heir reads the pair its prototype owns.
var heirs = 0;
for (var r = 0; r < 4000; r++) heirs += read(Object.create(mods[r & 7 | 8]));

var ownAccessorsResult = [s, turned, redefined, after, strictErrors, heirs].join(' ');
