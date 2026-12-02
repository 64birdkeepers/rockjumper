// The checkpoint loop between handlers, a `then` getter on the settled value and any callable as
// the next handler.
const log = [];
const note = (text) => log.push(text);

// A getter on every object, it runs for each handler answer that is an object.
let reads = 0;
let mode = "none";
Object.defineProperty(Object.prototype, "then", {
  configurable: true,
  get() {
    reads++;
    if (mode === "number") return 7;
    if (mode === "adopt") return (resolve) => resolve("adopted");
    if (mode === "throw") throw new Error("getter threw");
    if (mode === "queue") { Promise.resolve().then(() => note("queued by getter")); return undefined; }
    if (mode === "call") { note("getter calls " + [1, 2].map((v) => v * 2).join("+")); return undefined; }
    return undefined;
  },
});

// The handler's own answer is what the promise settles with, not what the getter answered.
function answers(m) {
  mode = m;
  return Promise.resolve(1).then((v) => ({ v })).then((o) => { note(m + " " + JSON.stringify(o)); }, (e) => note(m + " rejected " + e.message));
}

// A long run of handlers, each answering an object, with the getter running between each pair.
function run(n, tag) {
  mode = "call";
  let p = Promise.resolve({ n: 0 });
  for (let i = 0; i < n; i++) p = p.then((o) => ({ n: o.n + 1 }));
  return p.then((o) => { note(tag + " " + o.n); });
}

// Handlers that are not plain functions of bytecode in the middle of a run, they are called by the
// loop's own, and the run goes on after each.
class K { constructor() { note("K constructed"); } }
function* generator(v) { note("generator body"); yield v; }
async function asynchronous(v) { note("async body " + v); return v + 1; }
const bound = ((a, b) => { note("bound " + a + " " + b); return a + b; }).bind(null, 10);
const proxied = new Proxy((v) => { note("proxy target " + v); return v * 3; }, {});
const handlers = [
  (v) => v + 1,
  bound,
  Math.abs,
  String,
  proxied,
  asynchronous,
  (v) => v + 1,
  generator,
  (v) => (typeof v) + ":" + (v && v.next ? "iterator" : v),
  K,
  (v) => { throw new RangeError("handler threw after " + v); },
  (v) => v,
];
function mixed() {
  mode = "undefined";
  let p = Promise.resolve(4);
  for (const h of handlers) p = p.then(h, (e) => { note("rescued " + e.constructor.name); return 0; });
  return p.then((v) => note("mixed ended with " + v));
}

// Handlers that throw and handlers that do not, a rejection passed through a link with none.
function rejections() {
  mode = "undefined";
  return Promise.reject(new Error("first"))
    .then(() => note("skipped"))
    .catch((e) => { note("caught " + e.message); throw new TypeError("second"); })
    .then(() => note("skipped"), undefined)
    .catch((e) => note("caught " + e.constructor.name))
    .then(() => ({ done: true }))
    .then((o) => note("after " + o.done));
}

// Two runs at once, their handlers taking turns, each answer read for `then` on the way.
function interleaved() {
  mode = "call";
  const make = (tag, n) => {
    let p = Promise.resolve({ tag, n: 0 });
    for (let i = 0; i < n; i++) p = p.then((o) => { note(tag + o.n); return { tag, n: o.n + 1 }; });
    return p;
  };
  return Promise.all([make("a", 4), make("b", 6), make("c", 3)]).then((all) => note("interleaved " + all.map((o) => o.tag + o.n).join(",")));
}

// A thenable answered in the middle of a run, and the run's next answer an object again.
function thenables() {
  mode = "undefined";
  const thenable = { then(resolve) { note("thenable called"); resolve({ from: "thenable" }); } };
  return Promise.resolve(0).then(() => thenable).then((o) => note("got " + o.from)).then(() => ({ k: 1 })).then((o) => note("then k " + o.k));
}

// A handler that settles a promise of its own while the loop is between two, with a getter on the
// way.
function inner() {
  mode = "call";
  let release;
  const held = new Promise((resolve) => { release = resolve; });
  const first = Promise.resolve(1).then((v) => { release({ released: v }); return { first: v }; });
  const second = held.then((o) => { note("held " + o.released); return { second: true }; });
  return Promise.all([first, second]).then(([a, b]) => note("inner " + a.first + " " + b.second));
}

(async () => {
  for (const m of ["undefined", "number", "adopt", "throw", "queue", "call"]) await answers(m);
  await run(40, "run");
  await mixed();
  await rejections();
  await interleaved();
  await thenables();
  await inner();
  // The same again once everything has been called many times over, so that the bodies are
  // compiled.
  for (let r = 0; r < 300; r++) { log.length = 0; await run(8, "warm"); await interleaved(); await answers("adopt"); }
  log.length = 0;
  await run(40, "run");
  await mixed();
  await interleaved();
  await answers("adopt");
  await inner();
  mode = "none";
  print("reads " + (reads > 0));
  print(log.join("\n"));
})();
