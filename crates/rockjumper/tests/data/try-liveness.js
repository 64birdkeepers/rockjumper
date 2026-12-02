// What a `catch` reads kept alive through its `try`, whether the throw comes from compiled code, a
// deopt or after an `await`.
function sync(n) {
    let before = n * 3, inside = 0, unused = n + 1;
    try {
        inside = before + 1;
        if (n % 5 === 0) throw new Error("five");
        unused = inside * 2;
        inside += unused;
        if (n % 7 === 0) null.x;
        return inside;
    } catch (error) {
        return before * 1000 + inside + (error instanceof TypeError ? 7 : 5);
    }
}
function nested(n) {
    let a = n, b = 0, log = 0;
    for (let i = 0; i < 3; i++) {
        try {
            try {
                b = a + i;
                if ((n + i) % 4 === 0) throw i;
                a += 1;
            } catch (inner) {
                log += inner + b;
                if (inner === 2) throw inner * 10;
            } finally {
                log += 1;
                if (n % 6 === 0 && i === 1) break;
            }
        } catch (outer) {
            log += outer + a;
        }
    }
    return a * 10000 + b * 100 + log;
}
async function step(x) { if (x < 0) throw new RangeError("negative"); return x; }
async function wrapped(n) {
    const first = n * 2;
    let second = 0, third = 0, spare = n;
    try {
        second = await step(first + 1);
        spare = second * 3;
        third = await step(n % 9 === 0 ? -1 : spare);
        third += await step(third % 11 === 0 ? -1 : 1);
        return first + second + third;
    } catch (error) {
        await step(1);
        return -(first * 100 + second + (error instanceof RangeError ? 1 : 2));
    }
}

let tryLivenessResult = "pending";
(async () => {
    let s = 0, t = 0, w = 0;
    for (let i = 0; i < 2000; i++) {
        s += sync(i);
        t += nested(i);
        w += await wrapped(i);
    }
    tryLivenessResult = s + "," + t + "," + w;
})();
