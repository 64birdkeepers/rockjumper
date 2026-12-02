// A seeded `Math.random`, whose overflowing sum hands back to an interpreter reading `seed`
// from the scope.
var scopeStoreRandom = (function () {
    var seed = 49734321;
    return function () {
        seed = ((seed + 0x7ed55d16) + (seed << 12)) & 0xffffffff;
        seed = ((seed ^ 0xc761c23c) ^ (seed >>> 19)) & 0xffffffff;
        seed = ((seed + 0x165667b1) + (seed << 5)) & 0xffffffff;
        seed = ((seed + 0xd3a2646c) ^ (seed << 9)) & 0xffffffff;
        seed = ((seed + 0xfd7046c5) + (seed << 3)) & 0xffffffff;
        seed = ((seed ^ 0xb55a4f09) ^ (seed >>> 16)) & 0xffffffff;
        return seed;
    };
})();
var scopeStoreTotal = 0, scopeStoreLast = 0;
for (var scopeStoreStep = 0; scopeStoreStep < 2000; scopeStoreStep++) {
    scopeStoreLast = scopeStoreRandom();
    scopeStoreTotal = (scopeStoreTotal + (scopeStoreLast & 0xfffffff)) % 1000000007;
}
// Worked out apart from any engine.
if (scopeStoreLast !== 786206763 || scopeStoreTotal !== 47454985)
    throw Error('seed ' + scopeStoreLast + ', total ' + scopeStoreTotal);

// The first and third lines alone, which is all it takes.
var scopeStoreTwo = (function () {
    var seed = 49734321;
    return function () {
        seed = ((seed + 0x7ed55d16) + (seed << 12)) & 0xffffffff;
        seed = ((seed + 0x165667b1) + (seed << 5)) & 0xffffffff;
        return seed;
    };
})();
for (var scopeStoreStep = 0; scopeStoreStep < 39; scopeStoreStep++) scopeStoreTwo();
if (scopeStoreTwo() !== -223543479) throw Error('two lines');
var scopeStoreResult = 'scope store overflow ok';
