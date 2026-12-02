// `for…in` skipping names deleted before their turn, without asking the engine per name.
let wrong = 0;
function t(a, b) { if (a !== b) { wrong++; print("  wrong: " + a + " !== " + b); } }

// The plain case, nothing changes, every name is visited once, in insertion order.
const plain = { a: 1, b: 2, c: 3, d: 4 };
let names = [];
for (const k in plain) names.push(k);
t(names.join(","), "a,b,c,d");

// A body that deletes the names it has not reached yet, they must not be visited.
const deleted = { a: 1, b: 2, c: 3 };
let visited = 0;
for (const k in deleted) { visited++; delete deleted.b; delete deleted.c; }
t(visited, 1);

// A body that deletes a name it has *already* passed, the rest are still visited.
const behind = { a: 1, b: 2, c: 3 };
names = [];
for (const k in behind) { names.push(k); delete behind.a; }
t(names.join(","), "a,b,c");

// A name on the prototype is enumerated after the object's own, and the walk depends on the
// chain rather than on the subject's layout.
const proto = Object.create({ z: 9 });
proto.a = 1;
names = [];
for (const k in proto) names.push(k);
t(names.join(","), "a,z");

// Deleting an inherited name during the walk takes it out too.
const above = { z: 9, y: 8 };
const below = Object.create(above);
below.a = 1;
names = [];
for (const k in below) { names.push(k); delete above.y; }
t(names.join(","), "a,z");

// An array's indices are enumerated with its named properties, and `delete a[i]` leaves the
// layout alone, so a walk over anything with elements may not skip the filter.
const arr = [10, 20, 30];
arr.x = 1;
names = [];
for (const k in arr) names.push(k);
t(names.join(","), "0,1,2,x");
const holed = [10, 20, 30];
names = [];
for (const k in holed) { names.push(k); delete holed[2]; }
t(names.join(","), "0,1");

// A name made non-enumerable during the walk is still visited, since the filter asks
// whether it is still there.
const hidden = { a: 1, b: 2, c: 3 };
Object.defineProperty(hidden, "b", { enumerable: false });
names = [];
for (const k in hidden) names.push(k);
t(names.join(","), "a,c");
const hiding = { a: 1, b: 2, c: 3 };
names = [];
for (const k in hiding) { names.push(k); Object.defineProperty(hiding, "c", { enumerable: false }); }
t(names.join(","), "a,b,c");

// A nested walk displaces the outer one's witness, the outer must still be right.
const outer = { a: 1, b: 2 };
const inner = { p: 1, q: 2 };
names = [];
for (const k in outer) { for (const j in inner) names.push(k + j); }
t(names.join(","), "ap,aq,bp,bq");
const dropping = { a: 1, b: 2, c: 3 };
names = [];
for (const k in dropping) { for (const j in inner) { /* displaces */ } names.push(k); delete dropping.c; }
t(names.join(","), "a,b");

// A walk that runs long enough to be compiled, so the tier's stepped form is exercised too.
const many = {};
for (let i = 0; i < 8; i++) many["k" + i] = i;
function count(o) { let n = 0; for (const k in o) n += k.length; return n; }
let total = 0;
for (let i = 0; i < 200000; i++) total += count(many);
t(total, 200000 * 16);

// The same, with a deletion on every turn, so the fast path is entered and left repeatedly.
function churn() {
  const o = { a: 1, b: 2, c: 3, d: 4 };
  let n = 0;
  for (const k in o) { n++; delete o.d; }
  return n;
}
total = 0;
for (let i = 0; i < 100000; i++) total += churn();
t(total, 300000);

// A primitive subject has no own names and walks its prototype's, of which there are none
// enumerable.
names = [];
for (const k in "ab") names.push(k);
t(names.join(","), "0,1");
names = [];
for (const k in 7) names.push(k);
t(names.join(","), "");

print(wrong === 0 ? "semantics ok" : "semantics WRONG " + wrong);
