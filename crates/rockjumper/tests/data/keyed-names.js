// Keyed reads and writes by strings and symbols on every kind of receiver, once the shared table
// has learned each answer.
var out = [];
var keys = ['ssfi', 'lockSsfi', 'object', 'message', 'negate'];
var sym = Symbol('s');

function read(o, k) { return o[k]; }
function write(o, k, v) { o[k] = v; }
function sum(n, f) { var s = 0; for (var i = 0; i < n; i++) s += f(i); return s; }

var flags = Object.create(null);
for (var i = 0; i < keys.length; i++) flags[keys[i]] = i;
var plain = { a: 1 };
for (var i = 0; i < keys.length; i++) plain[keys[i]] = i * 2;
out.push(sum(5000, function (i) { return read(flags, keys[i % 5]) + read(plain, keys[i % 5]); }));
// Freshly made strings with the same text.
out.push(sum(2000, function (i) { return read(plain, 'mess' + 'age'.slice(0, 3)) + read(flags, ['neg', 'ate'].join('')); }));
// Writes, own slots, then additions to fresh records.
for (var i = 0; i < 3000; i++) write(flags, keys[i % 5], i);
out.push(keys.map(function (k) { return flags[k]; }).join(','));
var made = [];
for (var i = 0; i < 2000; i++) { var o = Object.create(null); for (var j = 0; j < 5; j++) write(o, keys[j], i + j); made.push(o); }
out.push(made[1999].negate + made[7].ssfi);
// Symbols.
var bag = {};
for (var i = 0; i < 3000; i++) write(bag, sym, i);
out.push(read(bag, sym));

// Strings that spell an index, and `length`.
var arr = [10, 20, 30];
arr.extra = 'x';
out.push(sum(2000, function (i) { return read(arr, '1') + read(arr, 'length') + (read(arr, 'extra') === 'x' ? 1 : 0); }));
for (var i = 0; i < 2000; i++) write(arr, '3', i);
write(arr, 'length', 2);
out.push(arr.length + ':' + arr[3] + ':' + arr[1]);
var str = new String('abc');
out.push(sum(1000, function (i) { return read(str, 'length') + (read(str, '1') === 'b' ? 1 : 0); }));

// Getters and setters, own and inherited, absent names, a prototype that gains the name.
var proto = { get g() { return 7; }, set s(v) { this.seen = v; } };
var child = Object.create(proto);
var own = { get mine() { return 3; } };
out.push(sum(2000, function (i) { return read(child, 'g') + read(own, 'mine') + (read(child, 'missing') === undefined ? 1 : 0); }));
for (var i = 0; i < 2000; i++) write(child, 's', i);
out.push(child.seen + ':' + Object.prototype.hasOwnProperty.call(child, 's'));
proto.missing = 'found';
out.push(read(child, 'missing'));
delete proto.missing;
out.push(String(read(child, 'missing')));

// Frozen, a quiet refusal in sloppy code.
var frozen = Object.freeze({ ssfi: 1 });
for (var i = 0; i < 2000; i++) write(frozen, 'ssfi', i);
out.push(frozen.ssfi);

// A typed array's canonical numeric names are elements, absent past the end, whatever the
// prototypes hold.
var ta = new Uint8Array(4);
Uint8Array.prototype.Infinity = 'proto';
Object.prototype['1.5'] = 'proto';
out.push(sum(1000, function (i) { return (read(ta, 'Infinity') === undefined ? 1 : 0) + (read(ta, '1.5') === undefined ? 1 : 0); }));
delete Uint8Array.prototype.Infinity;
delete Object.prototype['1.5'];

// A proxy answers for itself, `arguments` has its own `length`.
var p = new Proxy({ a: 1 }, { get: function (t, k) { return k === 'a' ? 5 : 'trap'; } });
out.push(sum(1000, function (i) { return read(p, 'a'); }) + ':' + read(p, 'zz'));
function args() { return read(arguments, 'length') + read(arguments, '0'); }
out.push(sum(1000, function (i) { return args(1, 2, 3); }));

var keyedNamesResult = out.join(' ');
