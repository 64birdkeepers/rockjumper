// The `BigInt` paths that avoid long division, cached divisors, powers of two, comparisons with
// numbers and squaring, against known answers.
var bigintPathsResult = (function () {
    var out = [];
    var s = 0x9e3779b97f4a7c15n;
    function next() { s = (s * 6364136223846793005n + 1442695040888963407n) & ((1n << 64n) - 1n); return s; }
    function big(limbs) { var v = 0n; for (var i = 0; i < limbs; i++) v = (v << 64n) | next(); return v; }
    var P1 = 2n ** 255n - 19n, P2 = 2n ** 256n - 2n ** 32n - 977n;
    var P3 = 0x1a0111ea397fe69a4b1ba7b6434bacd764774b84f38512bf6730d2a0f6b0f6241eabfffeb153ffffb9feffffffffaaabn;
    // Four hundred reductions by each divisor, taken on after a hundred, the rest by the cache,
    // dividends of one to seventeen limbs.
    var acc = 0n;
    var moduli = [P1, P2, P3, 2n ** 64n + 13n, (1n << 511n) - 187n];
    for (var d = 0; d < moduli.length; d++) {
        var P = moduli[d];
        for (var round = 0; round < 400; round++) {
            var a = big(1 + round % 17);
            if (round % 3 === 0) a = -a;
            acc = (acc * 31n + a % P) & ((1n << 256n) - 1n);
        }
    }
    out.push(acc.toString(16));
    var acc2 = 0n;
    for (var round = 0; round < 3000; round++) {
        var a = big(1 + round % 9);
        if (round % 2) a = -a;
        var m = 2n ** BigInt(round % 200);
        acc2 = (acc2 * 131n + (a % m) + (a / m) + (a % -m) + (a / -m)) & ((1n << 128n) - 1n);
    }
    out.push(acc2.toString(16));
    var acc3 = 0;
    var nums = [0, -0, 1, -1, 2 ** 53, -(2 ** 53), 2 ** 64, 1.5, -1.5, NaN, Infinity, -Infinity, 0.1];
    var bigs = [0n, 1n, -1n, 2n ** 53n, 2n ** 64n, -(2n ** 64n), 2n ** 53n + 1n];
    function cmp(x, y) {
        return (x < y) * 1 + (x > y) * 2 + (x <= y) * 4 + (x >= y) * 8 + (x == y) * 16 + (x != y) * 32 + (x === y) * 64 + (x !== y) * 128;
    }
    for (var rep = 0; rep < 200; rep++)
        for (var i = 0; i < bigs.length; i++)
            for (var j = 0; j < nums.length; j++) acc3 = (acc3 * 7 + cmp(bigs[i], nums[j]) + 3 * cmp(nums[j], bigs[i])) % 1000000007;
    out.push(acc3);
    var acc4 = 0n;
    for (var round = 0; round < 500; round++) {
        var a = big(1 + round % 12) * (round % 2 ? -1n : 1n);
        acc4 = (acc4 + a ** 2n + a ** 3n) & ((1n << 200n) - 1n);
    }
    out.push(acc4.toString(16));
    // `-x`, `++`, `--` and `~x`, and `+x`, which throws.
    var acc5 = 0n, threw = 0;
    var vals = [0n, 1n, -1n, 2n ** 64n, -(2n ** 64n), 2n ** 64n - 1n, -(2n ** 64n - 1n), 12345678901234567890123n, -98765432109876543210987n];
    for (var rep = 0; rep < 50; rep++) {
        for (var i = 0; i < vals.length; i++) {
            var v = vals[i], up = v, down = v;
            up++;
            down--;
            acc5 = (acc5 * 7n + -v + up + down + ~v) & ((1n << 128n) - 1n);
            try {
                +v;
            } catch (error) {
                threw += error instanceof TypeError;
            }
        }
    }
    out.push(acc5.toString(16), threw);
    var got = out.join(' ');
    var want = 'ae24ce524fee8a94000e764d383ebe41c0254a11fe9f6493eb5e5717a4d50d9a 9ad6755f5eda2bf88af9b45451f0c36a 301984490 63c21cd3463bd530ff5f816c337d851e9f00d7d2e525bdccd8 e06f67f312fa2ae6012fcc47917ad0f8 450';
    return got === want ? 'bigint ok' : 'bigint wrong: ' + got;
})();
