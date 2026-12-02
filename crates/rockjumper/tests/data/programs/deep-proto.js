// A method twelve prototypes up called from compiled code, and a remembered absence given to a
// prototype later.
class L0 { base() { return 1; } get depth() { return 0; } }
class L1 extends L0 {} class L2 extends L1 {} class L3 extends L2 {} class L4 extends L3 {}
class L5 extends L4 {} class L6 extends L5 {} class L7 extends L6 {} class L8 extends L7 {}
class L9 extends L8 {} class L10 extends L9 {} class L11 extends L10 { own() { return 2; } }
const deep = new L11();
function callDeep(o) { return o.base() + o.own() + o.depth; }
function readMaybe(o) { return o.later === undefined ? 0 : o.later; }
const nodes = [];
for (let i = 0; i < 8; i++) { const n = { type: i, start: i }; if (i & 1) n.end = i; if (i & 2) n.loc = i; nodes.push(n); }
let total = 0;
for (let r = 0; r < 100000; r++) { total += callDeep(deep); for (const n of nodes) total += readMaybe(n); }
Object.prototype.later = 7;
for (let r = 0; r < 1000; r++) for (const n of nodes) total += readMaybe(n);
delete Object.prototype.later;
L5.prototype.later = 3;
for (let r = 0; r < 1000; r++) total += readMaybe(deep) + callDeep(deep);
print("deep-proto " + total);
