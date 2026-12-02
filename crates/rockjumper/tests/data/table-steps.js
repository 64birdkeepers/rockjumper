// Map and Set steps compiled in place (`Op::TableNext`), destructured, mutated, rebuilt, broken off
// and cleared.
function tableSteps() {
  var out = [];
  function entries(m) { var s = ''; for (const [k, v] of m) s += k + '=' + v + ';'; return s; }
  function keys(m) { var s = ''; for (const k of m.keys()) s += k; return s; }
  function values(m) { var s = 0; for (const v of m.values()) s += v; return s; }
  function setValues(set) { var s = 0; for (const x of set) s += x; return s; }
  function setKeys(set) { var s = 0; for (const x of set.keys()) s += x; return s; }
  function whole(m) { var s = ''; for (const e of m) s += e[0] + e.length; return s; }
  function deleting(m) { var s = ''; for (const [k, v] of m) { s += k; if (v % 3 === 0) m.delete(k); } return s + '|' + m.size; }
  function growing(m) { var s = ''; var n = 0; for (const [k] of m) { s += k; if (n++ < 20) m.set('g' + n, n); } return s; }
  function partial(m) {
    const it = m[Symbol.iterator]();
    var s = '';
    for (const [k] of it) { s += k; if (k === 'b') break; }
    const r = it.next();
    return s + JSON.stringify(r.value) + r.done;
  }
  function three(m) { var s = ''; for (const [a, b, c] of m) s += a + b + c; return s; }
  function swapped(m) { var s = 0; for (let [k, v] of m) { [k, v] = [v, k]; s += k; } return s; }
  function clearing(m) { var s = ''; for (const [k] of m) { s += k; if (k === 'b') { m.clear(); m.set('z', 1); } } return s; }
  function* pairs(m) { for (const [k, v] of m) yield k + v; }
  function generated(m) { var s = ''; for (const x of pairs(m)) s += x; return s; }
  function before(m) { const it = m.keys(); m.set('x', 1); m.set('y', 2); var s = ''; for (const k of it) s += k; return s; }
  function setBefore(set) { const it = set.entries(); set.add(5); var s = ''; for (const [a, b] of it) s += a + b; return s; }
  for (var round = 0; round < 400; round++) {
    out.length = 0;
    var m = new Map([['a', 1], ['b', 2], ['c', 3], ['d', 4], ['e', 5], ['f', 6]]);
    var set = new Set([1, 2, 3, 4]);
    out.push(entries(m), keys(m), values(m), setValues(set), setKeys(set), whole(m), partial(m), three(m), swapped(m), generated(m));
    out.push(deleting(new Map(m)), growing(new Map(m)), clearing(new Map(m)), entries(new Map()) + '.', before(new Map()), setBefore(new Set()));
  }
  return out.join(' ');
}
var tableStepsResult = tableSteps();
