// A proxy's `get` trap called where reads end their instruction, every answer vouched for by the
// target, traps of every kind.
var out = [];
var target = { a: 1, b: 2, m: function (x) { return this === p ? 'self:' + x : 'other'; } };
var seen = 0;
var p = new Proxy(target, { get: function (t, k, r) { seen++; return k === 'a' ? t.a * 10 : Reflect.get(t, k, r); } });
var s = 0;
for (var i = 0; i < 3000; i++) s += p.a + p.b;
out.push(s + ':' + seen);
out.push(p.m(7));
function Thing() { this.v = 3; }
Thing.prototype.get = function () { return this.v + this.w(); };
Thing.prototype.w = function () { return 4; };
var thing = new Proxy(new Thing(), { get: function (t, k, r) { return Reflect.get(t, k, r); } });
var acc = 0;
for (var i = 0; i < 2000; i++) acc += thing.get();
out.push(acc);

out.push(new Proxy({ z: 5 }, { get: Reflect.get }).z);
out.push(new Proxy({}, { get: (t, k) => 'arrow:' + String(k) }).q);
out.push(new Proxy({}, { get: function (t, k) { return this.tag + k; }.bind({ tag: 'bound:' }) }).r);
out.push(typeof new Proxy({}, { get: function* () { yield 1; } }).g.next);
out.push(new Proxy({}, { get: async function () { return 1; } }).h instanceof Promise);
try { new Proxy({}, { get: function () { throw new Error('thrown'); } }).x; } catch (e) { out.push(e.message); }
var marks = new Proxy({}, { get: function () { var f = () => new.target; return [typeof new.target, typeof f(), typeof eval('new.target')].join('/'); } });
out.push(marks.k);

var frozen = Object.freeze({ fixed: 1 });
var liar = new Proxy(frozen, { get: function () { return 2; } });
try { liar.fixed; out.push('no check'); } catch (e) { out.push(e instanceof TypeError ? 'frozen checked' : 'wrong error'); }
out.push(liar.other);
var setterOnly = {};
Object.defineProperty(setterOnly, 'w', { set: function () {}, configurable: false });
try { new Proxy(setterOnly, { get: function () { return 3; } }).w; out.push('no check'); } catch (e) { out.push(e instanceof TypeError ? 'accessor checked' : 'wrong error'); }
out.push(String(new Proxy(setterOnly, { get: function () { return undefined; } }).w));
var revocable = Proxy.revocable({}, { get: function () { return 1; } });
revocable.revoke();
try { revocable.proxy.x; } catch (e) { out.push(e instanceof TypeError ? 'revoked' : 'wrong error'); }

var base = { get who() { return this === plain ? 'proxy receiver' : 'target receiver'; } };
var plain = new Proxy(base, {});
out.push(plain.who);
var handler = {};
var lazy = Proxy.revocable({ y: 9 }, handler);
Object.defineProperty(handler, 'get', { get: function () { lazy.revoke(); return function (t, k) { return t[k] + 1; }; } });
out.push(lazy.proxy.y);

// Keyed reads, an index, an observable array's `list[i]`, into a local, onto the stack and
// as a name, a symbol, an index that spells itself as a string to the trap.
var arr = new Proxy([10, 20, 30], { get: function (t, k, r) { return k === 'length' ? t.length : typeof k === 'string' && !isNaN(k) ? t[k] * 2 : Reflect.get(t, k, r); } });
function keyed(a, n) { var s = 0; for (var i = 0; i < n; i++) { var j = i % 3; var v = a[j]; s += v + a[j] + a['length']; } return s; }
out.push(keyed(arr, 3000));
var kinds = new Proxy({}, { get: function (t, k) { return typeof k + ':' + String(k); } });
out.push([kinds[Symbol.iterator], kinds[1], kinds['x'], kinds[-0]].join(','));

var proxyGetTrapsResult = out.join(' ');
