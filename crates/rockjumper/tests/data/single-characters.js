// One-unit strings compared with `==` and `===`, against literals, against each other, against
// one-unit strings made other ways, and past Latin-1, where no table keeps them.
function isSeparator(c) { return c == ' ' || c == '\n' || c == '\x0d'; }
function scan(s, other) {
    let n = 0;
    for (let i = 0; i < s.length; i++) {
        const c = s[i];
        if (isSeparator(c)) n += 1;
        if (s.charAt(i) === 'q') n += 10;
        if (c == other) n += 100;
        if (String.fromCharCode(s.charCodeAt(i)) === c) n += 1000;
        if (c != 'e' && c !== 'ā') n += 10000;
    }
    return n;
}
const text = 'the quick brown fox\njumps over the lazy dog\r';
const wide = 'aĀ āqĀ';
const made = [JSON.parse('"o"'), ('o' + 1).slice(0, 1), decodeURIComponent('%6F'), 'xo'.substring(1), 'o'.padEnd(1), 'Ā', 7, null];
const seen = new Set();
for (let round = 0; round < 60; round++) {
    seen.add(made.map(other => scan(text, other)).join('/') + ' ' + made.map(other => scan(wide, other)).join('/'));
}
[...seen].join(' | ');
