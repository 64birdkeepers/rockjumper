// Pending promises adopted by the jobs thunk, chains of several depths, rejections and double
// adoption, every reaction in the specified order.
"use strict";
let order = 0, log = [];
function note(t) { order = (order * 31 + t) | 0; }
function later(v, ticks) { let p = Promise.resolve(v); for (let i = 0; i < ticks; i++) p = p.then(x => x); return p; }
function chain(i) {
  const pending = later(i, i % 4);
  return Promise.resolve(i).then(v => { note(v); return pending; }).then(v => { note(v + 1000); return i % 3 ? later(v, 2) : Promise.reject(v); }).then(v => note(v + 2000), e => note(e + 3000));
}
for (let i = 0; i < 2000; i++) chain(i);
// A pending thenable rejected after it was adopted, the adopter rejects, nothing reported
// unhandled.
let rej; const p = new Promise((_, r) => rej = r);
Promise.resolve().then(() => p).then(() => log.push("no"), e => log.push("rejected " + e));
Promise.resolve().then(() => rej(7));
// The same pending promise adopted twice.
let ok; const q = new Promise(r => ok = r);
Promise.resolve().then(() => q).then(v => log.push("a " + v));
Promise.resolve().then(() => q).then(v => log.push("b " + v));
Promise.resolve().then(() => Promise.resolve().then(() => ok(5)));
for (let i = 0; i < 300; i++) chain(i);
// Read once every job has run.
globalThis.adoptReport = () => "adopt " + order + " " + log.join(",");
