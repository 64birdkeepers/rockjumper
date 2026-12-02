// Searches over subjects longer than compiled code's short span, which the code skips through by
// vector itself, and positions the unit after the first refuses before an attempt.
function regexpLong() {
  var filler = 'hello hfuz hf hhh habc h=f '.repeat(12);
  var subjects = [
    filler + 'hfucce = 1; tail',
    filler,
    filler.replace(/ /g, '—') + 'HFUCCE=x;',
    'x'.repeat(70) + '=' + 'y'.repeat(5),
    '=' + 'x'.repeat(100),
    'x'.repeat(200),
    '—'.repeat(80) + '=1',
    'ab'.repeat(60) + 'ax' + 'ab'.repeat(10) + 'a',
    '##OE## ##N##'.repeat(10) + '##oe##',
  ];
  var patterns = [/\bhfucce\s*=\s*([^;]*)/i, /=/, /=/g, /hf[a-z]c/g, /a[^b]/, /a[^b]/g, /##oe##/gi,
                  /(h)(f)u/, /h[=f]/g, /[<>=]x/];
  var sum = 0, text = '';
  for (var k = 0; k < 300; k++) {
    for (var p = 0; p < patterns.length; p++) {
      var re = patterns[p];
      for (var s = 0; s < subjects.length; s++) {
        re.lastIndex = k % 3;
        var m = re.exec(subjects[s]);
        var after = re.lastIndex;
        re.lastIndex = 0;
        var replaced = subjects[s].replace(re, '');
        sum += (m ? m.index * 3 + m[0].length + m.length : -1) + after + replaced.length;
        if (k === 299) text += (m ? m.index + ':' + m[0] + ':' + (m[1] === undefined ? '-' : m[1]) : '.') + ';';
      }
    }
  }
  return sum + ' ' + text;
}
var regexpLongResult = regexpLong();
