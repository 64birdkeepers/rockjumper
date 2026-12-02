// `s.length` at a site that has only seen strings, read from each form a string can take.
function len(v) { return v.length; }

var flat = 'abcdefghijklmnopqrstuvwxyz';
var wrong = 0;
for (var turn = 0; turn < 200000; turn++) {
    if (len(flat) !== 26) wrong++;
}

// A rope, a view of one, the empty string, and one with code units past Latin-1, including a
// surrogate pair, which is two units and one code point.
var rope = flat + '0123456789';
var view = rope.substring(3, 20);
var wide = 'aé中😀b';
var joined = [flat, rope, view, '', wide].map(len).join(',');

// A rope read before and after it is flattened, the length may not change.
var deep = '';
for (var grow = 0; grow < 40; grow++) deep += 'xy';
var before = len(deep);
var forced = deep.charCodeAt(70);
var after = len(deep);

// And the same site on things that are not strings at all.
var others = [len([1, 2, 3]), len({ length: 9 }), len(len), len(new String('abcd'))].join(',');

// A site that sees both, which must not be baked at all.
function mixed(v) { return v.length; }
var both = 0;
for (var turn = 0; turn < 100000; turn++) both += mixed(turn % 2 === 0 ? flat : [1, 2]);

print('string-length ' + wrong + ' ' + joined + ' ' + before + ' ' + forced + ' ' + after + ' ' + others + ' ' + both);
