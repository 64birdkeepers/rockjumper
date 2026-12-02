// Patterns that can match only at the end of the subject, from every `lastIndex`, sticky or not,
// narrow and wide, and lookalikes.
const subjects = [
    'x'.repeat(40) + '%a', 'x'.repeat(40) + '%', '%ab', 'a%b%', '', '%', 'abc\n%z\nq', 'ab😀', '😀😀', 'x😀%', 'abcĀ%9',
];
const patterns = [/%\w?$/, /%\w?$/g, /%\w?$/y, /%\w?$/m, /.$/u, /.$/, /(?:ab|c)$/, /\d{1,3}$/, /\w*$/, /b(?=$)/, /(?:%$|q)/, /[😀]$/u, /😀$/u, /^%$/, /(%|z)$/gi];
const out = [];
for (let round = 0; round < 40; round++) {
    const row = [];
    for (const re of patterns) {
        for (const s of subjects) {
            for (const last of [0, 1, s.length - 2, s.length]) {
                re.lastIndex = Math.max(0, last);
                const found = re.exec(s);
                row.push(found ? found.index + ':' + found[0] + ':' + re.lastIndex : '-' + re.lastIndex);
            }
            row.push(s.replace(re, '#'), s.search(re), String(s.match(re)));
        }
    }
    out.push(row.join(','));
}
[new Set(out).size, out[0].length, out[0].split(',').slice(0, 30).join(',')].join(' ; ');
