// Classes of astral characters sharing a lead surrogate tested as unit pairs, and table dispatch
// over many such branches.
var out = [];
var re = /[\u{1F0A1}-\u{1F0AE}]{2,}/u, re2 = /[\u{1F600}\u{1F602}\u{1F604}]+x/u, re3 = /a[\u{1F0A1}\u{1F0B1}]b/u;
var kinds = /(?:[\u{1f0a1}\u{1f0b1}\u{1f0d1}\u{1f0c1}]{2,4})|(?:[\u{1f0ae}\u{1f0be}\u{1f0de}\u{1f0ce}]{2,4})|(?:[\u{1f0ad}\u{1f0bd}\u{1f0dd}\u{1f0cd}]{2,4})|(?:[\u{1f0ab}\u{1f0bb}\u{1f0db}\u{1f0cb}]{2,4})|(?:[\u{1f0aa}\u{1f0ba}\u{1f0da}\u{1f0ca}]{2,4})|(?:[\u{1f0a9}\u{1f0b9}\u{1f0d9}\u{1f0c9}]{2,4})/u;
var subjects = ['\u{1F0A1}\u{1F0A2}', '\u{1F0A1}\uD83C', '\uD83C\u{1F0A1}\u{1F0AE}', '\u{1F0AF}\u{1F0A1}\u{1F0A2}', 'x\u{1F0A5}\u{1F0A6}\u{1F0A7}y', '\uDCA1\uDCA2', '🂡\uD83C', '\u{1F600}\u{1F602}x', '\u{1F601}x', 'a\u{1F0B1}b', 'a\u{1F0C1}b', 'a\uD83Cb', '\u{1F0AE}\u{1F0BE}\u{1F0A1}\u{1F0B1}\u{1F0D1}', '\u{1F0A9}\u{1F0AA}\u{1F0BA}x\u{1F0CA}'];
for (var round = 0; round < 50; round++) {
  out.length = 0;
  for (var s of subjects) {
    var m = s.match(re), m2 = s.match(re2), m3 = re3.exec(s), m4 = s.match(kinds);
    out.push((m ? m.index + ':' + m[0].length : '-') + '/' + (m2 ? m2.index + ':' + m2[0].length : '-') + '/' + (m3 ? m3.index : '-') + '/' + (m4 ? m4.index + ':' + m4[0].length : '-'));
  }
}
// Classes whose members span at most 64 code points, tested as one bit of a word, decoded (`é`,
// `ë`, `ð` to `ò` with a code point of the next block between), as a branch's guard, and as pairs.
var near = /(?:[\u00e9\u00eb\u00f0-\u00f2]x|[\u{1F0A1}-\u{1F0A3}\u{1F0B0}]y|z)+/u, extra = [];
var nearSubjects = ['\u00e9x\u00f1x', '\u00eax', '\u00ebx\u{1F0B0}yz', '\u{1F0AF}y\u{1F0A3}y', '\u00f3x\u00f2x', '\u{1F0B1}y\u00e9', 'q\u0100x\u00f0xz'];
for (var round = 0; round < 50; round++) {
  extra.length = 0;
  for (var s of nearSubjects) {
    var m5 = s.match(near);
    extra.push(m5 ? m5.index + ':' + m5[0].length : '-');
  }
}
var regexpPairsResult = out.join(' ') + ' | ' + extra.join(' ');
