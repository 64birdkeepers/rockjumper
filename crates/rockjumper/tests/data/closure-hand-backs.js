// Function expressions called where written, inlined with the closure left to the hand-backs
// (`opt::closures`), answering as interpreted.
function kindOf(node) {
  return node.kind > 5 || function isSmall(n) { return n.kind === 3 || n.kind === 1; }(node);
}
// The closure reads itself by its name, it is handed out, and made.
function namesItself(node) {
  return function self(n) { return typeof self === "function" && n.kind === 2; }(node);
}
// A turn holding a double leaves inside the inlined body, the interpreter going on in a closure the
// hand-back made.
function sum(node, step) {
  return function add(n) { return n.kind + step; }(node);
}
// The closure kept in a local after the call, which a hand-back later in the body names, and
// which reads `scale` from the scope it was made over.
function kept(node, scale) {
  const twice = function twice(n) { return n.kind * 2 * scale; };
  const first = twice(node);
  return first + node.kind * scale + twice(node);
}
const nodes = [{ kind: 1 }, { kind: 3 }, { kind: 7 }, { kind: 2 }];
let total = 0;
let late = 0;
let held = 0;
// The last turn's node has another layout, so compiled code leaves inside the inlined body with the
// closure built for the interpreter.
for (let i = 0; i < 3000; i++) {
  const node = i === 2999 ? { other: 0, kind: 5 } : nodes[i & 3];
  total += kindOf(node) ? 1 : 0;
  total += namesItself(node) ? 10 : 0;
  late += sum(node, i & 1);
  held += kept(node, 3);
}
late += sum({ kind: 1.5 }, 2);
const closureHandBacksResult = total + "," + late + "," + held;
