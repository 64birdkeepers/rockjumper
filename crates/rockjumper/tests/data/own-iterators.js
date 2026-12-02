// `for…of` over the program's own iterators stepped by compiled code, throwing, non-object and
// bound `next`, `return` and early ends.
"use strict";
const log = [];
function counting(n, extra) {
  let i = 0;
  return { [Symbol.iterator]() { return this; }, next: extra || (() => ({ done: i >= n, value: i++ })),
           return() { log.push("return at " + i); return {}; } };
}
function sum(iterable) { let s = 0; for (const v of iterable) s += v; return s; }
let total = 0;
for (let round = 0; round < 3000; round++) total += sum(counting(round % 50));
log.push("sum " + total);
// Getters, read done first and value only when not done.
const reads = [];
const getters = { [Symbol.iterator]() { let k = 0; return { next() { k++; return {
  get done() { reads.push("done" + k); return k > 3; }, get value() { reads.push("value" + k); return k; } }; } }; } };
for (let r = 0; r < 300; r++) { reads.length = 0; sum(getters); }
log.push(reads.join(" "));
// A throwing next, a next answering a number, a next that is no function.
for (const [name, it] of [["throws", { [Symbol.iterator]() { return { next() { throw new Error("boom"); } }; } }],
                          ["number", { [Symbol.iterator]() { return { next() { return 7; } }; } }],
                          ["none", { [Symbol.iterator]() { return { next: 3 }; } }]]) {
  try { sum(it); log.push(name + " passed"); } catch (e) { log.push(name + " " + e.constructor.name); }
}
// A bound next, and a break that calls return.
const bound = { i: 0, step() { return { done: this.i >= 4, value: this.i++ }; } };
let seen = 0;
for (let r = 0; r < 300; r++) {
  bound.i = 0;
  const it = { [Symbol.iterator]() { return { next: bound.step.bind(bound), return() { seen++; return {}; } }; } };
  for (const v of it) { if (v === 2) break; }
}
log.push("returns " + seen);
for (let r = 0; r < 300; r++) { for (const v of counting(10)) { if (v === 5) break; } }
// An array pattern stepping an iterator that finished at its first element, next asked once.
let asked = 0;
const short = { [Symbol.iterator]() { return { next() { asked++; return { done: true }; } }; } };
for (let r = 0; r < 300; r++) { const [a, b, c] = short; if (a !== undefined) throw 0; }
log.push("asked " + asked);
globalThis.ownIteratorsReport = log.slice(0, 6).join(" | ") + " | " + log.slice(-2).join(" | ") + " | " + log.length;
