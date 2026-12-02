// `Array.isArray` as an instruction answering arrays and ordinary objects, everything else, proxies
// first, left to the engine.
function check(x) { return Array.isArray(x); }

var subclassed = new (class Rows extends Array {})();
subclassed.push(1, 2);
var plain = [1, 2, 3];
var things = [
    plain,
    subclassed,
    [],
    {},
    { length: 2, 0: 'a', 1: 'b' },          // array-like, and not an array
    'str',
    7,
    true,
    null,
    undefined,
    new Uint8Array(2),
    new Int32Array(0),
    new Proxy(plain, {}),                    // answers for its target, an array
    new Proxy({}, {}),                       // and for this one, not
    new Proxy(new Proxy(plain, {}), {}),     // through two of them
    Object.create(null),
    Object.freeze([1]),
    arguments_of(1, 2),
    function () {},
    new Date(0),
    /re/,
    new Map(),
    Symbol.iterator,
];
function arguments_of() { return arguments; }

var answers = '';
var count = 0;
for (var round = 0; round < 40000; round++) {
    for (var at = 0; at < things.length; at++) if (check(things[at])) count++;
}
for (var k = 0; k < things.length; k++) answers += (check(things[k]) ? '1' : '0');

// A proxy whose target stops being an array is not a thing that can happen, but a *revoked* one
// throws, and the walk has to reach the throw.
var revocable = Proxy.revocable([1], {});
revocable.revoke();
var threw = '';
try { check(revocable.proxy); } catch (error) { threw = error.constructor.name; }

// And the built-in replaced, which the guard in the generated code has to notice.
var replaced = 0;
var original = Array.isArray;
Array.isArray = function () { return 'mine'; };
for (var again = 0; again < 2000; again++) if (check(plain) === 'mine') replaced++;
Array.isArray = original;
print('is-array ' + answers + ' ' + count + ' ' + threw + ' ' + replaced + ' ' + check(plain));
