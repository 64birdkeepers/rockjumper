// A transpiler's loose `for…of` helper in compiled code over arrays and every other iterable.
function forOfHelperCompiled() {
    "use strict";
    function helper(r) {
        var t = "undefined" != typeof Symbol && r[Symbol.iterator] || r["@@iterator"];
        if (t) return (t = t.call(r)).next.bind(t);
        throw new TypeError("not iterable");
    }
    function sum(r) {
        let n = 0;
        for (var it = helper(r), s; !(s = it()).done;) n += typeof s.value === "number" ? s.value : s.value.length;
        return n;
    }
    // Each step reads the array as it is now, one that grows and one that shrinks under it.
    function growing(a) {
        let n = 0;
        for (var it = helper(a), s; !(s = it()).done;) { n += s.value; if (a.length < 6) a.push(s.value + 1); }
        return n;
    }
    function shrinking(a) {
        let n = 0;
        for (var it = helper(a), s; !(s = it()).done;) { n += s.value; a.length = 2; }
        return n;
    }
    // A step after the end answers the end again, though the array has grown since.
    function after(a) {
        const it = helper(a);
        while (!it().done);
        a.push(9);
        const last = it();
        return last.done + ":" + last.value;
    }
    const arrays = [[1, 2, 3], [], [4], ["ab", "c"]];
    let total = 0;
    for (let i = 0; i < 20000; i++) {
        total += sum(arrays[i & 3]) + growing([1, 2]) + shrinking([1, 2, 3, 4]);
        if ((i & 255) == 0) total += sum(new Set([5, 6])) + sum(new Map([[1, 2]]).keys()) + sum("xyz");
    }
    const out = [total, after([1, 2])];
    // Everything else the two sites may be handed, after they have been compiled for arrays.
    const holey = [1, , 3];
    Array.prototype[1] = 100;
    out.push(sum(holey));
    delete Array.prototype[1];
    out.push(sum(new Int8Array([7, 8])), sum({ length: 2, 0: 1, 1: 2, [Symbol.iterator]: Array.prototype.values }));
    out.push(sum([1, 2].keys()), sum(new Set(["pq"])), sum("hello"));
    // A bound `next` with an argument of its own, and one whose iterator walks keys.
    const keys = [5, 6, 7].keys(), withArgument = keys.next.bind(keys, 1);
    out.push(withArgument().value + withArgument().value);
    const next = Object.getPrototypeOf([][Symbol.iterator]()).next;
    const replaced = function () { return { done: true, value: undefined }; };
    Object.getPrototypeOf([][Symbol.iterator]()).next = replaced;
    out.push(sum([1, 2, 3]));
    Object.getPrototypeOf([][Symbol.iterator]()).next = next;
    out.push(sum([1, 2, 3]));
    try { sum(5); } catch (e) { out.push(e.constructor.name); }
    const expected = "426185,true:undefined,104,15,3,1,2,5,1,0,6,TypeError";
    return out.join() === expected ? "for of helper ok" : out.join();
}
const forOfHelperResult = forOfHelperCompiled();
