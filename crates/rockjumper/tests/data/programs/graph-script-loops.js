// Loops in a script's own code, compiled from their headers, `var` and `let` counters, closures
// over a per-turn binding, a global object's field, calls, and a throw out of a `try`.
var sum = 9; for (var i = 0; i < 20000; i++) sum += i & 7; print(sum);
let total = 0; for (let j = 0; j < 30000; j++) { total += j % 3; } print(total);
const fns = []; for (let k = 0; k < 20000; k++) { if (k % 5000 === 0) fns.push(() => k); } print(fns.map(f => f()).join(','));
var o = {n: 0}; for (var m = 0; m < 20000; m++) { o.n += m; } print(o.n);
function add(a, b) { return a + b; } var t = 0; for (var q = 0; q < 50000; q++) t = add(t, q); print(t);
try { for (var e = 0; e < 30000; e++) { if (e === 25000) throw new Error('at ' + e); } } catch (err) { print(err.message); }
