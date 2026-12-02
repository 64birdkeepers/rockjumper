// Natives marked as leaves, called from compiled code without the usual boundary, their answers,
// throws and effects intact.
const log = [];

// `Array.isArray` and the `Number` predicates, over every shape of value they must tell apart.
function predicates(turns) {
    const rows = [[1, 2], new Int32Array(2), { length: 2 }, "ab", null, undefined, 4.5, NaN, Infinity,
                  9007199254740993, -0, 2 ** 53 - 1];
    let total = 0;
    for (let i = 0; i < turns; i++) {
        const held = rows[i % rows.length];
        total += Array.isArray(held) ? 1 : 0;
        total += Number.isInteger(held) ? 2 : 0;
        total += Number.isSafeInteger(held) ? 4 : 0;
        total += Number.isFinite(held) ? 8 : 0;
        total += Number.isNaN(held) ? 16 : 0;
    }
    return total;
}
log.push(predicates(300000));

// A leaf with a live allocation around it, the collector must find everything the loop is holding,
// and the leaf must not have left a stale pointer behind for the allocation after it.
function amongAllocation(turns) {
    let kept = [];
    let total = 0;
    for (let i = 0; i < turns; i++) {
        const made = { at: i, row: [i, i + 1] };
        total += Array.isArray(made.row) ? 1 : 0;
        if ((i & 1023) === 0) { kept.push(made); if (kept.length > 8) kept = kept.slice(-4); }
        total += Number.isInteger(made.at) ? 1 : 0;
    }
    return total + kept.length;
}
log.push(amongAllocation(300000));

// The `Date` readers, local and UTC, on an instant and on an invalid one.
function dates(turns) {
    const when = new Date(Date.UTC(2021, 6, 14, 3, 4, 5, 678));
    const bad = new Date(NaN);
    let total = 0;
    for (let i = 0; i < turns; i++) {
        total += when.getUTCFullYear() + when.getUTCMonth() + when.getUTCDate() + when.getUTCDay();
        total += when.getUTCHours() + when.getUTCMinutes() + when.getUTCSeconds() + when.getUTCMilliseconds();
        total += when.getTime() / 1e9;
        total += Number.isNaN(bad.getUTCFullYear()) ? 1 : 0;
        total += Number.isNaN(bad.getTime()) ? 1 : 0;
    }
    return Math.round(total);
}
log.push(dates(200000));

// A leaf handed the wrong receiver throws an error made while it runs, the one allocation its
// contract allows.
function throwsAndCarriesOn(turns) {
    const reader = Date.prototype.getUTCFullYear;
    let thrown = 0;
    let after = 0;
    for (let i = 0; i < turns; i++) {
        try { reader.call({ not: "a date" }); } catch (e) { thrown += e instanceof TypeError ? 1 : 0; }
        const made = [i, i + 1, i + 2];
        after += Array.isArray(made) ? made.length : 0;
    }
    return thrown * 10 + after;
}
log.push(throwsAndCarriesOn(50000));

// The same natives reached by every shape of call a program writes, named, aliased, through
// `call`, through `apply`, and as a callback.
function everyWay(turns) {
    const isArray = Array.isArray;
    const isInteger = Number.isInteger;
    const rows = [[1], 2, [3, 4], "five"];
    let total = 0;
    for (let i = 0; i < turns; i++) {
        const held = rows[i & 3];
        total += Array.isArray(held) ? 1 : 0;
        total += isArray(held) ? 1 : 0;
        total += isArray.call(null, held) ? 1 : 0;
        total += isArray.apply(null, [held]) ? 1 : 0;
        total += [held].filter(isArray).length;
        total += isInteger(held) ? 1 : 0;
    }
    return total;
}
log.push(everyWay(200000));

// Replacing a leaf, the compiled site bet on the function it saw, and a different one must be
// called instead of the leaf's fast path.
function replaced(turns) {
    let total = 0;
    for (let i = 0; i < turns; i++) total += Number.isInteger(i) ? 1 : 0;
    const held = Number.isInteger;
    Number.isInteger = function (x) { return x === 7; };
    for (let i = 0; i < turns; i++) total += Number.isInteger(i) ? 1000 : 0;
    Number.isInteger = held;
    for (let i = 0; i < turns; i++) total += Number.isInteger(i) ? 1 : 0;
    return total;
}
log.push(replaced(100000));

print("leaf-natives " + log.join(","));
