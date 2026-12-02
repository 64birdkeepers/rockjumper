// Async generator steps answered at their `yield` by the jobs thunk, and every way the engine's
// answer is needed instead, in job order.
const log = [];
async function* count(n, tag) { try { for (let i = 0; i < n; i++) yield tag + i; } finally { if (tag) log.push("fin " + tag); } }
async function sum(n, tag) { let s = ""; for await (const x of count(n, tag)) s += x + ","; return s; }
async function ticker(n) { for (let i = 0; i < n; i++) { log.push("t" + i); await null; } }
async function* relay(n) { for await (const x of count(n, "r")) yield x + "!"; }
async function main() {
  // Interleaved with another chain, the order of every step against its jobs.
  const [a] = await Promise.all([sum(6, "a"), ticker(8)]);
  log.push(a);
  // Hot, so that the steps are compiled and the thunk takes them.
  let total = 0;
  for (let r = 0; r < 300; r++) { for await (const x of count(20, "")) total += x.length; }
  log.push("total " + total);
  // `Object.prototype.then` mid-loop, each answer is then a thenable, adopted the long way.
  let seen = 0;
  for await (const x of count(5, "p")) {
    seen++;
    if (seen === 2) Object.prototype.then = function (resolve) { delete Object.prototype.then; log.push("then read"); resolve({ value: "adopted", done: false }); };
    log.push("p " + x);
  }
  // Two requests in the air.
  const g = count(4, "q");
  const [q0, q1] = await Promise.all([g.next(), g.next()]);
  log.push("q " + q0.value + " " + q1.value + " " + (await g.next()).value + " " + (await g.return("R")).value);
  // An async generator that asks.
  const relayed = [];
  for await (const x of relay(4)) relayed.push(x);
  log.push(relayed.join(""));
  // A `break` through the generator's `finally`, and `throw` from outside.
  for await (const x of count(10, "b")) { if (x === "b3") break; }
  const h = count(5, "h");
  log.push("h " + (await h.next()).value);
  try { await h.throw(new Error("boom")); } catch (e) { log.push("caught " + e.message); }
  log.push("h after " + (await h.next()).done);
  // A `yield` of a promise, awaited the long way.
  async function* promised() { yield Promise.resolve("pv"); yield 2; }
  for await (const x of promised()) log.push("y " + x);
  return log.join(" | ");
}
var asyncgenYieldsResult;
main().then((r) => { asyncgenYieldsResult = r; }, (e) => { asyncgenYieldsResult = "error " + e; });
