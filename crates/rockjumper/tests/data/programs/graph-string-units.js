// Code units read where the string holds them, narrow, wide, ropes laid out on first read, views
// and indexes past either end.
function scan(s) {
  var h = 0;
  for (var i = 0; i <= s.length; i++) { var c = s.charCodeAt(i); h = (h * 31 + (c === c ? c : 7)) | 0; }
  var o = s.charCodeAt(-1); return h + (o === o ? 1 : 2) + s.charCodeAt(1.5 | 0);
}
var latin = "the quick brown fox jumps over the lazy dog 0123456789";
var wide = "grüße aus köln — ünïcödé ☃ " + "\u{1F600}";
var t = 0;
for (var r = 0; r < 4000; r++) {
  var rope = latin + r + wide;             // a rope, flattened by the first read
  t = (t + scan(latin) + scan(wide) + scan(rope) + scan(rope.slice(3, 20)) + scan(wide.slice(2))) | 0;
}
print(t);
