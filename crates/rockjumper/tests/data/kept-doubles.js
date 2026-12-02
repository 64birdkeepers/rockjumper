// Doubles kept across calls in float registers a body saves and restores, two at a time and one
// alone, reached through polymorphic sites.
function half(x) { return x * 0.5; }
function third(x) { return x / 3; }
function twice(x) { return x * 2; }
const steps = [half, third, twice];
function two(a, b, k) {
    const f = steps[k % 3];
    const x = a * 1.25, y = b * 0.75;
    const s = f(a) + f(b);
    return s + x * 3 - y * 7;
}
function three(a, b, c, k) {
    const f = steps[k % 3];
    const x = a * 1.25, y = b * 0.75, z = c * 2.5;
    const s = f(a) + f(b) + f(c);
    return s + x * 3 - y * 7 + z * 11;
}
function five(a, b, c, d, e, k) {
    const f = steps[k % 3];
    const x = a * 1.25, y = b * 0.75, z = c * 2.5, w = d * 0.125, v = e * 9.5;
    const s = f(a) + f(b) + f(c) + f(d) + f(e);
    return s + x * 3 - y * 7 + z * 11 - w * 13 + v * 17;
}
const mids = [two, three, five];
function outer(p, q, r, t, u, k) {
    const m = mids[k % 3];
    const p2 = p * 2.5, q2 = q * 3.5, r2 = r * 4.5, t2 = t * 5.5, u2 = u * 6.5;
    const v = m === two ? m(p + 0.5, q + 0.25, k) : m === three ? m(p + 0.5, q + 0.25, r + 0.125, k) : m(p + 0.5, q + 0.25, r + 0.125, t + 0.0625, u + 0.03125, k);
    return v + p2 * 2 - q2 * 3 + r2 * 5 - t2 * 7 + u2 * 11;
}
let sum = 0;
for (let k = 0; k < 600; k++) sum += outer(k + 0.1, k * 0.7 + 0.2, 3.3 - k, k / 7, 1 / (k + 1), k);
sum.toFixed(6);
