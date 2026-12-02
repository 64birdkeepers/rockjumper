// Async functions that never await called from compiled code, every answer a promise settled in
// call order, whatever the body returned or threw.
async function twice(x) { return x * 2; }
async function fails(x) { if (x % 3 === 0) throw new Error("fails " + x); return x; }
async function thenable(x) { return { then(resolve) { resolve(x + 100); } }; }
async function forwards(x) { return twice(x); }
async function binding(a = (() => { throw new Error("binding"); })()) { return a; }
async function counts() { return arguments.length; }
async function sloppyThis() { return this === globalThis; }
async function strictThis() { "use strict"; return this; }
async function shifting(x) { return x.value + 1; }
async function rest(first, ...others) { return first + others.length; }

function check(condition, what) {
    if (!condition) throw new Error("async plain: " + what);
}

let asyncPlainResult = "pending";
async function main() {
    let sum = 0;
    const order = [];
    for (let i = 0; i < 3000; i++) {
        const made = twice(i);
        check(made instanceof Promise, "a promise");
        sum += await made;
        try { sum += await fails(i); } catch (error) { check(error.message === "fails " + i, "the error"); sum += 1; }
        sum += await thenable(i);
        sum += await forwards(i);
        try { await binding(); check(false, "a binding throw rejects"); } catch (error) { check(error.message === "binding", "binding error"); }
        sum += await binding(3);
        check(await counts() === 0 && await counts(1, 2, 3) === 3, "counts");
        check(await sloppyThis(), "sloppy this");
        check(await strictThis.call(7) === 7 && await strictThis() === undefined, "strict this");
        check(await rest(1, 2, 3, 4) === 4 && await rest(5) === 5, "rest");
        // A body that meets a new layout late, and leaves for the interpreter from inside.
        sum += await shifting(i < 2500 ? { value: i } : { other: 1, value: i });
        check(await twice.apply(null, [i]) === 2 * i, "apply");
        const all = await Promise.all([1, 2, 3].map(twice));
        check(all.join() === "2,4,6", "a built-in's callback");
        twice(i).then(() => order.push("a"));
        fails(3).catch(() => order.push("b"));
        twice(i).then(() => order.push("c"));
        await null;
        check(order.splice(0).join("") === "abc", "settled in order");
    }
    return sum;
}
main().then(sum => { asyncPlainResult = "async plain " + sum; }, error => { asyncPlainResult = String(error); });
