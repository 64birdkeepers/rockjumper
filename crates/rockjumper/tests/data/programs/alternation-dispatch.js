// An alternation of many branches, as a parser's keyword test, dispatched by its first letter.
var Keyword = /^(?:break|case|catch|continue|debugger|default|do|else|finally|for|function|if|in|instanceof|new|return|switch|this|throw|try|typeof|var|void|while|with)$/;
var words = ['break', 'do', 'if', 'in', 'var', 'with', 'while', 'typeof', 'this', 'throw', 'try',
             'brea', 'breaks', 'ifx', 'xif', '', 'IF', 'Var', 'instanceofx', 'instanc',
             'c', 'ca', 'cas', 'case', 'catc', 'catch', 'cont', 'continue', 'd', 'de', 'debugger',
             'default', 'e', 'else', 'f', 'finally', 'for', 'function', 'n', 'new', 'r', 'return',
             's', 'switch', 't', 'v', 'void', 'w', 'élse', '中', 'breaék'];
var out = '';
for (var round = 0; round < 500; round++) {
    out = '';
    for (var i = 0; i < words.length; i++) out += Keyword.test(words[i]) ? '1' : '0';
}

// Branches that share a first letter must still be tried in order, and the longest must win where
// the pattern is not anchored at its end.
var shared = /^(ca|case|cat|catch|c|cb)/;
var sharedOut = '';
for (var s = 0; s < 8; s++) {
    var subjects = ['ca', 'case', 'cat', 'catch', 'c', 'cb', 'cx', 'd'];
    for (var j = 0; j < subjects.length; j++) {
        var m = shared.exec(subjects[j]);
        sharedOut += m === null ? '-' : m[0];
        sharedOut += ',';
    }
}

// A branch with no first set of its own, one that can match nothing, claims every unit the
// branches before it do not, so the table must send those units to it and not refuse them.
var nullable = /^(?:aa|bb|cc|dd|ee|)$/;
var nullableOut = '';
for (var n = 0; n < 8; n++) {
    var probes = ['aa', 'bb', 'zz', '', 'a', 'ee'];
    for (var p = 0; p < probes.length; p++) nullableOut += nullable.test(probes[p]) ? '1' : '0';
}

// Above ASCII the table has no room, so the walk answers as it always did.
var wide = /^(?:äa|öb|üc|za|zb|中d)$/;
var wideOut = '';
for (var w = 0; w < 8; w++) {
    var wideProbes = ['äa', 'öb', 'üc', 'za', 'zb', '中d', 'äb', 'q'];
    for (var q = 0; q < wideProbes.length; q++) wideOut += wide.test(wideProbes[q]) ? '1' : '0';
}

// Case-insensitively, where a letter and its other case must both reach the branch.
var folded = /^(?:alpha|beta|gamma|delta|epsilon|zeta)$/i;
var foldedOut = '';
for (var f = 0; f < 8; f++) {
    var cased = ['alpha', 'ALPHA', 'Beta', 'gAmMa', 'DELTA', 'epsilon', 'ZETA', 'theta'];
    for (var c = 0; c < cased.length; c++) foldedOut += folded.test(cased[c]) ? '1' : '0';
}

// Inside a repetition, where the table is consulted once per turn.
var run = /^(?:ab|cd|ef|gh|ij|kl)+$/;
var runOut = '';
for (var r = 0; r < 8; r++) {
    var runs = ['abcdef', 'abab', 'klij', 'abx', '', 'gh'];
    for (var t = 0; t < runs.length; t++) runOut += run.test(runs[t]) ? '1' : '0';
}

// Not anchored, so the scan tries the table at every position, and captures must come out right.
var loose = /(alpha|beta|gamma|delta|epsilon|zeta)(\d+)/g;
var looseOut = '';
var subject = 'xx alpha12 yy zeta7 zz gamma999 qq beta_ delta0';
var found;
loose.lastIndex = 0;
while ((found = loose.exec(subject)) !== null) looseOut += found[1] + ':' + found[2] + ' ';

// A backreference in one branch, which the instruction program refuses, the whole pattern then
// takes the syntax-tree matcher and none of this applies to it.
var backref = /^(?:(a)\1|bb|cc|dd|ee)$/;
var backrefOut = '';
for (var b = 0; b < 8; b++) {
    var backProbes = ['aa', 'bb', 'ab', 'ee', 'a'];
    for (var z = 0; z < backProbes.length; z++) backrefOut += backref.test(backProbes[z]) ? '1' : '0';
}

print('alternation-dispatch ' + out);
print(sharedOut);
print(nullableOut + ' ' + wideOut + ' ' + foldedOut + ' ' + runOut + ' ' + backrefOut);
print(looseOut);
