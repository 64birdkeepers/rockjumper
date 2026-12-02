'use strict';

// A key written as a string in brackets reads as the name it spells, and one starting as a number
// stays an index or a typed array's element. Expected values are node's.
const out = [];
const o = { p1: 1, get g() { return 'getter'; }, 'p 1': 2, '': 'empty', NaN: 'nan', '01': 'zero-one' };
out.push(o['p1'], o['g'], o['p 1'], o[''], o['NaN'], o['01'], o['p1'], o['__proto__'] === Object.prototype);
o['p1'] += 5; o['q'] ??= 'set'; o['p1']++; out.push(o['p1'], o['q'], delete o['q'], 'q' in o);
const ta = new Uint8Array([7, 8]);
Uint8Array.prototype['x'] = 'proto-x';
Object.defineProperty(Uint8Array.prototype, '1.5', { value: 'leak', configurable: true });
out.push(ta['0'], ta['1'], ta['x'], ta['1.5'], ta['-0'], ta['length'], ta['2']);
class A { m() { return 'A.m'; } }
class B extends A { m() { return super['m']() + '+B'; } }
out.push(new B()['m'](), o?.['p1'], null?.['p1'], [1, 2, 3]['length'], 'str'['length'], 'str'['0']);
const arr = []; arr['0'] = 'a'; arr['5'] = 'b'; out.push(arr.length, arr['length']);
const frozen = Object.freeze({ k: 1 });
try { frozen['k'] = 2; } catch (e) { out.push(e.message); }
try { undefined['p1']; } catch (e) { out.push(e.message); }
const proxied = new Proxy({}, { get: (t, key) => typeof key + ':' + key });
out.push(proxied['p1'], proxied['0']);
let order = ''; const obj = { get a() { order += 'a'; return { set b(v) { order += 'b' + v; } }; } };
obj['a']['b'] = 1; out.push(order);
const { ['p1']: one, ['p 1']: two } = o; out.push(one, two);
out.map(String).join("|");
