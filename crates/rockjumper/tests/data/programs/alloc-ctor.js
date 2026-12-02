// Making objects in a hot loop, the cost of an allocation and what lies on its path.
let wrong = 0;
function t(a, b) { if (a !== b) { wrong++; print("  wrong: " + a + " !== " + b); } }

function Node(x, y) { this.x = x; this.y = y; }
function Wide(a, b, c, d, e, f) { this.a = a; this.b = b; this.c = c; this.d = d; this.e = e; this.f = f; }

function run() {
  let s = 0;
  for (let i = 0; i < 2000; i++) {
    const p = new Node(i, i + 1);
    s += p.x + p.y;
    const q = { x: i, y: i + 1 };
    s += q.x + q.y;
    // More fields than live inside the object, so the spilled run is really grown.
    const w = new Wide(i, i + 1, i + 2, i + 3, i + 4, i + 5);
    s += w.a + w.f;
    // A field added after the object was made, the layout transitions and the run grows again.
    const r = new Node(i, i + 1);
    r.z = i + 2;
    s += r.z;
  }
  return s;
}
run();
const first = run();
for (let k = 0; k < 40; k++) t(run(), first);

// The same objects, checked field by field rather than in a sum.
const p = new Node(7, 8);
t(p.x, 7); t(p.y, 8); t(Object.keys(p).join(","), "x,y");
const w = new Wide(1, 2, 3, 4, 5, 6);
t(w.a + w.b + w.c + w.d + w.e + w.f, 21);
t(Object.keys(w).join(","), "a,b,c,d,e,f");
const r = new Node(1, 2); r.z = 3;
t(Object.keys(r).join(","), "x,y,z");
t(JSON.stringify(r), '{"x":1,"y":2,"z":3}');
// An object whose fields are added one at a time past the inline room.
const many = {};
for (let i = 0; i < 12; i++) many["k" + i] = i;
t(Object.keys(many).length, 12);
t(many.k11, 11);

print(wrong === 0 ? "semantics ok" : "semantics WRONG " + wrong);
