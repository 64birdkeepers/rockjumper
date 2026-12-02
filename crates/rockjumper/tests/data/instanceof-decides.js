// `x instanceof C` answered in place by layout, and what the answer proves of `x` on the following
// way, each compiled as interpreted.
function Lone() {}
function Stray(v) { this.v = v; }
function never(t) { if (t instanceof Lone) return 1; return 2; }
function Single(a) { this.a = a; }
function single(t) { if (t instanceof Single) return t.a; return -3; }
var instanceofDecidesResult = (function () {
  function Pair(a, b) { this.a = a; this.b = b; }
  function Other(a) { this.a = a; }
  function first(t) { if (!(t instanceof Pair)) return t; return t.a; }
  function both(t) { if (t instanceof Pair) return t.a + t.b; return -1; }
  function total(list) { let s = 0; while (list !== null) { if (list instanceof Pair) s += list.a; list = list.b; } return s; }
  function kept(t, grow) { const is = t instanceof Pair; if (grow) t.c = 7; if (is) return t.a + (t.c || 0); return 0; }
  function Point(x) { this.x = x; }
  function Wide(x) { Point.call(this, x); this.w = 1; }
  Wide.prototype = Object.create(Point.prototype);
  function reach(p) { return p instanceof Point ? p.x : 0; }
  function cases() {
    const list = new Pair(1, new Pair(2, new Pair(3, null)));
    return [first(new Pair(4, 5)), first("s"), first(6), first(null), both(new Pair(1, 2)), both(new Other(9)), both(undefined),
      total(list), total(null), kept(new Pair(1, 2), false), kept(new Pair(1, 2), true), kept(new Other(3), true),
      reach(new Point(2)), reach(new Wide(3)), reach({ x: 4 }), never(new Stray(1)), never("s"), never(new Stray(2)),
      single(new Single(8)), single("s"), single(new Single(9))].join(",");
  }
  const reference = cases();
  let same = true;
  for (let i = 0; i < 20000 && same; i++) same = cases() === reference;
  const late = [];
  // Another layout under the same prototype, an instance the cases do not name.
  const made = Object.create(Pair.prototype); made.b = 2; made.a = 1;
  late.push(first(made), both(made));
  for (let i = 0; i < 2000; i++) both(made);
  late.push(both(made), both(new Pair(3, 4)));
  // The constructor's `prototype` replaced, what was an instance is none, and reads behind the test
  // stay right.
  const old = new Pair(5, 6), saved = Pair.prototype;
  Pair.prototype = {};
  late.push(first(old) === old, both(old), both(new Pair(7, 8)));
  Pair.prototype = saved;
  late.push(both(old));
  // A `Symbol.hasInstance` on the constructor, everything with an `a` is one now.
  Object.defineProperty(Point, Symbol.hasInstance, { value: (v) => v !== null && typeof v === "object" && "x" in v });
  late.push(reach({ x: 4 }), reach(new Wide(5)), reach(7));
  return same && late.join() === "1,3,3,7,true,-1,15,11,4,5,0"
    ? "instanceof decides ok"
    : "instanceof decides failed " + cases() + " against " + reference + " / " + late.join();
})();
