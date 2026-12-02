// Greedy class runs long enough for the vector stretch (`vector_run`), stops at every edge, widths,
// minimums and give-backs.
var patterns = [/[^#?]*/, /([^#?]*)#/, /.*/, /[a-z]*/, /[a-z]+9/, /[^a]*b/, /x[^y]*y/g, /[\x00-\x7f]*/,
  /[^ā]*/, /[^\n]*$/m, /[a-z]*/u, /(?:[^#]{2,})#/, /[\s\S]*Z/, /[0-5]{3,}/, /[^#?]*[#?]/i];
var out = [];
for (var round = 0; round < 30; round++) {
  out.length = 0;
  for (var length of [15, 16, 17, 31, 33, 47, 70]) {
    for (var stop = 0; stop <= length; stop += 3) {
      var narrow = "", wide = "";
      for (var k = 0; k < length; k++) {
        var letter = String.fromCharCode(97 + (k * 5 + stop) % 26);
        narrow += k == stop ? "#" : letter;
        wide += k == stop ? "#" : (k == length - 1 ? "ā" : letter);
      }
      for (var subject of [narrow, wide, narrow + "y9Z\nab", "x" + wide + "y"]) {
        for (var re of patterns) {
          re.lastIndex = 0;
          var m = re.exec(subject);
          out.push(m ? m.index + ":" + m[0].length : "-");
        }
      }
    }
  }
}
var h = 0;
for (var s of out) for (var i = 0; i < s.length; i++) h = (h * 31 + s.charCodeAt(i)) | 0;
var regexpRunsResult = out.length + " " + h;
