// Adoptions of fulfilled promises and value-passing links taken by the jobs thunk, among rejections
// and late adoptions.
var log = [];
function chain(name, n) {
  let p = Promise.resolve(name);
  for (let i = 0; i < n; i++) {
    const k = i;
    p = p.then(v => { log.push(name + k); return k % 2 ? Promise.resolve(v) : (k % 3 ? new Promise(r => r(v)) : v); });
  }
  return p.then(v => log.push(name + "!" + v));
}
function round(r) {
  const all = [];
  for (const name of ["a", "b", "c"]) all.push(chain(name + r, 7));
  all.push(Promise.reject(new Error("x")).then(() => log.push("never"), e => log.push("caught " + e.message)));
  const later = new Promise(ok => Promise.resolve().then(() => ok("late")));
  all.push(Promise.resolve().then(() => later).then(v => log.push(v)));
  const thenable = { then(f) { log.push("thenable"); f("t"); } };
  all.push(Promise.resolve().then(() => thenable).then(v => log.push("got " + v)));
  return Promise.all(all).then(() => log.push("all" + r));
}
(async () => {
  for (let r = 0; r < 12; r++) await round(r);
  const saved = Promise.prototype.then;
  let hits = 0;
  Promise.prototype.then = function (f, g) { hits++; return saved.call(this, f, g); };
  await round("p");
  Promise.prototype.then = saved;
  log.push("patched " + (hits > 0));
})().then(() => {
  // The whole order, as a sum over every entry and its place, and the last few to read.
  let sum = 0;
  log.forEach((entry, at) => { for (let i = 0; i < entry.length; i++) sum = (sum * 31 + entry.charCodeAt(i) + at) | 0; });
  globalThis.promiseAdoptResult = log.length + ":" + sum + ":" + log.slice(-6).join(" ");
}, e => { globalThis.promiseAdoptResult = "threw " + e; });
