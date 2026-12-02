// Integer keys of ordinary objects and absent indices answered in the chain, sparse records, holes
// and every prototype answering an index.
var out = [];
var delimiters = {}; delimiters[9] = true; delimiters[10] = true; delimiters[13] = true; delimiters[32] = true;
var far = {}; far[100000] = 'far'; far[7] = 'seven';
var count = 0, hits = 0;
for (var round = 0; round < 3; round++) for (var code = 0; code < 200; code++) { if (delimiters[code]) count++; if (far[code] !== undefined) hits++; }
out.push(count, hits, far[100000], delimiters[300]);
var holes = [1, , 3]; holes[10] = 11;
var seen = [];
for (var i = 0; i < 12; i++) seen.push(holes[i] === undefined ? '_' : holes[i]);
out.push(seen.join(''));
var base = { 3: 'three' }, child = Object.create(base), arrayProto = Object.create([10, 20, 30]);
var getterProto = Object.create(null); Object.defineProperty(getterProto, '4', { get: function () { return 'got'; } });
var viaGetter = Object.create(getterProto), viaString = Object.create(new String('abc')), viaProxy = Object.create(new Proxy({}, { get: function (t, k) { return 'trap ' + String(k); } }));
var answers = [];
for (var round = 0; round < 3; round++) answers = [child[3], child[2], arrayProto[1], arrayProto[5], viaGetter[4], viaGetter[5], viaString[1], viaString[9], viaProxy[2]];
out.push(answers.join(','));
var plain = {}, late = [];
for (var i = 0; i < 40; i++) { if (i === 20) Object.prototype[6] = 'inherited'; late.push(plain[6] === undefined ? 0 : 1); }
delete Object.prototype[6];
out.push(late.join(''), plain[6]);
Object.defineProperty(Array.prototype, '1', { get: function () { return 'from proto'; }, configurable: true });
out.push([0, , 2][1]);
delete Array.prototype[1];
var plainElementsResult = out.join(' ');
