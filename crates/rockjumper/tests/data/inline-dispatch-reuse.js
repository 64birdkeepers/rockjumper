// Random hot functions over objects whose layouts change, made fresh each case by `new Function`
// and called from one site. The site inlines several of their bodies behind a compare of the
// callee's body number. Seed 630's first 49 cases free a body inlined there whose nodes all folded
// away, and a function made later took its number. Each case's answers are hashed per phase.
const seen = [];
let seed = 630;
const rnd = () => { seed ^= seed << 13; seed ^= seed >>> 17; seed ^= seed << 5; return (seed >>> 0) / 4294967296; };
const pick = (l) => l[Math.floor(rnd() * l.length)];
const int = (n) => Math.floor(rnd() * n);
const KEYS = ['p', 'q', 'r', 's'];
function value(d) {
  const k = rnd();
  if (d > 2 || k < 0.3) return pick(['i', 'x', 'y', '0', '1', '-1', '1.5', '-0', 'NaN', '"s"', 'undefined', 'null', '0x7fffffff', '(i - 3)']);
  if (k < 0.45) return 'o.' + pick(KEYS);
  if (k < 0.55) return 'a[' + index() + ']';
  if (k < 0.62) return 't[' + index() + ']';
  if (k < 0.68) return 'a.length';
  if (k < 0.72) return 'arguments.length';
  if (k < 0.76) return 'g(' + value(d + 1) + ')';
  if (k < 0.80) return '(' + value(d + 1) + ' in o)';
  if (k < 0.84) return 'o[' + pick(KEYS.map((k) => JSON.stringify(k)).concat(['k'])) + ']';
  return '(' + value(d + 1) + ' ' + pick(['+', '-', '*', '|', '&', '<', '===', '>>', '%']) + ' ' + value(d + 1) + ')';
}
const index = () => pick(['i', '0', '1', 'i + 1', 'a.length', 'a.length - 1', '-1', '7', 'i & 3', '(x | 0)', '"1"', '1.5']);
function stmt(d) {
  const k = rnd();
  if (d < 2 && k < 0.12) return 'if (' + value(1) + ') { ' + block(d + 1) + ' } else { ' + block(d + 1) + ' }';
  if (d < 2 && k < 0.2) return 'for (let j = 0; j < 3; j++) { i = j; ' + block(d + 1) + ' }';
  if (k < 0.3) return 'o.' + pick(KEYS) + ' = ' + value(1) + ';';
  if (k < 0.36) return 'delete o.' + pick(KEYS) + ';';
  if (k < 0.46) return 'a[(' + index() + ') & 1023] = ' + value(1) + ';';
  if (k < 0.5) return pick(['a.push(' + value(1) + ');', 'a.pop();', 'a.length = ' + pick(['0', '2', 'a.length + 1', '8']) + ';', 'a.shift();', 'a.unshift(' + value(1) + ');']);
  if (k < 0.56) return 't[' + index() + '] = ' + value(1) + ';';
  if (k < 0.6) return 'o = ' + pick(['{ p: 1 }', '{ q: 2, p: 3 }', 'Object.create(o)', '[1, 2]', '{ __proto__: null, p: 4 }', 'o']) + ';';
  if (k < 0.64) return 'a = ' + pick(['[1, 2, 3]', '[1.5, 2.5]', '["a", , "c"]', 'new Array(4)', '[o, 1]', 'a.slice()', 'a']) + ';';
  if (k < 0.67) return 'try { ' + block(d + 1) + ' } catch (e) { x = 1; }';
  if (k < 0.7) return 'if (' + value(1) + ') return ' + value(1) + ';';
  return pick(['x', 'y']) + ' = ' + value(0) + ';';
}
function block(d) { let s = ''; for (let n = 1 + int(3); n > 0; n--) s += stmt(d) + ' '; return s; }
const show = (v) => typeof v === 'number' ? (Object.is(v, -0) ? '-0' : String(v)) : typeof v === 'string' ? JSON.stringify(v.length > 64 ? v.slice(0, 64) + v.length : v) : typeof v === 'object' ? (v === null ? 'null' : Array.isArray(v) ? 'arr' + v.length : 'obj') : String(v);
const hash = (h, s) => { for (let i = 0; i < s.length; i++) h = Math.imul(h ^ s.charCodeAt(i), 16777619) >>> 0; return h; };
const N = 49;
const CALLS = 4000;
const state = (o, a, t) => {
  let s = '';
  try { s += Object.keys(o).map((k) => k + '=' + show(o[k])).join(','); } catch (e) { s += e.name; }
  try { s += '|' + a.length + ':' + Array.from({ length: Math.min(a.length, 12) }, (_, i) => show(a[i])).join(','); } catch (e) { s += e.name; }
  return s + '|' + Array.from(t).join(',');
};
for (let f = 0; f < N; f++) {
  const body = 'let x = 0, y = 0, i = c; const k = "' + pick(KEYS) + '"; ' + block(0) + ' return ' + value(0) + ';';
  let fn;
  try { fn = new Function('o', 'a', 't', 'c', 'g', body); } catch (e) { seen.push(f + ' syntax ' + e.name); continue; }
  const g = (v) => (typeof v === 'number' ? v + 1 : v);
  const line = [];
  // Phase 0 keeps the layouts steady so the body specializes; the next ones change them under it.
  const phases = [
    () => [{ p: 1, q: 2 }, [1, 2, 3, 4], new Int32Array(4)],
    () => [{ q: 2, p: 1.5 }, [1.5, 2.5, 3.5], new Float64Array(3)],
    () => [{ p: 's', r: 1, __proto__: { q: 9 } }, ['a', , 'c', {}], new Uint8Array(new ArrayBuffer(8, { maxByteLength: 16 }))],
    () => [{ p: 1, q: 2 }, [1, 2, 3, 4], new Int32Array(4)],
  ];
  for (const make of phases) {
    let h = 0x811c9dc5;
    let [o, a, t] = make();
    for (let k = 0; k < CALLS; k++) {
      let r;
      try { r = show(fn(o, a, t, k & 7, g)); } catch (e) { r = e.name; }
      h = hash(h, r);
      if (a.length > 64) a.length = 8;
      if ((k & 1023) === 1023) { try { if (t.buffer.resizable) t.buffer.resize(int(3) * 8); } catch (e) {} }
    }
    h = hash(h, state(o, a, t));
    line.push(h.toString(16));
  }
  seen.push(f + ' ' + line.join(' '));
}
var inlineDispatchReuseResult = seen.join('|');
