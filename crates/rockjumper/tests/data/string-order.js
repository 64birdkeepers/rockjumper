// Strings ordered in compiled code, <, <=, >, >= of flat, joined and wide strings, and a site that
// meets a number after it was compiled for strings only.
function order(a, b) { return (a < b ? 1 : 0) + (a <= b ? 2 : 0) + (a > b ? 4 : 0) + (a >= b ? 8 : 0); }
var words = ["apple", "apples", "banana", "", "été", "日本", "Zebra", "zebra", "a\u0000b", "a"];
var joined = [];
for (var i = 0; i < words.length; i++) joined.push(words[i] + "-" + "x".repeat(i * 7));
var sum = 0;
for (var round = 0; round < 3000; round++) {
  for (var i = 0; i < words.length; i++) {
    var j = (i * 7 + round) % words.length;
    sum = (sum * 31 + order(words[i], words[j]) + order(joined[i], joined[j]) * 16) | 0;
  }
}
// After the bet, numbers and a mix, which the body leaves for.
sum = (sum * 31 + order(3, 20) + order("3", 20) * 16 + order("b", "a") * 256 + order(undefined, "a") * 4096) | 0;
for (var round = 0; round < 3000; round++) sum = (sum * 31 + order(round, 1500) + order("k" + round, "k1500")) | 0;
var stringOrderResult = String(sum);
