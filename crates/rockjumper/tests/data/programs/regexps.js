// Regular expressions as programs use them, scanning, pulling apart and joining, what a search
// costs.
function build(n) {
  var out = [];
  for (var i = 0; i < n; i++) {
    out.push("2024-01-" + (10 + (i % 20)) + " INFO  user" + (i % 97) + " GET /page/" + i +
             " 200 " + (i * 7 % 5000) + "ms <tag id='" + i + "' class=\"a b\"/> the quick brown fox");
  }
  return out.join("\n");
}

var text = build(4000);
var checksum = 0;

function mix(value) { checksum = (checksum * 31 + value) % 1000000007; }

// A scan that never matches, the whole subject, every position, and none of them can start one.
var missing = /^\{nothing\}/;
for (var i = 0; i < 400; i++) { mix(missing.test(text) ? 1 : 0); }

// Anchored, and matching.
var anchored = /^2024-\d\d-\d+ (\w+)/;
for (var i = 0; i < 400; i++) { var m = anchored.exec(text); mix(m === null ? 0 : m[1].length); }

// A global scan for numbers, which is a class and a repeat.
var numbers = /\d+ms/g;
for (var i = 0; i < 6; i++) { numbers.lastIndex = 0; var m; while ((m = numbers.exec(text)) !== null) mix(m[0].length); }

// Alternation of literals, which a first-character set can skip most of.
var words = /(quick|brown|lazy|jumps)/g;
for (var i = 0; i < 6; i++) { words.lastIndex = 0; var m; while ((m = words.exec(text)) !== null) mix(m.index & 255); }

// Groups, which is what a parser wants out.
var tag = /<(\w+)\s+id='(\d+)'\s+class="([^"]*)"\/>/g;
for (var i = 0; i < 6; i++) { tag.lastIndex = 0; var m; while ((m = tag.exec(text)) !== null) mix(m[2].length + m[3].length); }

// Replace and split, which are searches with the answers put back together.
for (var i = 0; i < 4; i++) { mix(text.replace(/user(\d+)/g, "u<$1>").length % 100000); }
for (var i = 0; i < 4; i++) { mix(text.split(/\s+/).length); }
for (var i = 0; i < 3; i++) { mix(text.match(/\/page\/\d+/g).length); }

// A little backtracking, bounded, the shape that makes a matcher work for its answer.
var nested = /^(?:a+)+b$/;
for (var i = 0; i < 20000; i++) { mix(nested.test("aaaaaaaaaaaaaaaaaaaab") ? 1 : 0); }

// Case folding and unicode, which are the paths the first-character set has to give up on.
var folded = /(?:INFO|WARN|ERROR)/gi;
for (var i = 0; i < 4; i++) { folded.lastIndex = 0; var m; while ((m = folded.exec(text)) !== null) mix(m[0].length); }
var emoji = /\u{1F600}|fox/gu;
for (var i = 0; i < 3; i++) { emoji.lastIndex = 0; var m; while ((m = emoji.exec(text)) !== null) mix(m.index & 127); }

print("regexps " + checksum);
