// Promise combinators over arrays walked by index and over arrays whose iteration is not the
// realm's, holes and indexed getters included.
var out = [];
function record(label, promise) {
  return promise.then(
    function (v) { out.push(label + ':' + (Array.isArray(v) ? v.map(describe).join('/') : describe(v))); },
    function (e) { out.push(label + '!' + (e && e.errors ? e.errors.join('/') : e)); }
  );
}
function describe(v) {
  return v && typeof v === 'object' && 'status' in v ? v.status[0] + (v.value !== undefined ? v.value : v.reason) : String(v);
}

var many = [];
for (var i = 0; i < 2000; i++) many.push(i % 3 ? Promise.resolve(i) : i);
var tail = [];
record('all-many', Promise.all(many).then(function (v) { return v.reduce(function (a, b) { return a + b; }, 0); }));

var holes = [Promise.resolve(1), , 3];
Object.defineProperty(Array.prototype, 1, { get: function () { return 'got'; }, configurable: true });
record('holes', Promise.all(holes));
delete Array.prototype[1];

var growing = [1, 2];
var thenable = { get then() { growing.push(Promise.resolve('late')); return function (ok) { ok('thenable'); }; } };
growing.push(thenable);
record('growing', Promise.all(growing));

record('settled', Promise.allSettled([Promise.resolve('a'), Promise.reject('b'), 'c']));
record('any', Promise.any([Promise.reject('x'), Promise.resolve('y')]));
record('any-none', Promise.any([Promise.reject('p'), Promise.reject('q')]));
record('race', Promise.race([new Promise(function () {}), Promise.resolve('fast')]));
record('reject', Promise.all([Promise.resolve(1), Promise.reject('no'), 3]));

var own = [Promise.resolve(1), 2];
own[Symbol.iterator] = function* () { yield 'own'; };
record('own-iterator', Promise.all(own));
class List extends Array {}
var sub = List.of(Promise.resolve('s1'), 's2');
record('subclass', Promise.all(sub));

var saved = Array.prototype[Symbol.iterator];
Array.prototype[Symbol.iterator] = function* () { yield 'replaced'; };
record('replaced', Promise.all([1, 2, 3]));
Array.prototype[Symbol.iterator] = saved;
record('restored', Promise.all([4, Promise.resolve(5)]));

var combinatorArraysDone = Promise.all(out).then(function () { return null; });
