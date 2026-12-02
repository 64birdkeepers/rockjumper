function nodes(n, k) { const a = []; for (let i = 0; i < n; i++) a.push(i * k); a.pos = k; a.end = n; return a; }
function sum(list) { let s = 0; for (const x of list) s += x; return s; }
function grow(list) { let s = 0; for (const x of list) { s += x; if (list.length < 6) list.push(1); } return s; }
let out = [], total = 0;
for (let r = 0; r < 3000; r++) total += sum(nodes(r % 5, r));
out.push(total);
const holey = nodes(4, 2); delete holey[1]; holey.length = 6;
out.push(String(sum(holey)));
out.push(grow(nodes(2, 3)));
const odd = nodes(3, 1); odd[Symbol.iterator] = function* () { yield 100; };
out.push(sum(odd));
const saved = Array.prototype[Symbol.iterator];
Array.prototype[Symbol.iterator] = function* () { yield 7; };
out.push(sum(nodes(3, 5)));
Array.prototype[Symbol.iterator] = saved;
const next = Object.getPrototypeOf([][Symbol.iterator]()).next;
Object.getPrototypeOf([][Symbol.iterator]()).next = function () { return { done: true }; };
out.push(sum(nodes(3, 5)));
Object.getPrototypeOf([][Symbol.iterator]()).next = next;
out.push(sum(nodes(4, 1)));
out.join()
