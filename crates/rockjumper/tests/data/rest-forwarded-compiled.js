// A rest parameter handed on in compiled code without an array, inlined, constructed, overflowing
// and with a replaced iterator.
function restForwardedCompiled() {
    "use strict";
    class Inst {
        constructor(args) { this._args = args; }
        visitArg(index, func, ...args) {
            const replacement = func(this._args[index], ...args);
            if (replacement) this._args[index] = replacement;
        }
    }
    class P { constructor(a, b, c) { this.s = a + (b | 0) * 10 + (c | 0) * 100; } }
    function make(list, cons, ...args) { return new cons(list.length, ...args); }
    function tail(i, f, ...args) { return f(...args, i); }
    function whole(...args) { return join(...args); }
    function join(...xs) { return xs.join(); }
    const inst = new Inst([1, 2]);
    let total = 0;
    const add = (a, r, w) => { total += a + r + (w | 0); };
    for (let i = 0; i < 20000; i++) {
        inst.visitArg(i & 1, add, 1, 8);
        inst.visitArg(0, add, 2);
        total += make([1, 2], P, i & 3).s + tail(i & 1, (...z) => z.length, 5, 6) + whole(1, 2).length;
    }
    const out = [total];
    const seen = [];
    const keep = (...z) => { seen.push(z.join("-")); };
    inst.visitArg(1, keep, 3, 4);
    inst.visitArg(1, keep, ...Array.from({ length: 16 }, (_, i) => i));
    out.push(seen.join("|"), make([1, 2, 3], P, 4, 5).s, tail(9, join, 7, 8), whole(1, "a"));
    const values = Array.prototype[Symbol.iterator];
    Array.prototype[Symbol.iterator] = function* () { yield 42; };
    seen.length = 0;
    inst.visitArg(0, keep, 7, 8);
    out.push(seen.join(), whole(5, 6), make([], P, 1, 2).s);
    Array.prototype[Symbol.iterator] = values;
    try { make([], 5, 1); } catch (e) { out.push(e.constructor.name); }
    const expected = "730000,2-3-4|2-0-1-2-3-4-5-6-7-8-9-10-11-12-13-14-15,543,7,8,9,1,a,1-42,42,420,TypeError";
    return out.join() === expected ? "rest forwarded ok" : out.join();
}
const restForwardedResult = restForwardedCompiled();
