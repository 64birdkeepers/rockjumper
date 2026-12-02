// One base class getter read through many node kinds, before and after the site gives up, shadowed
// and redefined.
var sharedGetterResult = (function () {
  var log = [];
  class Node { constructor(origin) { this._origin = origin; } get origin() { return this._origin; } }
  var kinds = [];
  for (var k = 0; k < 7; k++) kinds.push(new Function("Node", "return class K" + k + " extends Node { constructor(o) { super(o); this['f" + k + "'] = " + k + "; } }")(Node));
  var nodes = kinds.map(function (K, k) { return new K(k); });
  function read(node) { return node.origin; }
  var sum = 0;
  for (var i = 0; i < 60000; i++) sum += read(nodes[i % (2 + (i >> 13) % 6)]);
  var expected = 0;
  for (var i = 0; i < 60000; i++) expected += i % (2 + (i >> 13) % 6);
  log.push(sum === expected);
  // A kind the site never met, and one whose own field shadows the getter.
  class Late extends Node { constructor() { super(41); this.late = true; } }
  log.push(read(new Late()) === 41);
  var shadow = new kinds[0](3); Object.defineProperty(shadow, "origin", { value: "own" });
  log.push(read(shadow) === "own");
  for (var i = 0; i < 20000; i++) sum += read(nodes[i % 7]);
  // The getter redefined on the prototype, every read answers the new one.
  Object.defineProperty(Node.prototype, "origin", { get: function () { return -this._origin; }, configurable: true });
  var now = 0;
  for (var i = 0; i < 7; i++) now += read(nodes[i]);
  log.push(now === -21);
  log.push(read(5) === undefined && read("s") === undefined);
  return log.every(Boolean) ? "shared getter ok" : "shared getter failed " + JSON.stringify(log);
})();
