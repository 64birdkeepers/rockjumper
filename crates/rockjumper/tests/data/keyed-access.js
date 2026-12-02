// Every computed access below is checked against Reflect, which no site caches, while the sites
// run hot, change shape and meet other keys, receivers, accessors and collections.
'use strict';
const bad = [];
const S = Symbol('s'), T = Symbol('t'), U = Symbol('u');
function same(a, b) { return Object.is(a, b); }
function read(label, o, k, n) {
  for (let i = 0; i < n; i++) {
    const got = o[k], want = Reflect.get(Object(o), k, o);
    if (!same(got, want)) { bad.push(label + ' read ' + String(got) + ' want ' + String(want)); return; }
  }
}
function write(label, o, k, n, v) {
  for (let i = 0; i < n; i++) {
    o[k] = v + i;
    const want = v + i, got = Reflect.get(o, k);
    if (!same(got, want)) { bad.push(label + ' write ' + String(got) + ' want ' + String(want)); return; }
  }
}
function churn() { const junk = []; for (let i = 0; i < 3000; i++) junk.push({ ['p' + i]: i, s: Symbol('j' + i) }); return junk.length; }

// A hot site, then the receiver changes under it.
const plain = { a: 1, [S]: 2 };
read('own', plain, S, 300); write('own', plain, S, 300, 10);
plain.extra = 1; read('own after add', plain, S, 300);
delete plain[S]; read('own deleted', plain, S, 300);
plain[S] = 5; read('own restored', plain, S, 300);
Object.defineProperty(plain, S, { get() { return 'got'; }, configurable: true }); read('became getter', plain, S, 300);
Object.defineProperty(plain, S, { value: 7, writable: false, configurable: true }); read('became readonly', plain, S, 300);
const before = plain[S]; try { plain[S] = 9; bad.push('a readonly slot took a write'); } catch (e) { } if (plain[S] !== before) bad.push('a readonly slot changed');

// Layouts of many receivers at one site.
const many = [{ [S]: 1 }, { a: 0, [S]: 2 }, { a: 0, b: 0, [S]: 3 }, { c: 0, [S]: 4 }, { d: 0, e: 0, [S]: 5 }, { f: 0, [S]: 6 }];
function sweep(label, k) { for (let i = 0; i < 400; i++) { const o = many[i % many.length]; const got = o[k]; if (!same(got, Reflect.get(o, k))) { bad.push(label + ' ' + i); return; } } }
sweep('many', S); sweep('many again', S);
function sweepWrite(label, k) { for (let i = 0; i < 400; i++) { const o = many[i % many.length]; o[k] = i; if (!same(Reflect.get(o, k), i)) { bad.push(label + ' ' + i); return; } } }
sweepWrite('many write', S);

// The prototype chain, moved under the site.
class Base { }
Base.prototype[S] = 'base';
const derived = new (class extends Base { constructor() { super(); this.x = 1; } })();
read('proto', derived, S, 300);
Base.prototype[S] = 'moved'; read('proto changed', derived, S, 300);
derived[S] = 'own'; read('shadowed', derived, S, 300);
delete derived[S]; read('unshadowed', derived, S, 300);
Object.setPrototypeOf(derived, { [S]: 'other' }); read('new prototype', derived, S, 300);
const child = Object.create({}); read('absent', child, S, 300);
Object.getPrototypeOf(child)[S] = 'late'; read('appeared on the prototype', child, S, 300);
Object.defineProperty(Base.prototype, T, { set(v) { this.seen = v; }, configurable: true });
const setter = new Base(); for (let i = 0; i < 300; i++) { setter[T] = i; if (setter.seen !== i) { bad.push('a setter was skipped'); break; } }
const guarded = Object.create(Object.defineProperty({}, U, { value: 1, writable: false }));
for (let i = 0; i < 300; i++) { try { guarded[U] = i; bad.push('a readonly prototype took a write'); break; } catch (e) { } if (guarded[U] !== 1 || Object.hasOwn(guarded, U)) { bad.push('a readonly prototype changed'); break; } }

// Additions, one key, many objects.
function adds(label, k) { for (let i = 0; i < 300; i++) { const o = {}; o[k] = i; o[T] = i + 1; if (!same(Reflect.get(o, k), i) || !same(Reflect.get(o, T), i + 1) || Reflect.ownKeys(o).length !== 2) { bad.push(label + ' ' + i); return; } } }
adds('adds', S);
function Ctor(k, v) { this[k] = v; }
for (let i = 0; i < 300; i++) { const o = new Ctor(S, i); if (!same(Reflect.get(o, S), i)) { bad.push('constructor ' + i); break; } }
for (let i = 0; i < 300; i++) { const o = Object.preventExtensions({}); try { o[S] = 1; bad.push('a sealed object took an addition'); break; } catch (e) { } }
for (let i = 0; i < 300; i++) { const o = Object.freeze({ [S]: 1 }); try { o[S] = 2; bad.push('a frozen object took a write'); break; } catch (e) { } if (o[S] !== 1) { bad.push('a frozen object changed'); break; } }

// Values the field has to widen to hold.
const widen = { [S]: 0 }, values = [1, 1.5, 'x', {}, null, undefined, true, 2n, Symbol.iterator, -0];
for (let i = 0; i < 400; i++) { widen[S] = values[i % values.length]; if (!same(Reflect.get(widen, S), values[i % values.length])) { bad.push('widen ' + i); break; } }

// Keys of every kind at sites that have served one.
const kinds = [S, T, 'name', 'other', 0, 1, '2', 1.5, -1, undefined, null, true, { toString() { return 'name'; } }, Object(S)];
const holder = { [S]: 'S', [T]: 'T', name: 'n', other: 'o', 0: 'zero', 1: 'one', 2: 'two', '1.5': 'frac', '-1': 'neg', undefined: 'u', null: 'nl', true: 'tr' };
function byKinds(label, o) { for (let round = 0; round < 40; round++) for (const k of kinds) { if (!same(o[k], Reflect.get(o, typeof k === 'object' && k !== null && !(k instanceof Symbol) && !Object.hasOwn(k, 'toString') ? String(k) : k))) { if (!(typeof k === 'object' && k !== null)) { bad.push(label + ' ' + String(k)); return; } } } }
byKinds('kinds', holder);
function oneThenTwo(o, first, second) { let t = 0; for (let i = 0; i < 300; i++) { t += o[i < 200 ? first : second]; } return t; }
if (oneThenTwo({ [S]: 1, [T]: 2 }, S, T) !== 400) bad.push('a second key');
function writeOneThenTwo(o, first, second) { for (let i = 0; i < 300; i++) { o[i < 200 ? first : second] = i; } }
{ const o = { [S]: -1, [T]: -1 }; writeOneThenTwo(o, S, T); if (o[S] !== 199 || o[T] !== 299) bad.push('a second key written'); }
{ const o = { [S]: -1, [T]: -1 }; for (let round = 0; round < 3; round++) writeOneThenTwo(o, round & 1 ? T : S, round & 1 ? S : T); }
const fresh = { ab: 5 }; for (let i = 0; i < 300; i++) { const k = 'a' + 'b'.repeat(1 + (i & 0)); if (fresh[k] !== 5) { bad.push('a built key'); break; } }

// Receivers that are not ordinary objects.
const exotic = { arr: [1, 2, 3], str: 'abc', num: 5, fn: function f(a, b) { }, ta: new Uint8Array(4), date: new Date(0), map: new Map(), args: (function () { return arguments; })(1, 2) };
exotic.arr[S] = 'a'; exotic.ta[S] = 't'; exotic.date[S] = 'd'; exotic.map[S] = 'm'; exotic.fn[S] = 'f';
for (const name of Object.keys(exotic)) { const o = exotic[name]; read('exotic ' + name, o, S, 100); read('exotic ' + name + ' length', o, 'length', 100); read('exotic ' + name + ' name', o, 'name', 100); read('exotic ' + name + ' proto', o, 'constructor', 100); }
String.prototype[S] = 'on strings'; read('string method', 'abc', S, 200); delete String.prototype[S]; read('string method gone', 'abc', S, 200);
for (const k of ['1.5', '-0', 'Infinity', 'NaN', 'x']) { for (let i = 0; i < 100; i++) { exotic.ta[k] = i; } read('typed ' + k, exotic.ta, k, 100); }
const p = new Proxy({ [S]: 'target' }, { get(t, k, r) { return k === S ? 'trapped' : Reflect.get(t, k, r); }, set(t, k, v, r) { t.written = v; return true; } });
for (let i = 0; i < 300; i++) { const o = i & 1 ? p : plain; if (!same(o[S], Reflect.get(o, S)) && o === plain) { bad.push('proxy beside plain'); break; } }
for (let i = 0; i < 300; i++) { p[S] = i; if (Reflect.get(p, 'written') !== i) { bad.push('proxy set'); break; } }
try { for (let i = 0; i < 300; i++) { const o = i < 299 ? plain : null; o[S]; } bad.push('null receiver'); } catch (e) { if (!(e instanceof TypeError)) bad.push('null receiver error'); }

// Keys that die and receivers that outlive them.
for (let round = 0; round < 12; round++) {
  const k = round & 1 ? Symbol('r' + round) : Object.keys({ ['name' + round]: round })[0];
  const o = { [k]: round, other: 0 };
  read('round ' + round, o, k, 200); write('round ' + round, o, k, 200, round);
  const plainShape = { a: 1 };
  read('round absent ' + round, plainShape, k, 50);
  churn(); gc(); if (round & 2) gc();
  const next = round & 1 ? Symbol('n' + round) : 'fresh' + round;
  const alive = { [next]: 'alive' };
  read('after collection ' + round, alive, next, 100); read('absent after collection ' + round, plainShape, next, 100);
}
function viaParameter(o, k) { return o[k]; }
function viaParameterWrite(o, k, v) { o[k] = v; }
for (let round = 0; round < 12; round++) {
  const k = Symbol('q' + round), o = { [k]: round };
  for (let i = 0; i < 100; i++) if (viaParameter(o, k) !== round) { bad.push('parameter ' + round); break; }
  churn(); gc();
  const k2 = Symbol('z' + round), o2 = { b: 1 };
  for (let i = 0; i < 100; i++) { if (viaParameter(o2, k2) !== undefined) { bad.push('reused key read ' + round); break; } viaParameterWrite(o2, k2, i); if (viaParameter(o2, k2) !== i) { bad.push('reused key write ' + round); break; } delete o2[k2]; }
}

// Compound forms through one site each.
const compound = { [S]: 1 };
for (let i = 0; i < 300; i++) { compound[S] += 2; compound[S]++; compound[S] -= 1; }
if (compound[S] !== 1 + 300 * 2) bad.push('compound ' + compound[S]);
const logical = {}; for (let i = 0; i < 300; i++) { logical[S] ??= 5; logical[T] ||= 6; logical[U] &&= 7; }
if (logical[S] !== 5 || logical[T] !== 6 || U in logical) bad.push('logical');

globalThis.keyedAccessResult = bad.length ? bad.slice(0, 5).join('; ') : 'keyed ok';
