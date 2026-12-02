// Writes through an inherited setter at polymorphic sites, called by compiled code, and setters
// that throw, are missing or reshape.
var log = 0;
class Base {
  get v() { return this._v; }
  set v(x) {
    if (x === 'boom') throw new Error('boom');
    if (x === 'grow') this.grown = 1;
    this._v = x;
    log++;
    return 'ignored';
  }
  get only() { return 7; }
}
var classes = [];
for (var c = 0; c < 12; c++) {
  classes.push(class extends Base {
    constructor() { super(); this['f' + c] = c; this._v = 0; }
  });
}
function make(i) { return new classes[i % 12](); }
function put(o, x) { return (o.v = x); }
function putStrict(o, x) { 'use strict'; o.only = x; }
function putOnly(o, x) { o.only = x; return o.only; }

var objs = [];
for (var i = 0; i < 1200; i++) objs.push(make(i));
var sum = 0, answers = 0;
for (var r = 0; r < 20; r++) {
  for (var i = 0; i < objs.length; i++) {
    if (put(objs[i], i) === i) answers++;
    sum += objs[i].v;
  }
}

var thrown = 0;
for (var i = 0; i < 300; i++) {
  try { put(objs[i], 'boom'); } catch (e) { if (e.message === 'boom') thrown++; }
}
var grown = 0;
for (var i = 0; i < 300; i++) { put(objs[i], 'grow'); if (objs[i].grown === 1) grown++; }

var sloppyOnly = 0, strictErrors = 0;
for (var i = 0; i < 300; i++) {
  if (putOnly(objs[i], 99) === 7) sloppyOnly++;
  try { putStrict(objs[i], 99); } catch (e) { if (e instanceof TypeError) strictErrors++; }
}

// The accessor replaced by a value on the prototype, every write is the object's own now.
Object.defineProperty(Base.prototype, 'v', { value: -1, writable: true, configurable: true });
var owned = 0;
for (var i = 0; i < 1200; i++) { put(objs[i], i + 1); if (Object.prototype.hasOwnProperty.call(objs[i], 'v')) owned++; }

// `__proto__`, whose setter is the engine's own, at a site of many layouts.
function reparent(o, p) { o.__proto__ = p; return Object.getPrototypeOf(o) === p; }
var marker = { marked: true }, reparented = 0;
for (var i = 0; i < 600; i++) if (reparent(make(i), marker) && make(i).marked === undefined) reparented++;

var megamorphicSettersResult = [sum, answers, log, thrown, grown, sloppyOnly, strictErrors, owned, reparented].join(' ');
