// Locals a loop does not write keep what was known before it, written only in inner loops, on
// `break`, `continue` or a catch.
var loopUnwrittenResult = (function () {
  function reads(o, n) { let s = 0; for (let i = 0; i < n; i++) s += o.v + i; return s; }
  function scales(a, f) { let s = 0; for (let i = 0; i < a.length; i++) s += a[i] * f; return s; }
  function nested(a) { let s = 0; for (let i = 0; i < a.length; i++) { const x = a[i]; for (let j = 0; j < 3; j++) s += x + j; } return s; }
  function innerWrites(n) { let t = 0, u = 7; for (let i = 0; i < n; i++) { for (let j = 0; j < i; j++) t += u; } return t; }
  function leaves(a, limit) { let at = -1, seen = 0; for (let i = 0; i < a.length; i++) { seen++; if (a[i] > limit) { at = i; break; } } return at * 1000 + seen; }
  function skips(rows) { let c = 0, s = 0; outer: for (let i = 0; i < rows.length; i++) { const row = rows[i]; for (let j = 0; j < row.length; j++) { if (row[j] < 0) { c++; continue outer; } s += row[j]; } } return s * 100 + c; }
  function boom(i) { if (i % 3 === 1) throw new Error("x" + i); return i; }
  function catches(n) { let hit = -1, s = 0; for (let i = 0; i < n; i++) { try { s += boom(i); } catch (e) { hit = i; } } return s * 100 + hit; }
  function oneArm(a) { let m = 100, s = 0; for (let i = 0; i < a.length; i++) { if (a[i] < m) m = a[i]; s += m; } return s; }
  function switched(a) { let k = 0, s = 0; for (let i = 0; i < a.length; i++) { switch (a[i] & 3) { case 0: k = i; break; case 1: s += k; break; default: s += 1; } } return s * 10 + k; }
  function* stops(n, k) { for (let i = 0; i < n; i++) yield i + k; }
  function resumed(n) { let s = 0; for (const v of stops(n, 5)) s += v; return s; }
  function closes(n, k) { const made = []; for (let i = 0; i < n; i++) made.push(() => i + k); let s = 0; for (let i = 0; i < made.length; i++) s += made[i](); return s; }
  function untilDone(text, stop) { let i = 0; do { i++; } while (i < text.length && text[i] !== stop); return i + text.length; }
  function keys(o, k) { let s = ""; for (const name in o) s += name + k; return s; }
  // Called once each time and long, the inner loop is entered from the interpreter while the outer
  // one, and the loop after it, go on with what the entry brought.
  function entered(n) { const k = n % 7, o = { v: 3 }; let s = 0; for (let i = 0; i < 3; i++) { for (let j = 0; j < n; j++) s += k + o.v; s += i; } for (let j = 0; j < 5; j++) s += k; return s; }
  class Sum { constructor() { this.t = 0; } add(a) { for (let i = 0; i < a.length; i++) this.bump(a[i]); return this.t; } bump(v) { this.t += v; } }
  class Base { constructor() { this.n = 1; } }
  class Late extends Base { constructor(k) { let s = 0; for (let i = 0; i < k; i++) { if (i === 0) super(); s += this.n + i; } if (k === 0) super(); this.s = s; } }
  function cases() {
    const ints = [1, 2, 3, 4, 5, 6];
    return [reads({ v: 2 }, 5), reads({ v: 2 }, 0), scales(ints, 3), scales(ints, 0.5), nested(ints), innerWrites(6),
      leaves(ints, 3), leaves(ints, 10), leaves([], 1), skips([[1, 2], [3, -1, 9], [], [4]]), catches(8), oneArm([5, 9, 3, 4]),
      switched(ints), resumed(6), closes(4, 10), untilDone("abc;def", ";"), keys({ a: 1, b: 2 }, "-"),
      new Sum().add(ints), new Late(3).s, new Late(0).s].join(",");
  }
  const reference = cases();
  let same = true;
  for (let i = 0; i < 20000 && same; i++) same = cases() === reference;
  const long = [entered(30000), entered(30001)].join(",");
  const late = [reads(7, 2), reads("ab", 2), scales([1, 2], "3"), scales([1, 2], undefined), nested(["a", "b"]),
    oneArm(["5", 9]), untilDone(["a", ";"], ";"), closes(2, "k"), keys("xy", 1),
    Sum.prototype.add.call({ t: 1, bump(v) { this.t -= v; } }, [1])].join(",");
  return same && long === "720028,810060" && late === "NaN,NaN,9,NaN,0a0a1a2b0b1b2,055,3,00k1k,0111,0"
    ? "loop unwritten ok"
    : "loop unwritten failed " + cases() + " against " + reference + " / " + long + " / " + late;
})();
