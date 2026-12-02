// Chasing a pointer and reading a number off it, a shape common in real programs.
function Node(v, next) { this.value = v; this.next = next; }
var head = null;
for (var i = 0; i < 500; i++) head = new Node(i, head);

function walk(n) {
  var total = 0, c = n;
  while (c !== null) { total = total + c.value; c = c.next; }
  return total;
}
var answer = 0;
for (var r = 0; r < 20000; r++) answer = walk(head);
print("chase " + answer);
