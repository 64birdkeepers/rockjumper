// Nodes of two constructors setting names in other orders, field reads meeting open and closed sets
// of layouts over two bases.
function Node(kind, pos) { this.kind = kind; this.pos = pos; this.flags = 0; }
function Token(kind, pos) { this.kind = kind; this.flags = 1; this.pos = pos; }
function make(kind) {
  var node = kind % 7 === 0 ? new Token(kind, kind * 2) : new Node(kind, kind * 2);
  switch (kind % 5) {
    case 0: node.left = null; node.right = null; break;
    case 1: node.name = "n" + kind; break;
    case 2: node.text = ""; node.value = kind; break;
    case 3: node.items = []; break;
    default: node.body = null; node.extra = 1; node.more = 2;
  }
  return node;
}
function weigh(node) { return node.kind + node.pos; }
function sum(nodes) {
  var total = 0;
  for (var i = 0; i < nodes.length; i++) total += weigh(nodes[i]) + nodes[i].flags;
  return total;
}
// Made before any of them is read, four kinds to warm on, and every other kind for later, each
// with one more field of its own.
var nodes = [], later = [];
for (var i = 0; i < 7000; i++) {
  var kind = i % 35, node = make(kind);
  if ((kind >= 1 && kind <= 3) || kind === 7) nodes.push(node);
  else { node["late" + (i % 9)] = i; later.push(node); }
}
var warm = 0;
for (var round = 0; round < 200; round++) warm += sum(nodes);
