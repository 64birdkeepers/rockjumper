// `Map` and `Set` deletions asked of the table by compiled code, their answers, keys that are
// equal by SameValueZero, live iterators, a subclass and the wrong receiver.
function drop(c, k) { return c.delete(k); }
function dropAll(c, keys) { let n = 0; for (const k of keys) if (c.delete(k)) n++; return n; }
const keys = [1, 'a', NaN, -0, 0, null, undefined, true];
const out = [];
for (let round = 0; round < 300; round++) {
    const m = new Map(keys.map((k, i) => [k, i])), s = new Set(keys);
    const row = [drop(m, NaN), drop(m, NaN), drop(m, 0), m.has(-0), drop(s, -0), s.has(0), dropAll(m, keys), m.size, dropAll(s, keys), s.size];
    if (round === 299) out.push(row.join());
}
// Deleting while a for…of walks the set, and shrinking the table under a live iterator.
const big = new Set(); for (let i = 0; i < 200; i++) big.add(i);
const walked = [];
for (const v of big) { walked.push(v); if (v < 190) for (let j = v + 1; j < v + 4; j++) drop(big, j); }
out.push(walked.length + ':' + walked.slice(0, 6).join('.') + ':' + big.size);
const shrink = new Map(); for (let i = 0; i < 300; i++) shrink.set(i, i);
const it = shrink.keys(); it.next();
for (let i = 1; i < 295; i++) drop(shrink, i);
out.push([...it].join('.') + ':' + shrink.size);
// A subclass's instance, a re-added key at the end, the wrong receiver and a missing argument.
class Bag extends Set {}
const bag = new Bag([1, 2, 3]);
out.push(drop(bag, 2) + ':' + [...bag].join('.'));
const order = new Map([[1, 'a'], [2, 'b'], [3, 'c']]); drop(order, 1); order.set(1, 'z');
out.push([...order.keys()].join('.'));
try { drop({ delete: Set.prototype.delete }, 1); } catch (e) { out.push(e.constructor.name); }
function viaCall(c, k) { return Set.prototype.delete.call(c, k); }
for (let i = 0; i < 300; i++) viaCall(new Set([i]), i);
const victim = new Map([[1, 1]]);
try { viaCall(victim, 1); } catch (e) { out.push(e.constructor.name + ':' + victim.size); }
out.push(drop(new Map([[undefined, 1]])) + ':' + drop({ delete(k) { return 'own:' + k; } }, 5));
const tableDeleteResult = out.join(' | ');
