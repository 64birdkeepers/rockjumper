// `String.fromCharCode` of one unit in compiled code, first Latin-1 units from the kept strings, then
// units past them at the same site, which the engine makes, compared and joined like any string.
function unit(c) { return String.fromCharCode(c); }
const seen = new Set();
for (let round = 0; round < 400; round++) {
    const out = [];
    for (const c of [65, 97, 32, 255]) out.push(unit(c));
    if (round > 100) for (const c of [0x100, 0x3b1, 0xe000, 0xd800, 0xffff, 0x10041, -1, 65.9, 1e10, 0]) out.push(unit(c).charCodeAt(0) + ':' + unit(c).length);
    seen.add(out.join('|'));
}
const checks = [unit(0x100) === 'Ā', unit(0x3b1) === 'α', unit(0x41) === 'A', unit(0xe000) + unit(0x3b1), unit(0x100).concat('x'), [unit(0x2603), unit(97)].join(''), unit(0x100) < unit(0x101), (unit(0xd83d) + unit(0xde00) === '\u{1F600}') + ':' + (unit(0xd83d) + unit(0xde00)).length];
const fromCharCodeUnitsResult = [...seen].length + ' ' + [...seen].pop() + ' ' + checks.join(',');
