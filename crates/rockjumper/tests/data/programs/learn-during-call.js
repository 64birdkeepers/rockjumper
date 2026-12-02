// A call site whose records are rewritten while its callee runs, so the caller holds nothing of
// them across the call.
function makeAdder(k) { return function(x) { return (x + k) & 65535; }; }
function makeScaler(k) { return function(x) { return (x * k) & 65535; }; }

// Every call of this meets callees the sites inside it have never seen, fresh closures, and
// natives reached by name. Each one is a record filed while `churn` itself is a live call.
function churn(seed) {
    var total = seed;
    var fresh = [makeAdder(seed & 7), makeScaler((seed & 3) + 1), makeAdder(seed & 15)];
    for (var i = 0; i < fresh.length; i++) total = fresh[i](total) & 65535;
    total += Math.max(seed & 31, 3) + Math.min(seed & 15, 9);
    total += [seed & 7, 2, 5].indexOf(2) + String(seed & 3).length;
    return total & 65535;
}

// One site, many callees, past what the site can remember it is megamorphic, and every call is
// one the engine is asked to make while the site's records keep moving.
var ways = [
    function(x) { return churn(x) ^ 1; },
    function(x) { return churn(x + 1) ^ 2; },
    function(x) { return churn(x + 2) ^ 3; },
    function(x) { return churn(x + 3) ^ 4; },
    function(x) { return churn(x + 4) ^ 5; },
    function(x) { return churn(x + 5) ^ 6; },
    Math.round,
    parseInt
];
function through(way, x) { return way(x) | 0; }

var total = 0;
for (var round = 0; round < 6000; round++) {
    for (var at = 0; at < ways.length; at++) {
        total = (total + through(ways[at], (round * 7 + at) & 1023)) & 0x3FFFFFFF;
    }
}
// The same shape through a method call, where the receiver decides the callee.
var holders = [
    { step: function(x) { return churn(x) & 255; } },
    { step: function(x) { return (churn(x) >> 1) & 255; } },
    { step: function(x) { return (churn(x) >> 2) & 255; } }
];
for (var i = 0; i < 20000; i++) {
    var holder = holders[i % holders.length];
    total = (total + holder.step(i & 511)) & 0x3FFFFFFF;
}
print('learn-during-call ' + total);
