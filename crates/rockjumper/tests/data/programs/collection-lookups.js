// `Map.get`, `Map.has`, `Set.has` and weak lookups called as leaves from compiled code.
var map = new Map();
var set = new Set();
var keyObjects = [];
for (var i = 0; i < 400; i++) {
    map.set(i, i * 2);
    map.set('k' + i, i);
    set.add(i);
    var held = { at: i };
    keyObjects.push(held);
    map.set(held, i);
    set.add(held);
}
var weakMap = new WeakMap();
var weakSet = new WeakSet();
for (var w = 0; w < keyObjects.length; w++) { weakMap.set(keyObjects[w], w); weakSet.add(keyObjects[w]); }

function lookup(m, s, wm, ws, key, object) {
    var total = 0;
    total += m.get(key) | 0;
    if (m.has(key)) total++;
    if (s.has(key)) total += 2;
    total += m.get(object) | 0;
    if (s.has(object)) total += 4;
    total += wm.get(object) | 0;
    if (wm.has(object)) total += 8;
    if (ws.has(object)) total += 16;
    return total;
}

var sum = 0;
for (var round = 0; round < 4000; round++) {
    for (var at = 0; at < 20; at++) {
        sum = (sum + lookup(map, set, weakMap, weakSet, at, keyObjects[at])) & 0x3FFFFFFF;
    }
}

// The keys that are not there, the keys that need SameValueZero rather than ===, and the ones a
// weak collection refuses to hold at all.
var edges = '';
edges += map.get('missing') + ' ' + map.has('missing') + ' ' + set.has('missing') + ' ';
map.set(NaN, 'nan'); set.add(NaN); map.set(-0, 'zero');
edges += map.get(NaN) + ' ' + set.has(NaN) + ' ' + map.get(0) + ' ' + map.get(-0) + ' ';
edges += weakMap.get(7) + ' ' + weakMap.has(7) + ' ' + weakSet.has('str') + ' ';
edges += weakMap.get(Symbol.iterator) + ' ';

// A wrong receiver must still throw, from a warmed site.
function wrong(m) { try { return Map.prototype.get.call(m, 1); } catch (error) { return error.constructor.name; } }
var thrown = '';
for (var again = 0; again < 2000; again++) thrown = wrong(set) + ' ' + wrong({}) + ' ' + wrong(null);
print('collection-lookups ' + sum + ' ' + edges + thrown);
