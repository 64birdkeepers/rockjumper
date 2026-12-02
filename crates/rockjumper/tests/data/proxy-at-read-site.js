// A read site meeting nodes and proxies of them in turn, as a tree visitor does, the trap
// answering every proxied read.
function typeOf(node) {
  return node.type;
}
function parentOf(node) {
  return node.parent;
}
var nodes = [{ type: 'a', parent: null, x: 1 }, { type: 'b', parent: null, y: 2 }];
var proxies = nodes.map(function (n) {
  return new Proxy(n, {
    get: function (t, k) {
      return k === 'type' ? t[k] + '!' : t[k];
    }
  });
});
var seen = '';
for (var i = 0; i < 4000; i++) {
  typeOf(nodes[i & 1]);
  parentOf(nodes[i & 1]);
}
for (var i = 0; i < 4000; i++) {
  seen = typeOf(nodes[i & 1]) + typeOf(proxies[i & 1]) + String(parentOf(proxies[i & 1]));
}
var proxyAtReadSiteResult = seen;
