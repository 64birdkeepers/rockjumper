// `String.prototype.replace` with a function, what it is handed and sees while running, and what
// its answers make.
const out = [];
function show(label, value) { out.push(label + ": " + JSON.stringify(value)); }
function calls(re, subject) {
  const seen = [];
  const answer = subject.replace(re, function () {
    seen.push([...arguments].map((a) => typeof a === "string" && a.length > 12 ? a.length : a));
    return "<" + arguments[0] + ">";
  });
  return [answer, seen];
}

show("global", calls(/\b\w+\b/g, "if(H(1q)!=\"L\") B.J"));
show("groups", calls(/(a)|(b)(c)?/g, "abcab"));
show("one", calls(/o(.)/, "foo bor"));
show("none", calls(/z/g, "abc"));
show("empty", calls(/x*/g, "axxb"));
show("empty unicode", calls(/(?:)/gu, "a\u{1F600}b"));
show("empty not unicode", calls(/(?:)/g, "a\u{1F600}b"));
show("two byte", calls(/é+/g, "caféé 中é"));
show("rope", calls(/b+/g, "a".repeat(20) + "bb" + "c".repeat(3) + "b"));

const sticky = /a/y;
sticky.lastIndex = 1;
show("sticky", [calls(sticky, "baab"), sticky.lastIndex]);
const stickyGlobal = /a/gy;
show("sticky global", [calls(stickyGlobal, "aaba"), stickyGlobal.lastIndex]);
const plain = /a/;
plain.lastIndex = 3;
show("non-global keeps lastIndex", [calls(plain, "aaa"), plain.lastIndex]);

// What the function sees while it runs, every search is over.
const watched = /(\d)/g;
watched.lastIndex = 7;
const during = [];
show("during", ["1a2b3".replace(watched, (m) => { during.push([watched.lastIndex, RegExp.lastMatch, RegExp.$1, RegExp.leftContext]); return m + m; }), during, watched.lastIndex]);

// The function changes the expression, the matches were all found before.
const changing = /x/g;
show("compile inside", "xaxbx".replace(changing, (m, at) => { changing.compile("a", "g"); changing.lastIndex = 4; return at; }));
const nested = /\w/g;
show("nested", "ab".replace(nested, (m) => m + "ab".replace(nested, (n) => n.toUpperCase())));

// What it answers is turned into a string.
show("answers", "a b c d e".replace(/\w/g, (m) => ({ a: 1, b: undefined, c: null, d: { toString() { return "D"; } }, e: 2.5 })[m]));
let thrown = /q/g;
try { "aqq".replace(thrown, (m, at) => { if (at === 2) throw new Error("at " + at); return "Q"; }); } catch (e) { show("thrown", [e.message, thrown.lastIndex]); }

// Named groups take the specified path, with a groups object.
show("named", "2024-10-04".replace(/(?<y>\d+)-(?<m>\d+)/, function () { return JSON.stringify(arguments[arguments.length - 1]); }));
// A bound function, and an expression whose exec the program replaced.
show("bound", "abc".replace(/b/g, function (m) { return this.x + m; }.bind({ x: "X" })));
const own = /c/g;
own.exec = function (s) { const r = RegExp.prototype.exec.call(this, s); if (r) r[0] = "own"; return r; };
show("own exec", "acbc".replace(own, (m, at) => m + at));

// A large one, as the packer makes it.
const words = [];
for (let i = 0; i < 3000; i++) words.push((i * 7919 % 1000).toString(36));
const d = {};
for (let i = 0; i < 1000; i++) d[i.toString(36)] = "w" + i;
const packed = words.join(" ");
let unpacked = "";
for (let round = 0; round < 20; round++) unpacked = packed.replace(/\b\w+\b/g, (e) => d[e]);
show("packed", [unpacked.length, unpacked.slice(0, 40), unpacked.slice(-40)]);

print(out.join("\n"));
