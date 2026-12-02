// Closures escape all the scopes they refer to, the Rust test collects before running them.
var captureDynamic = (function(x) { return function(x) { return () => eval('x'); }(83); })(999);
var captureWith = (function(x) { with ({x: 89}) { return () => x; } })(999);
var captureScopeChecks = (function outer() {
    function equal(actual, expected) {
        if (actual !== expected) throw new Error(String(actual) + ' !== ' + String(expected));
    }
    var x = 11;
    var checks = [];
    checks.push((function(x) { return function() { return () => x; }; })(23)());
    checks.push((function() { { let x = 31; return () => x; } })());
    checks.push((function() { try { throw 37; } catch (x) { return () => x; } })());
    checks.push((function() { switch (1) { case 1: let x = 41; return () => x; } })());
    checks.push((function() { if (true) { var x = 43; } return () => x; })());
    checks.push((function(a = () => x) { var x = 47; return a; })());
    checks.push((function(a = () => x) { function x() {} return a; })());
    checks.push((function(x, a = () => x) { var x = 53; return a; })(59));
    checks.push((function({x = 61} = {}, ...rest) { return () => x + rest[0]; })({}, 6));
    checks.push((function({[x]: value = x} = {}) { return () => value; })());
    checks.push((function() { return () => () => x; })()());
    var expected = [23, 31, 37, 41, 43, 11, 11, 59, 67, 11, 11];
    var loops = [];
    for (let x = 0; x < 3; x++) loops.push(() => x);
    for (const x of [5, 7]) loops.push(() => x);
    for (let x in {a: 1, b: 2}) loops.push(() => x);
    var named = function self(n = self) { return () => n === self; }();
    var recursive = (function() { function self(n) { return n ? self(n - 1) : 71; } return self; })();
    var method = {x() { return x; }};
    var klass = class {
        field = () => x;
        static value = x;
        static { let x = 73; this.read = () => x; }
    };
    var instance = new klass();
    var mapped = (function(a) { var arguments; return () => { arguments[0]++; return a; }; })(79);
    var independentArgs = (function(arguments) { return function() { return arguments[0]; }; })(999);
    var generator = (function*(x) { yield () => x; })(97).next().value;
    var tdz = (function() {
        try { return function(a = x) { let x = 1; return () => a; }(); }
        finally { let x = 101; (() => x)(); }
    })();
    // A sibling block must not hide a reference that resolves outside that block.
    var sibling = (function() { { let x = 103; (() => x)(); } return () => x; })();
    var defaultTdz = function() {
        try { (function(a = x, x) {})(); } catch (e) { return e instanceof ReferenceError; }
        return false;
    };
    var count = 79;
    return function runCaptureScopeChecks() {
        for (var i = 0; i < checks.length; i++) equal(checks[i](), expected[i]);
        for (var j = 0; j < loops.length; j++) equal(loops[j](), [0, 1, 2, 5, 7, 'a', 'b'][j]);
        equal(named(), true);
        equal(recursive(3), 71);
        equal(method.x(), 11);
        equal(instance.field(), 11);
        equal(klass.value, 11);
        equal(klass.read(), 73);
        equal(mapped(), ++count);
        equal(independentArgs(107), 107);
        equal(captureDynamic(), 83);
        equal(captureWith(), 89);
        equal(generator(), 97);
        equal(tdz(), 11);
        equal(sibling(), 11);
        equal(defaultTdz(), true);
        return 'capture scopes ok';
    };
})();
