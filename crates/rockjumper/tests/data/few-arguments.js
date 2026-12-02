// Parameters passed in full, in part, not at all and in excess, to bodies of one, three and twelve
// parameters from polymorphic sites.
function mark(v) { return v === undefined ? 'u' : v; }
function one(a) { return '' + mark(a); }
function three(a, b, c) { return mark(a) + '/' + mark(b) + '/' + mark(c); }
function counted(a, b, c) { return arguments.length + ':' + mark(a) + mark(b) + mark(c); }
function many(a, b, c, d, e, f, g, h, i, j, k, l) {
    return '' + mark(a) + mark(b) + mark(c) + mark(d) + mark(e) + mark(f) + mark(g) + mark(h) + mark(i) + mark(j) + mark(k) + mark(l);
}
function call0(f) { return f(); }
function call1(f, a) { return f(a); }
function call2(f, a, b) { return f(a, b); }
function call3(f, a, b, c) { return f(a, b, c); }
function call4(f, a, b, c, d) { return f(a, b, c, d); }
function call11(f) { return f(1, 2, 3, 4, 5, 6, 7, 8, 9, 0, 1); }
function call12(f) { return f(1, 2, 3, 4, 5, 6, 7, 8, 9, 0, 1, 2); }
const bodies = [one, three, counted, many];
const seen = bodies.map(() => new Set());
for (let round = 0; round < 60; round++) {
    bodies.forEach((f, at) => {
        seen[at].add([call0(f), call1(f, 1), call2(f, 1, 2), call3(f, 1, 2, 3), call4(f, 1, 2, 3, 4), call11(f), call12(f)].join(' '));
    });
}
seen.map(set => [...set].join(' | ')).join(' ; ');
