const names = (o) => Object.getOwnPropertyNames(o).join('.');
function P(k) { this.a = k; this.b = k; this.c = k; this.d = k; }
const p = new P(1), q = new P(2);
const hidden = new P(3); Object.defineProperty(hidden, 'h', { value: 1, enumerable: false });
const symbolic = new P(4); symbolic[Symbol('s')] = 1;
const indexed = { 1: 'x', a: 'y', 0: 'z' };
const deleted = { a: 1, b: 2, c: 3 }; delete deleted.b;
const accessor = { get g() { return 1; }, x: 1 };
const bare = Object.create(null); bare.n = 1; bare.m = 2;
const frozen = Object.freeze({ f: 1, g: 2 });
const first = Object.getOwnPropertyNames(p); first.push('pushed');
const results = [names(p), names(q), first.join('.'), names(p), names(hidden), names(symbolic), names(indexed), names(deleted), names(accessor), names(bare), names(frozen), names({}), names('ab'), names(5), names([7, 8]), names(new (class { x = 1; #y = 2; z = 3 })())];
const many = {}; for (let i = 0; i < 40; i++) many['k' + i] = i; delete many.k3; results.push(names(many).split('.').length);
try { Object.getOwnPropertyNames(null); } catch (e) { results.push(e.name); }
results.join(' ')
