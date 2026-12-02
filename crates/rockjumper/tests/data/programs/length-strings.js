// Lengths of Latin-1, UTF-16, ropes and boxed strings, flatten between batches.
function widths(values, count) {
    var total = 0;
    for (var i = 0; i < count; i++) total += values[i & 7].length;
    return total;
}
var values = ['abc', '\uD800', '\u0100\u6C34\uD834\uDF06', new String('wrapped'),
              'abcdefghijklmnopqrstuvwxyz' + 17, new String('\uD834\uDF06'),
              'abcdefghijklmnopqrstuvwxyz' + '\u0100', ''];
var total = 0;
for (var round = 0; round < 12; round++) {
    var text = 'abcdefghijklmnopqrstuvwxyz' + round + '\uD834\uDF06';
    values[round & 7] = (round & 1) ? new String(text) : text;
    total += widths(values, 262144);
    values[round & 7].charCodeAt(0);
}
print('length-strings ' + total);
