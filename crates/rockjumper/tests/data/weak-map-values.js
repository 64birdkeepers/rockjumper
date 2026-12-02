var weakValueMaps = [], weakValueKeys = [];
function putWeakValue(kind, symbolKey) {
    var key = symbolKey ? Symbol('key') : {};
    var map = new WeakMap();
    var value;
    if (kind === 0) value = ['a', 'b', 'c'].join('').repeat(31);
    if (kind === 1) value = 'x'.repeat(64) + 'y'.repeat(64);
    if (kind === 2) value = ('q'.repeat(400) + 'z'.repeat(400)).slice(390, 410);
    if (kind === 3) value = BigInt('1234567890123456789012345678901234567890') + 7n;
    map.set(key, value);
    weakValueMaps.push(map);
    weakValueKeys.push(key);
}
for (var weakKind = 0; weakKind < 4; weakKind++) {
    putWeakValue(weakKind, false);
    putWeakValue(weakKind, true);
}

// The last value is reached only after values in other weak tables keep their keys alive.
var weakChain = [new WeakMap(), new WeakMap(), new WeakMap()], weakHead = {};
(function () {
    var middle = {}, tail = {};
    weakChain[0].set(weakHead, middle);
    weakChain[1].set(middle, tail);
    weakChain[2].set(tail, ['chain', 'value'].join('-').repeat(9));
})();

// Repeated references and cycles must be traced once without losing any outgoing edge.
var sharedCycle = { name: 'shared' }, sharedArray = [];
sharedCycle.self = sharedCycle;
sharedCycle.array = sharedArray;
for (var sharedIndex = 0; sharedIndex < 300; sharedIndex++) sharedArray.push(sharedCycle);
sharedArray[5000] = sharedCycle;

function checkWeakValues() {
    for (var kind = 0; kind < 4; kind++) {
        for (var symbol = 0; symbol < 2; symbol++) {
            var value = weakValueMaps[kind * 2 + symbol].get(weakValueKeys[kind * 2 + symbol]);
            if (kind === 0 && (value.length !== 93 || value.charAt(3) !== 'a')) throw Error('flat string');
            if (kind === 1 && (value.length !== 128 || value.charAt(63) !== 'x' || value.charAt(64) !== 'y')) throw Error('rope');
            if (kind === 2 && (value.length !== 20 || value.charAt(9) !== 'q' || value.charAt(10) !== 'z')) throw Error('slice');
            if (kind === 3 && String(value) !== '1234567890123456789012345678901234567897') throw Error('bigint');
        }
    }
    if (weakChain[2].get(weakChain[1].get(weakChain[0].get(weakHead))).length !== 99) throw Error('weak chain');
    if (sharedArray[5000].self.array[123] !== sharedCycle) throw Error('cycle');
}
gc();
for (var weakWarm = 0; weakWarm < 250; weakWarm++) checkWeakValues();
gc();
checkWeakValues();
var weakMapValuesResult = 'weak map values ok';
