// Bitwise operators on doubles and `undefined` in compiled code, cut to thirty-two bits in place
// rather than betting on an integer.
function schedule(words) {
    let h = 0;
    for (let b = 16; b < 64; b++) {
        const c = words[(b + 1) & 15], d = words[(b + 14) & 15];
        const s0 = (c >>> 7 ^ c >>> 18 ^ c >>> 3 ^ c << 25 ^ c << 14);
        const s1 = (d >>> 17 ^ d >>> 19 ^ d >>> 10 ^ d << 15 ^ d << 13);
        words[b & 15] = (s0 + s1 + words[b & 15] + words[(b + 9) & 15]) | 0;
        h = (h ^ words[b & 15]) | 0;
    }
    return h;
}
function mix(x, y) { return ((x & 0xffff) + (y & 0xffff)) ^ (x >> 16) ^ (y << 3) ^ (x | y); }
function safeAdd(x, y) {
    const lsw = (x & 0xffff) + (y & 0xffff);
    const msw = (x >> 16) + (y >> 16) + (lsw >> 16);
    return (msw << 16) | (lsw & 0xffff);
}
function not(x) { return ~x; }
// The harness's `Math.random`, an integer seed against constants past 2^31, which are doubles.
let seed = 49734321;
function jenkins() {
    seed = ((seed + 0x7ed55d16) + (seed << 12)) & 0xffffffff;
    seed = ((seed ^ 0xc761c23c) ^ (seed >>> 19)) & 0xffffffff;
    seed = ((seed + 0x165667b1) + (seed << 5)) & 0xffffffff;
    seed = ((seed + 0xd3a2646c) ^ (seed << 9)) & 0xffffffff;
    seed = ((seed + 0xfd7046c5) + (seed << 3)) & 0xffffffff;
    seed = ((seed ^ 0xb55a4f09) ^ (seed >>> 16)) & 0xffffffff;
    return (seed & 0xfffffff) / 0x10000000;
}

function check(condition, what) {
    if (!condition) throw new Error("bitwise truncate: " + what);
}

let bitwiseTruncateResult = "pending";
try {
    const typed = new Uint32Array(16), plain = new Array(16);
    let fromTyped = 0, fromPlain = 0;
    for (let round = 0; round < 400; round++) {
        for (let i = 0; i < 16; i++) {
            typed[i] = (round * 2654435761 + i * 40503) >>> 0;
            plain[i] = typed[i] | 0;
        }
        const a = schedule(typed), b = schedule(plain);
        check(a === b, "a typed and a plain schedule agree at round " + round + ": " + a + " " + b);
        fromTyped = (fromTyped + a) | 0;
        fromPlain = (fromPlain + b) | 0;
    }
    const values = [0, 1, -1, 7, 2147483647, 2147483648, 4294967295, 4294967296, -2147483649, 1.5, -1.5,
        -0, 1e21, -1e21, 2 ** 53 + 2, NaN, Infinity, -Infinity, undefined, null, true, false, "12", "x"];
    const answers = [];
    for (let round = 0; round < 300; round++) {
        for (const x of values) {
            for (const y of [3, 0x7fffffff, 2.5, 4294967295, undefined]) {
                answers.push(mix(x, y), safeAdd(x, y), not(x));
            }
        }
    }
    let digest = 0;
    for (const answer of answers) digest = (digest * 31 + answer) | 0;
    let random = 0;
    for (let i = 0; i < 20000; i++) random += jenkins();
    digest = (digest ^ seed ^ Math.floor(random)) | 0;
    check(answers.every(Number.isInteger), "every answer an integer");
    bitwiseTruncateResult = "bitwise " + fromTyped + " " + digest;
} catch (error) {
    bitwiseTruncateResult = String(error);
}
