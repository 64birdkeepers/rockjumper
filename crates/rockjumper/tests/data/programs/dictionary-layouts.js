// Objects used as dictionaries written by key, past a thousand names, frozen, with attributes
// changed, names deleted and copied.
function word(j) { return 'w' + j.toString(36); }
function build(n, from) {
    var d = {};
    for (var j = n - 1; j >= 0; j--) d[word(j)] = j + (from || 0);
    return d;
}
function sum(d, n) {
    var s = 0;
    for (var j = 0; j < n; j++) s += d[word(j)];
    return s;
}
function keysHash(d) {
    var h = 0, keys = Object.keys(d);
    for (var i = 0; i < keys.length; i++) h = (h * 31 + keys[i].length + keys[i].charCodeAt(1)) | 0;
    return keys.length + ':' + h;
}

var out = [];
for (var n of [600, 1020, 1021, 2000, 4096, 4097, 5000]) {
    var a = build(n), b = build(n, 1), c = build(n, 2);
    b[word(n + 1)] = -1;          // a branch past the tip
    c[word(n)] = -2;              // the tip, grown again
    out.push(n + ' ' + sum(a, n) + ' ' + sum(b, n) + ' ' + sum(c, n) + ' ' + b[word(n + 1)] + ' ' + c[word(n)] + ' ' +
        keysHash(a) + ' ' + keysHash(b) + ' ' + keysHash(c));
}

var frozen = build(1500);
Object.freeze(frozen);
frozen[word(3)] = 99;
out.push('frozen ' + Object.isFrozen(frozen) + ' ' + frozen[word(3)] + ' ' + sum(frozen, 1500));

var changed = build(2000);
for (var i = 0; i < 40; i++) Object.defineProperty(changed, word(i * 7), { enumerable: false });
for (var i = 0; i < 40; i++) delete changed[word(i * 11 + 1)];
changed[word(5)] = 'five';
out.push('changed ' + Object.keys(changed).length + ' ' + changed[word(5)] + ' ' + changed[word(7)] + ' ' + (word(12) in changed) + ' ' + keysHash(changed));

var copied = {};
for (var k in changed) copied[k] = changed[k];
out.push('copied ' + Object.keys(copied).length + ' ' + keysHash(copied));

// The same table over and over, read back each time through one site.
var total = 0;
for (var r = 0; r < 30; r++) {
    var d = build(1976);
    total += sum(d, 1976) + d[word(1975)];
}
out.push('rounds ' + total);
print(out.join('\n'));
