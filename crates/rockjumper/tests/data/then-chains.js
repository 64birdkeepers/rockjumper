// `p.then(f)` from compiled code on pending, fulfilled and rejected promises, every reaction in
// the specified order.
var thenChainsResult = "unset";
(function () {
  const order = [];
  function link(p, tag) { return p.then(v => { order.push(tag + v); return v + 1; }); }
  function chain(n) {
    let resolve;
    const head = new Promise(r => { resolve = r; });
    let p = head;
    for (let k = 0; k < 3; k++) p = link(p, "c" + n + ":");
    head.then(v => order.push("a" + v));
    head.then(v => order.push("b" + v));
    resolve(n * 10);
    return p;
  }
  function settled(n) {
    return Promise.resolve(n).then(v => { order.push("s" + v); return v; }).then(v => order.push("t" + v));
  }
  function rejected(n) {
    return Promise.reject(n).then(() => order.push("never"), e => order.push("r" + e));
  }
  const all = [];
  for (let i = 0; i < 3000; i++) all.push(chain(i % 5), settled(i % 7), rejected(i % 3));
  Promise.all(all).then(() => {
    let hash = 0;
    const text = order.join(",");
    for (let k = 0; k < text.length; k++) hash = (hash * 31 + text.charCodeAt(k)) | 0;
    thenChainsResult = "then chains " + order.length + " " + hash;
  });
})();
