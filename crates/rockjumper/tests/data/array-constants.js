// Array literals with leading constants made in compiled code, every kind, holes, spreads that
// outgrow the room, each evaluation its own array.
function smis() { return [0, 1, 2, 3, 4, 5, 6, 7, 8, 9]; }
function doubles() { return [1.5, -0, NaN, 2, 1e300]; }
function mixed(i) { return ["a", 1.5, null, true, undefined, "b", i]; }
function holey() { return [1, , 3, , 5]; }
function holeyStrings() { return ["x", , "y"]; }
function descending() { return [9, 8, 7, 1000000, -5, 4096, 4097]; }
function tail(i, rest) { return [1, 2, 3, i, ...rest]; }
function big() {
    return [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23,
        24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46,
        47, 48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 69];
}
function one() { return [42]; }
function none() { return []; }

// Sites that meet only packed smis until the end, a literal whose run says a narrower kind than
// its constants make is read as that kind there.
function addFirstTwo(a) { return a[0] + a[1]; }
function secondIsThere(a) { return a[1] !== undefined; }

function check(condition, what) {
    if (!condition) throw new Error("array constants: " + what);
}

let arrayConstantsResult = "array constants ok";
try {
    const kept = [];
    for (let round = 0; round < 3000; round++) {
        const a = smis();
        check(a.length === 10 && a[0] === 0 && a[9] === 9 && a[5] === 5, "smis " + a);
        a[3] = "changed";
        a.push(10.5);
        check(smis()[3] === 3 && smis().length === 10, "each evaluation owns its run");

        const d = doubles();
        check(d.length === 5 && d[0] === 1.5 && Object.is(d[1], -0) && Number.isNaN(d[2]) && d[3] === 2 && d[4] === 1e300, "doubles " + d);
        d[0] = "s";
        check(doubles()[0] === 1.5, "doubles owned");

        const m = mixed(round);
        check(m.length === 7 && m[0] === "a" && m[1] === 1.5 && m[2] === null && m[3] === true && m[4] === undefined && m[5] === "b" && m[6] === round, "mixed " + m);

        const h = holey();
        check(h.length === 5 && !(1 in h) && !(3 in h) && h[1] === undefined && h[4] === 5 && 2 in h, "holey " + JSON.stringify(h));
        const hs = holeyStrings();
        check(hs.length === 3 && !(1 in hs) && hs[0] === "x" && hs[2] === "y", "holey strings");

        const down = descending();
        check(down.join() === "9,8,7,1000000,-5,4096,4097", "descending " + down);

        const t = tail(round, round % 2 ? [7, 8, 9, 10, 11, 12] : []);
        check(t.length === (round % 2 ? 10 : 4) && t[3] === round && t[2] === 3, "tail " + t);
        if (round % 2) check(t[9] === 12, "spread past the room");

        const b = big();
        check(b.length === 70 && b[69] === 69 && b[35] === 35, "big");
        check(one().length === 1 && one()[0] === 42, "one");
        check(none().length === 0, "none");

        const sorted = [3, 1, 2];
        sorted.sort();
        check(sorted.join() === "1,2,3", "a literal sorted");

        if (round % 50 === 0) kept.push(mixed(round), holeyStrings());
        // Garbage enough for collections between the literals and their reads.
        for (let k = 0; k < 20; k++) kept.length < 100000 && void { k, round, s: "x" + k };
    }
    let sum = 0, there = 0;
    for (let round = 0; round < 3000; round++) {
        sum += addFirstTwo(smis());
        there += secondIsThere(smis()) ? 1 : 0;
    }
    check(sum === 3000 && there === 3000, "the sites' own rounds");
    check(addFirstTwo(doubles()) === 1.5, "a double literal where smis were met");
    check(!secondIsThere(holey()), "a holey literal where packed ones were met");
    check(addFirstTwo(mixed(0)) === "a1.5", "a value literal where smis were met");
    for (let at = 0; at < kept.length; at += 2) {
        check(kept[at][0] === "a" && kept[at][5] === "b" && kept[at + 1][2] === "y", "kept strings");
    }
} catch (error) {
    arrayConstantsResult = String(error);
}
