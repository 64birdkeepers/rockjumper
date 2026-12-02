// Resolving and awaiting objects while `then` or `constructor` getters run, through every path that
// resolves.
let log = [];
let reads = 0;
function churn() { let a = []; for (let i = 0; i < 20; i++) a.push({ i }); return a.length; }
function thenOn() {
  Object.defineProperty(Object.prototype, "then", { get() { reads++; churn(); return undefined; }, configurable: true });
}
function thenOff() { delete Object.prototype.then; }
const realCtor = Promise.prototype.constructor;
function ctorOn() {
  Object.defineProperty(Promise.prototype, "constructor", { get() { reads++; churn(); return realCtor; }, configurable: true });
}
function ctorOff() { Object.defineProperty(Promise.prototype, "constructor", { value: realCtor, writable: true, configurable: true }); }

async function* gen(n) { for (let i = 0; i < n; i++) { await null; yield { i }; } return { end: n }; }
function* sync(n) { for (let i = 0; i < n; i++) yield { i }; }
async function returnsObject(k) { await null; return { k }; }

async function scenario(round) {
  const out = [];
  thenOn();
  // An async function returning an object.
  out.push((await returnsObject(round)).k);
  // Promise.resolve and await of a plain object.
  out.push((await Promise.resolve({ r: round })).r);
  out.push((await { a: round }).a);
  // A reaction whose handler returns an object.
  out.push((await Promise.resolve(1).then(() => ({ h: round }))).h);
  // An async generator by hand, yield and return.
  const g = gen(3);
  for (let r = await g.next(); !r.done; r = await g.next()) out.push(r.value.i);
  // for await over an async generator and over a sync iterable.
  for await (const x of gen(2)) out.push(x.i);
  for await (const x of sync(2)) out.push(x.i);
  // Promise.all of objects.
  out.push((await Promise.all([{ p: 1 }, Promise.resolve({ p: 2 })])).length);
  thenOff();
  ctorOn();
  out.push(await Promise.resolve(Promise.resolve(round)));
  out.push(await returnsObject(round).then((v) => v.k));
  for await (const x of gen(2)) out.push(x.i);
  ctorOff();
  return out.join(",");
}
(async () => {
  for (let round = 0; round < 60; round++) {
    const [answer] = await Promise.all([scenario(round), (async () => { for (let i = 0; i < 20; i++) await null; })()]);
    if (round < 2 || round === 59) log.push(answer);
  }
  print(log.join("\n"));
  print("reads " + reads);
})();
