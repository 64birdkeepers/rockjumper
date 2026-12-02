// `Promise.resolve(x)` of objects without `then` in a hot loop, then a `then` added, a getter, a
// prototype swap and an own `then`.
"use strict";
const log = [];
function Plain() {}
const plain = new Plain();
const record = { a: 1 };
function resolveOf(x) { return Promise.resolve(x); }

let fulfilled = 0;
let order = 0;
function turn(i) {
  const x = i & 1 ? plain : record;
  resolveOf(x).then(v => { fulfilled += v === x ? 1 : 0; order = (order * 31 + i) | 0; });
}
for (let i = 0; i < 20000; i++) turn(i);

// A `then` on the prototype, the same layout must now adopt.
Plain.prototype.then = function (ok) { log.push("proto then"); ok(7); };
resolveOf(plain).then(v => log.push("adopted " + v));
// Gone again, by deletion, fulfils with the object itself.
delete Plain.prototype.then;
resolveOf(plain).then(v => log.push("plain again " + (v === plain)));
// A getter on `Object.prototype`, read once per resolve.
let reads = 0;
Object.defineProperty(Object.prototype, "then", { configurable: true, get() { reads++; return undefined; } });
resolveOf(record).then(v => log.push("getter read " + reads + " " + (v === record)));
delete Object.prototype.then;
// An own `then`, which reshapes the one object.
const own = { a: 2 };
resolveOf(own).then(() => {});
own.then = ok => { log.push("own then"); ok(9); };
resolveOf(own).then(v => log.push("own adopted " + v));
// A prototype swapped for one with a `then`.
const swapped = new Plain();
resolveOf(swapped).then(() => {});
Object.setPrototypeOf(swapped, { then(ok) { log.push("swapped then"); ok(11); } });
resolveOf(swapped).then(v => log.push("swapped adopted " + v));
// An array, which has its names in its layout too.
resolveOf([1, 2]).then(v => log.push("array " + v.length));

for (let i = 0; i < 2000; i++) turn(i);
// Read once every job has run.
globalThis.thenlessReport = () => "thenless " + fulfilled + " " + order + " " + log.join(",");
