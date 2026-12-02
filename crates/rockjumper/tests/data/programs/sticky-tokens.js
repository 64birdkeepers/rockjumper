// Sticky patterns tried in turn at one position, as tokenizers are written, nearly every attempt
// failing.
var Punctuator = /--|\+\+|=>|\.{3}|\??\.(?!\d)|(?:&&|\|\||\?\?|[+\-%&|^]|\*{1,2}|<{1,2}|>{1,3}|!=?|={1,2}|\/(?![\/*]))=?|[?~,:;[\](){}]/y;
var NumericLiteral = /(?:0[xX][\da-fA-F](?:_?[\da-fA-F])*|0[oO][0-7](?:_?[0-7])*|0[bB][01](?:_?[01])*)n?|0n|[1-9](?:_?\d)*n|(?:(?:0(?!\d)|0\d*[89]\d*|[1-9](?:_?\d)*)(?:\.(?:\d(?:_?\d)*)?)?|\.\d(?:_?\d)*)(?:[eE][+-]?\d(?:_?\d)*)?|0[0-7]+/y;
var Word = /[A-Za-z_$][A-Za-z0-9_$]*/y;
var Space = /[ \t]+/y;

var input = 'let x1 = 0xff + 3.5e2, y = [a, b] => a ** b; // done';
var tokens = [];
var at = 0;
while (at < input.length) {
    var one = null;
    var each = [Space, Word, NumericLiteral, Punctuator];
    for (var k = 0; k < each.length; k++) {
        each[k].lastIndex = at;
        var m = each[k].exec(input);
        if (m !== null && m[0].length > 0) { one = k + ':' + m[0]; at = each[k].lastIndex; break; }
    }
    if (one === null) { one = '?' + input[at]; at++; }
    tokens.push(one);
}

// The three positions the refusal has to get right, the end, past the end, and a pattern that can
// match empty where the filter would otherwise reject.
var empty = /\s*/y;
var anchoredEmpty = /^\s*/y;
var tail = /\s*$/y;
var edges = '';
function ask(re, subject, index) {
    re.lastIndex = index;
    var m = re.exec(subject);
    return (m === null ? '-' : m.index + ':' + JSON.stringify(m[0]) + ':' + re.lastIndex) + ' ';
}
for (var i = 0; i <= 4; i++) {
    edges += ask(empty, 'ab', i) + ask(anchoredEmpty, 'ab', i) + ask(tail, 'ab', i);
    edges += ask(Word, 'ab', i) + ask(Space, 'ab', i);
}
// An anchored sticky pattern past position 0 can never match, and one at 0 still can.
var anchored = /^abc/y;
edges += ask(anchored, 'abcabc', 0) + ask(anchored, 'abcabc', 1) + ask(anchored, 'abcabc', 3);
// With `m`, `^` holds after every line break, so the pattern is not anchored at all.
var perLine = /^abc/my;
edges += ask(perLine, 'x\nabc', 0) + ask(perLine, 'x\nabc', 2) + ask(perLine, 'x\nabc', 5);
// A pattern that needs more subject than is left.
var four = /[a-z]{4}/y;
edges += ask(four, 'abcde', 0) + ask(four, 'abcde', 1) + ask(four, 'abcde', 2) + ask(four, 'abcde', 5);
// Unicode mode, where a position can sit inside a surrogate pair.
var emoji = /\u{1F600}/uy;
var pair = '\u{1F600}x';
edges += ask(emoji, pair, 0) + ask(emoji, pair, 1) + ask(emoji, pair, 2);
// Case-insensitive, where a non-ASCII member may fold into ASCII.
var kelvin = /K/iy;
edges += ask(kelvin, 'kKK', 0) + ask(kelvin, 'kKK', 1) + ask(kelvin, 'kKK', 2);
// A wide subject, which compiles the scan a second time.
var wide = /[a-z]+/y;
edges += ask(wide, 'éabc', 0) + ask(wide, 'éabc', 1);

// The same tokenizer run hot, so the compiled call sites are warm when the answers are taken.
var hot = 0;
for (var round = 0; round < 3000; round++) {
    Word.lastIndex = 0;
    if (Word.exec('name') !== null) hot++;
    Punctuator.lastIndex = 0;
    if (Punctuator.exec('name') !== null) hot++;
    NumericLiteral.lastIndex = 2;
    if (NumericLiteral.exec('ab12') !== null) hot++;
}

print('sticky-tokens ' + tokens.join('|'));
print(edges);
print(hot);
