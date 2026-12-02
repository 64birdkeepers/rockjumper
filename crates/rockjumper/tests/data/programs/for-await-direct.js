// `for await` over the realm's async generators, each step's job queue turn and what `then` and
// `constructor` hooks see.
let log = [];
const tick = async (n) => { for (let i = 0; i < n; i++) { log.push("t" + i); await null; } };
const clean = (stack) => String(stack).split("\n").slice(0, 8).map((line) => line.trim().replace(/\(?[^() ]*\/([^/() ]+:\d+:\d+)\)?/, "$1")).join(" | ");

async function* numbers(n) { for (let i = 0; i < n; i++) yield i; }
async function* records(n) { for (let i = 0; i < n; i++) yield { i }; }
async function* promises(n) { for (let i = 0; i < n; i++) yield Promise.resolve(i); }
async function* waits(n) { for (let i = 0; i < n; i++) { await null; await null; yield i; } }
async function* empty() {}
async function* returns() { return "r"; }
async function* throwsAtOnce() { throw new Error("at once"); }
async function* throwsLater() { yield 1; await null; throw new Error("later"); }
async function* throwsOnResume() { yield 1; throw new Error("on resume"); }
async function* mid(source) { for await (const x of source) yield x; }
async function* delegating() { yield* numbers(2); yield* [10, Promise.resolve(11)]; yield 12; }
async function* closing(into) { try { yield 1; yield 2; yield 3; } finally { into.push("closed"); } }
async function* closingAwaits(into) { try { yield 1; yield 2; } finally { await null; into.push("closed after await"); } }
async function* rejectsAwait() { yield 1; await Promise.reject(new Error("awaited rejection")); }
async function* yieldsRejection() { yield 1; yield Promise.reject(new Error("yielded rejection")); }

const scenarios = {
  async numbers() { for await (const x of numbers(4)) log.push("n" + x); },
  async records() { for await (const r of records(3)) log.push("r" + r.i); },
  async promises() { for await (const x of promises(3)) log.push("p" + x); },
  async waits() { for await (const x of waits(3)) log.push("w" + x); },
  async empty() { for await (const x of empty()) log.push("never " + x); log.push("empty done"); },
  async returns() { for await (const x of returns()) log.push("never " + x); log.push("returns done"); },
  async throwsAtOnce() { try { for await (const x of throwsAtOnce()) log.push("never " + x); } catch (e) { log.push("caught " + e.message); } },
  async throwsLater() { try { for await (const x of throwsLater()) log.push("l" + x); } catch (e) { log.push("caught " + e.message); } },
  async throwsOnResume() { try { for await (const x of throwsOnResume()) log.push("o" + x); } catch (e) { log.push("caught " + e.message + " " + clean(e.stack)); } },
  async rejectsAwait() { try { for await (const x of rejectsAwait()) log.push("ra" + x); } catch (e) { log.push("caught " + e.message); } },
  async yieldsRejection() { try { for await (const x of yieldsRejection()) log.push("yr" + x); } catch (e) { log.push("caught " + e.message); } },
  async breaks() { const seen = []; for await (const x of closing(seen)) { log.push("b" + x); if (x === 2) break; } log.push(seen.join()); },
  async breaksAwaiting() { const seen = []; for await (const x of closingAwaits(seen)) { log.push("c" + x); break; } log.push(seen.join() || "not yet"); },
  async throwsInBody() { const seen = []; try { for await (const x of closing(seen)) { throw new Error("body " + x); } } catch (e) { log.push(e.message + " " + seen.join()); } },
  async returnsInBody() { const seen = []; const f = async () => { for await (const x of closing(seen)) { return x; } }; log.push("returned " + await f() + " " + seen.join()); },
  async nested() { for await (const x of mid(mid(mid(numbers(3))))) log.push("m" + x); },
  async nestedRecords() { for await (const r of mid(mid(records(2)))) log.push("q" + r.i); },
  async nestedWaits() { for await (const x of mid(waits(2))) log.push("nw" + x); },
  async nestedThrow() { try { for await (const x of mid(mid(throwsLater()))) log.push("nt" + x); } catch (e) { log.push("caught " + e.message + " " + clean(e.stack)); } },
  async nestedEmpty() { for await (const x of mid(mid(empty()))) log.push("never " + x); log.push("nested empty done"); },
  async delegating() { for await (const x of delegating()) log.push("d" + x); },
  async loopInDelegate() { async function* outer() { yield* mid(numbers(2)); } for await (const x of outer()) log.push("ld" + x); },
  // Two askers on one generator, a `next()` by hand ahead of the loop, so the loop asks a generator
  // still busy with the first question, two loops taking turns, a hand `next()` while a loop waits.
  async twoAskers() {
    const g = waits(4);
    const first = g.next().then((r) => log.push("hand " + r.value));
    for await (const x of g) log.push("loop " + x);
    await first;
  },
  async twoLoops() {
    const g = waits(6);
    const a = (async () => { for await (const x of g) log.push("A" + x); })();
    const b = (async () => { for await (const x of g) log.push("B" + x); })();
    await Promise.all([a, b]);
  },
  async handWhileWaiting() {
    const g = waits(4);
    const loop = (async () => { for await (const x of g) { log.push("L" + x); } })();
    await null;
    const hand = g.next().then((r) => log.push("H " + JSON.stringify(r)));
    const late = g.return("early").then((r) => log.push("R " + JSON.stringify(r)));
    await Promise.all([loop, hand, late]);
  },
  async returnWhileAsking() {
    const g = numbers(5);
    const loop = (async () => { const seen = []; for await (const x of g) { seen.push(x); if (x === 1) log.push("ret " + JSON.stringify(await g.return("x"))); } log.push("seen " + seen.join()); })();
    await loop;
  },
  // A generator that asks itself and then finishes inside the loop's ask, its own question is
  // answered while the loop's answer is still on its way to the `Await`, and comes first.
  async selfAskAtEnd() {
    let g;
    async function* gen() { yield 1; g.next().then((r) => log.push("self " + JSON.stringify(r))); }
    g = gen();
    for await (const x of g) log.push("se" + x);
    log.push("loop done");
  },
  async selfAskAtReturn() {
    let g;
    async function* gen() { yield 1; g.next().then((r) => log.push("self " + JSON.stringify(r))); return 2; }
    g = gen();
    for await (const x of g) log.push("sr" + x);
    log.push("loop done");
  },
  async selfThrowAtEnd() {
    let g;
    async function* gen() { yield 1; g.next().then((r) => log.push("self " + JSON.stringify(r))); throw new Error("end"); }
    g = gen();
    try { for await (const x of g) log.push("st" + x); } catch (e) { log.push("caught " + e.message); }
  },
  // A loop in an async generator, read by hand.
  async generatorConsumer() { const g = mid(numbers(3)); for (let r = await g.next(); !r.done; r = await g.next()) log.push("h" + r.value); log.push(JSON.stringify(await g.next())); },
  async generatorConsumerAll() { const g = mid(waits(3)); const all = await Promise.all([g.next(), g.next(), g.next(), g.next(), g.next()]); log.push(JSON.stringify(all)); },
  // `Object.prototype.then` installed while a loop waits, so an iterator result is read for a
  // `then` after all and a callable one adopted, with the turns that costs.
  async thenGetter() {
    let reads = 0;
    for await (const x of waits(3)) {
      log.push("v" + x);
      if (x === 0) Object.defineProperty(Object.prototype, "then", { get() { reads++; return undefined; }, configurable: true });
      if (x === 1) delete Object.prototype.then;
    }
    log.push("then reads " + reads);
  },
  async thenCallable() {
    let calls = 0;
    for await (const x of waits(3)) {
      log.push("u" + x);
      if (x === 0) Object.prototype.then = function (resolve) { calls++; delete Object.prototype.then; log.push("then called"); resolve(this); };
    }
    log.push("then calls " + calls);
  },
  async thenAtOnce() {
    let calls = 0;
    Object.prototype.then = function (resolve) { calls++; delete Object.prototype.then; log.push("then called at once"); resolve(this); };
    for await (const x of numbers(2)) log.push("ao" + x);
    log.push("then calls " + calls);
  },
  // `await` reads `constructor` off a promise it is given, and a step's promise is one.
  async constructorGetter() {
    let reads = 0;
    const original = Object.getOwnPropertyDescriptor(Promise.prototype, "constructor");
    Object.defineProperty(Promise.prototype, "constructor", { get() { reads++; return Promise; }, configurable: true });
    try { for await (const x of numbers(3)) log.push("k" + x); } finally { Object.defineProperty(Promise.prototype, "constructor", original); }
    log.push("constructor reads " + reads);
  },
  async constructorChanged() {
    const original = Object.getOwnPropertyDescriptor(Promise.prototype, "constructor");
    class Other extends Promise {}
    Object.defineProperty(Promise.prototype, "constructor", { value: Other, configurable: true, writable: true });
    try { for await (const x of waits(2)) log.push("cc" + x); } finally { Object.defineProperty(Promise.prototype, "constructor", original); }
  },
  async speciesGetter() {
    let reads = 0;
    const original = Object.getOwnPropertyDescriptor(Promise, Symbol.species);
    Object.defineProperty(Promise, Symbol.species, { get() { reads++; return Promise; }, configurable: true });
    try { for await (const x of numbers(3)) log.push("sp" + x); } finally { Object.defineProperty(Promise, Symbol.species, original); }
    log.push("species reads " + reads);
  },
  async constructorGetterWhileWaiting() {
    let reads = 0;
    const original = Object.getOwnPropertyDescriptor(Promise.prototype, "constructor");
    for await (const x of waits(3)) {
      log.push("cw" + x);
      if (x === 0) Object.defineProperty(Promise.prototype, "constructor", { get() { reads++; return Promise; }, configurable: true });
      if (x === 1) Object.defineProperty(Promise.prototype, "constructor", original);
    }
    log.push("constructor reads " + reads);
  },
  // A `next` of the program's, on the instance, and on the prototype, swapped mid-loop.
  async ownNext() {
    const g = numbers(3);
    const next = g.next;
    g.next = function (v) { log.push("own next"); return next.call(this, v); };
    for await (const x of g) log.push("on" + x);
  },
  async prototypeNext() {
    const proto = Object.getPrototypeOf(Object.getPrototypeOf(numbers(0)));
    const original = proto.next;
    proto.next = function (v) { log.push("patched"); return original.call(this, v); };
    try { for await (const x of numbers(2)) log.push("pn" + x); } finally { proto.next = original; }
    for await (const x of numbers(2)) log.push("pr" + x);
  },
  async prototypeNextMidLoop() {
    const proto = Object.getPrototypeOf(Object.getPrototypeOf(numbers(0)));
    const original = proto.next;
    for await (const x of numbers(3)) {
      log.push("pm" + x);
      if (x === 0) proto.next = function (v) { log.push("never read"); return original.call(this, v); };
    }
    proto.next = original;
  },
  async realm() {
    if (typeof Realm === "undefined") { log.push("no realm"); return; }
    const other = Realm.create();
    const g = Realm.eval(other, "(async function* () { yield 1; await null; yield 2; })()");
    for await (const x of g) log.push("realm " + x);
    const h = Realm.eval(other, "(async function* () { yield 3; throw new Error('other realm'); })()");
    try { for await (const x of h) log.push("realm " + x); } catch (e) { log.push("caught " + e.message + " " + (e instanceof Error)); }
  },
  async syncIterable() { for await (const x of [1, Promise.resolve(2), 3]) log.push("s" + x); },
  async manyItems() { let sum = 0; for await (const x of mid(numbers(3000))) sum += x; log.push("sum " + sum); },
  async manyRecords() { let sum = 0; for await (const r of mid(mid(records(1500)))) sum += r.i; log.push("rsum " + sum); },
  // Async stack traces through loops, from the innermost generator to each body waiting on it.
  async asyncStack() {
    async function* inner() { await null; yield 1; await null; throw new Error("deep"); }
    async function* middle() { for await (const x of inner()) yield x; }
    async function outer() { for await (const x of middle()) log.push("as" + x); }
    try { await outer(); } catch (e) { log.push(clean(e.stack)); }
  },
  async stackWhileWaiting() {
    async function* inner() { await null; log.push(clean(new Error("waiting").stack)); yield 1; }
    async function* middle() { for await (const x of inner()) yield x; }
    async function outer() { for await (const x of middle()) log.push("sw" + x); }
    await outer();
  },
  async stackInTheAsk() {
    async function* inner() { log.push(clean(new Error("in the ask").stack)); yield 1; log.push(clean(new Error("asked again").stack)); }
    async function outer() { for await (const x of inner()) log.push("sa" + x); }
    await outer();
  },
  async stackInTheAskNested() {
    async function* inner() { yield 1; log.push(clean(new Error("nested ask").stack)); yield 2; }
    async function* middle() { for await (const x of inner()) yield x; }
    async function outer() { for await (const x of middle()) log.push("sn" + x); }
    await outer();
  },
  async stackAfterHand() {
    async function* inner() { await null; log.push(clean(new Error("hand").stack)); yield 1; }
    async function outer() { const g = inner(); const r = await g.next(); log.push("sh" + r.value); }
    await outer();
  },
};

const rounds = [];
(async () => {
  for (let round = 0; round < 12; round++) {
    const lines = [];
    for (const [name, run] of Object.entries(scenarios)) {
      log = [];
      await Promise.all([run(), tick(30)]);
      lines.push(name + ": " + log.join(" "));
    }
    rounds.push(lines.join("\n"));
  }
  print(rounds[0]);
  print(rounds.every((text) => text === rounds[0]) ? "every round the same" : "rounds differ:\n" + rounds.find((text) => text !== rounds[0]));
})();
