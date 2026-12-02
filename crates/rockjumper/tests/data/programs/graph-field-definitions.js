// Field definitions compiled in place, derived fields, duplicate names, frozen receivers and
// instances turned prototypes.
class P { a = 1; b = 2; c = this.a + this.b; }
class Q extends P { d = 4; e = this.c * 2; }
class R { x = 0; constructor(o) { return o; } }
class S extends R { y = 1; }
function literal(i) { return { k: i, j: i + 1, k: i + 2 }; }
function make(n) { let s = 0; for (let i = 0; i < n; i++) { const p = new P(); const q = new Q(); s += p.c + q.e + q.d; } return s; }
function lits(n) { let s = 0; for (let i = 0; i < n; i++) { const o = literal(i); s += o.k + o.j; } return s; }
function frozen(n) { let s = 0; for (let i = 0; i < n; i++) { try { new S(Object.freeze({})); } catch (e) { s += e instanceof TypeError ? 1 : 100; } } return s; }
let total = make(200000) + lits(200000) + frozen(20000);
// An object used as a prototype while fields are defined on it, those who inherit see them.
const base = new P();
const child = Object.create(base);
total += child.a + child.c;
class T { z = 5; }
for (let i = 0; i < 100000; i++) { const t = new T(); if (i === 50000) Object.setPrototypeOf(child, t); total += t.z; }
total += child.z;
print("field-definitions", total);
