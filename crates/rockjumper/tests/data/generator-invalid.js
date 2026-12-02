// A generator whose compiled body is invalidated by a global write and a widened field, still made
// and resumed correctly.
var limit = 3;
var holder = { step: 1 };
var generatorInvalidResult = (function () {
    function check(got, want, what) {
        if (got !== want) throw Error(what + ': ' + got + ' !== ' + want);
    }
    function* count(from) {
        for (var n = 0; n < limit; n++) yield from + n * holder.step;
    }
    function* outer(from) {
        yield* count(from);
        yield -1;
    }
    function drain(iterator) {
        var seen = [];
        for (var step = iterator.next(); !step.done; step = iterator.next()) seen.push(step.value);
        return seen.join();
    }
    function expected(k) {
        var want = [];
        for (var n = 0; n < limit; n++) want.push(k + n * holder.step);
        return want;
    }
    function round(k) {
        check(drain(count(k)), expected(k).join(), 'count ' + k);
        check(drain(outer(k)), expected(k).concat([-1]).join(), 'outer ' + k);
    }
    for (var k = 0; k < 200; k++) round(k);
    // Written while nothing runs, the next call enters an invalid body.
    limit = 2;
    for (var k = 0; k < 50; k++) round(k);
    // Written between two resumes of one generator.
    var suspended = count(10);
    check(suspended.next().value, 10, 'first');
    limit = 4;
    check(suspended.next().value, 11, 'second, after the write');
    check(drain(suspended), '12,13', 'the rest');
    // A field widened under a suspended delegation.
    var delegating = outer(5);
    check(delegating.next().value, 5, 'delegated first');
    holder.step = 0.5;
    check(drain(delegating), '5.5,6,6.5,-1', 'delegated rest, widened');
    for (var k = 0; k < 50; k++) round(k);
    return 'generators ok';
})();
