// The scan's filter refusing positions whose first four code units cannot begin a match.
var dna = '';
var letters = 'acgt';
var seed = 12345;
for (var i = 0; i < 60000; i++) { seed = (seed * 1103515245 + 12345) & 0x7fffffff; dna += letters[seed & 3]; }
// Plant matches the filter must not skip past, at known places.
dna = 'agggtaaa' + dna.slice(0, 20000) + 'tttaccct' + dna.slice(20000, 40000) + 'AGGGTAAA' + dna.slice(40000);

var patterns = [
    /agggtaaa|tttaccct/gi, /[cgt]gggtaaa|tttaccc[acg]/gi, /a[act]ggtaaa|tttacc[agt]t/gi,
    /ag[act]gtaaa|tttac[agt]ct/gi, /agggt[cgt]aa|tt[acg]accct/gi,
];
var found = '';
for (var p = 0; p < patterns.length; p++) {
    var re = patterns[p];
    re.lastIndex = 0;
    var m;
    var count = 0;
    while ((m = re.exec(dna)) !== null) { found += m.index + ':' + m[0] + ' '; if (++count > 20) break; }
    found += '| ';
}

// The edges the window has to get right, a match at the very end, one that runs off it, a subject
// shorter than the window, and a pattern whose own shortest match is shorter than the window.
function ask(re, subject) {
    re.lastIndex = 0;
    var m = re.exec(subject);
    return (m === null ? '-' : m.index + ':' + m[0]) + ' ';
}
var edges = '';
edges += ask(/abcd/, 'xxabcd') + ask(/abcd/, 'xxabc') + ask(/abcd/, 'abcd') + ask(/abcd/, '');
edges += ask(/ab/, 'xab') + ask(/a/, 'xa') + ask(/a?b/, 'zzb') + ask(/a*/, 'zzz');
edges += ask(/[ab][cd][ef][gh]/, 'zzacfh') + ask(/[ab][cd][ef][gh]/, 'zzacfz');
// A pattern whose second unit could be anything, so only the first filters.
edges += ask(/a.cd/, 'xxaZcd') + ask(/a.cd/, 'xxaZce');
// One where the length is not fixed, so the analysis must stop where it stops.
edges += ask(/ab+cd/, 'xxabbbcd') + ask(/a(?:bb|b)cd/, 'xxabcd');
// Above ASCII on either side, and a wide subject.
edges += ask(/\u00e9bcd/, 'xx\u00e9bcd') + ask(/ab\u00e9d/, 'xxab\u00e9d') + ask(/abcd/, '\u00e9xabcd');
// Under `i`, where the sets are folded.
edges += ask(/aBcD/i, 'xxAbCd') + ask(/aBcD/i, 'xxAbCe');
// Under `u`, where the scan steps by whole characters and the window must not be used across an
// astral unit.
edges += ask(/abcd/u, 'x\ud83d\ude00abcd') + ask(/\u{1F600}bcd/u, 'xx\u{1F600}bcd');
edges += ask(/[\u{1F600}-\u{1F64F}]bcd/u, 'xx\u{1F603}bcd');
edges += ask(/[\u{1F600}-\u{1F64F}]{2}cd/u, 'xx\u{1F603}\u{1F604}cd');
edges += ask(/\u{1F600}\u{1F601}\u{1F602}/u, 'zz\u{1F600}\u{1F601}\u{1F602}');
edges += ask(/ab\u{1F600}cd/u, 'zzab\u{1F600}cd');
// Multiline and anchored, which switch the filter off in different ways.
edges += ask(/^abcd/m, 'zz\nabcd') + ask(/^abcd/, 'zzabcd') + ask(/abcd$/, 'zzabcd');
// A nullable prefix, which is why the analysis carries an interval of positions rather than one.
edges += ask(/(^|[^\\])"\/x\(/, 'aa"/x(') + ask(/(^|[^\\])"\/x\(/, '\\"/x(');

print('scan-window ' + found);
print(edges);
