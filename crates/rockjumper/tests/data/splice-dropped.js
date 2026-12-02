// `splice` as a statement and as an expression on plain and other arrays, species still asked.
function drop(a, i) { a.splice(i, 1, 28, i >> 8, i & 255); return a.length; }
function keep(a, i) { return a.splice(i, 1, 28, i >> 8, i & 255); }
function all(a) { a.splice(0, a.length); return a.length; }
function grown(a) { for (var i = 0; i < a.length; i++) { a.splice(i, 1, 28, a[i] >> 8, a[i] & 255); i += 2; } return a; }
const seen = new Set();
for (let round = 0; round < 60; round++) {
    const a = [1, 2, 3, 4, 5], b = [1, 2, 3, 4, 5], c = [1.5, 'x', {}], d = [7, 8, 9];
    class Mine extends Array {}
    const m = Mine.from([1, 2, 3]);
    let made = 0;
    const s = [1, 2, 3];
    s.constructor = { [Symbol.species]: function (n) { made++; return new Array(n); } };
    seen.add([
        drop(a, 1), a.join(), keep(b, 1).join(), b.join(), drop(c, 0), c.length, all(d), d.length,
        drop(m, 0), m.length, m instanceof Mine, drop(s, 0), made, grown([300, 2, 70000]).join(),
    ].join('/'));
}
[...seen].join(' | ');
