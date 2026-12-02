// A method with two loop nests entered by the interpreter at either, its count independent of the
// entry.
"use strict";
function* digits(n) { while (n > 0) { yield n % 10; n = Math.floor(n / 10); } }
class Counter {
  run(rounds) {
    this.count = 0;
    for (let i = 0; i < rounds; i++) {
      for (const digit of digits(i * 7919)) this.count += digit;
    }
    for (let j = 0; j < rounds; j++) {
      let k = j;
      while (k > 0) { this.count += k & 3; k >>= 1; }
    }
    return this.count;
  }
}
const counter = new Counter();
let sum = 0;
for (let call = 0; call < 12; call++) sum = (sum * 31 + counter.run(3000 + call * 500)) | 0;
// Another layout of `this` on the way in, as a subclass gives one.
class Wider extends Counter { constructor() { super(); this.extra = 1; } }
const wider = new Wider();
for (let call = 0; call < 4; call++) sum = (sum * 31 + wider.run(2000 + call)) | 0;
globalThis.twoLoopsReport = "two loops " + sum + " " + counter.count + " " + wider.count;
