// `p.catch(g)` in compiled code on every promise state and handler kind, and with
// `Promise.prototype.then` replaced and restored.
"use strict";
const log = [];
let order = 0;
function note(tag) { order = (order * 31 + tag) | 0; }
function caught(p, i) { return p.catch(e => { note(i); return e; }); }
function bare(p) { return p.catch(); }
function odd(p) { return p.catch(17); }

function turn(i) {
  const kind = i % 3;
  let p;
  if (kind === 0) p = Promise.resolve(i);
  else if (kind === 1) p = Promise.reject(i);
  else p = new Promise(ok => Promise.resolve().then(() => ok(i)));
  caught(p, i).then(v => note(v + 1));
  bare(Promise.reject(i)).then(null, e => note(e + 2));
  odd(Promise.reject(i)).then(null, e => note(e + 3));
}
for (let i = 0; i < 6000; i++) turn(i);

const original = Promise.prototype.then;
Promise.prototype.then = function (a, b) { log.push("then called " + typeof a + " " + typeof b); return original.call(this, a, b); };
caught(Promise.reject(1), 1).then(v => log.push("caught " + v));
Promise.prototype.then = original;
caught(Promise.reject(2), 2).then(v => log.push("caught again " + v));
// A promise of another constructor's making, its own `then`.
class Mine extends Promise {}
const mine = caught(Mine.reject(3), 3);
log.push("subclass " + (mine instanceof Mine));
mine.then(v => log.push("mine " + v));
// A thenable that is no promise at all.
const fake = { then(a, b) { log.push("fake then " + typeof a); b(4); return "fake"; } };
log.push("fake answers " + Promise.prototype.catch.call(fake, () => {}));

for (let i = 0; i < 600; i++) turn(i);
// Read once every job has run.
globalThis.catchReport = () => "catch " + order + " " + log.join(",");
