// `toString` and `valueOf` of a string are the string, of a wrapper, its string, of anything the
// site did not expect, whatever the built-in says, a `TypeError` for a receiver that is no string.
function text(s) { return s.toString(); }
function value(s) { return s.valueOf(); }
function groups(line) { const match = /^(\d+):(\d+)$/.exec(line); return parseInt(match[1].toString()) * 60 + parseInt(match[2].toString()); }
const seen = new Set();
for (let round = 0; round < 80; round++) {
    const line = (round % 24) + ':' + (round % 60);
    const out = [text('abc' + round % 3), value('x'.repeat(round % 4)), groups(line), text(line) === line, value(line) === line];
    // Past the warm-up, the same sites meet wrappers and a receiver that is no string at all.
    if (round >= 60) {
        const wrapped = new String('w' + round % 2);
        out.push(text(wrapped), typeof text(wrapped), value(wrapped) === wrapped, typeof value(wrapped));
        try { out.push(String.prototype.toString.call(round)); } catch (error) { out.push(error.constructor.name); }
        try { out.push(text.call(null, { toString: String.prototype.toString })); } catch (error) { out.push(error.constructor.name); }
    }
    seen.add(out.join('/'));
}
[seen.size, [...seen].slice(0, 2).join(' | '), [...seen].slice(-2).join(' | ')].join(' ; ');
