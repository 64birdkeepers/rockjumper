// Splits answered from the split cache (`builtins::split`), fresh arrays of the last pieces, legacy
// statics kept.
const out = [];
const t43 = "the quick brown fox jumps over the lazy dog";
const csv = "a,b,,c,d";
const statics = () => [RegExp.lastMatch, RegExp.leftContext.length, RegExp.rightContext.length, RegExp.$1, RegExp.$2, RegExp.input.length].join("~");

function twice(f) { const a = f(); const b = f(); return [a.join("|"), b.join("|"), a === b, a.length]; }
out.push(twice(() => t43.split(" ")).join(" / "));
out.push(twice(() => csv.split(",")).join(" / "));
out.push(twice(() => t43.split(/\s+/)).join(" / "), statics());
out.push(twice(() => "a1b22c333d".split(/(\d)(\d)?/)).join(" / "), statics());
out.push(twice(() => "abc".split(/(?:)/)).join(" / "), statics());
out.push(twice(() => "xyz".split(/q/)).join(" / "), statics());
out.push(twice(() => "".split(/(?:)/)).join(" / "), twice(() => "".split(/q/)).join(" / "));

// A kept array is never the program's, writes to one answer do not reach the next.
const first = t43.split(" ");
first[0] = "THE";
first.push("extra");
out.push(t43.split(" ").join("|"), first.length);
const firstRe = t43.split(/ /);
firstRe.length = 1;
out.push(t43.split(/ /).length);

// The statics after a kept split, with `RegExp.input` written in between and another expression's
// match in between.
"a1b2".split(/(\d)/);
RegExp.input = "written";
"a1b2".split(/(\d)/);
out.push(statics());
/(z+)/.exec("zzz!");
"a1b2".split(/(\d)/);
out.push(statics());

// A limit, a text that is not canonical, and the same text canonical.
out.push(t43.split(" ", 3).join("|"), t43.split(/ /, 2).join("|"));
const made = ["the quick ", "brown fox"].join("");
out.push(made.split(" ").join("|"), made.split(/o/).join("|"), statics());

// More texts than the cache holds, each split twice, in a loop the compiler takes.
function many(n) {
  let s = 0;
  for (let i = 0; i < n; i++) {
    const text = "w" + (i % 100) + " x y";
    s += text.split(" ").length + text.split(/x/).length + ("p" + (i % 7) + ",q").split(",")[0].length;
  }
  return s;
}
out.push(many(1000), many(1000));
const hundred = Array.from({ length: 150 }, (_, k) => "k" + k).join(";");
out.push(hundred.split(";").length, hundred.split(";")[149], hundred.split(/;/).length);

// Kept in a hot loop, then the realm changed under it.
function words(n) { let s = 0; for (let i = 0; i < n; i++) s += t43.split(/\s+/).length + t43.split(" ").length; return s; }
for (let r = 0; r < 20; r++) words(500);
out.push(words(10));
const exec0 = RegExp.prototype.exec;
let calls = 0;
RegExp.prototype.exec = function (s) { calls++; return exec0.call(this, s); };
out.push(words(2), calls > 0, t43.split(/o/).join("|"));
RegExp.prototype.exec = exec0;
out.push(words(10));
const split0 = RegExp.prototype[Symbol.split];
RegExp.prototype[Symbol.split] = function (s) { return ["replaced", s.length]; };
out.push(words(1), t43.split(/x/).join("|"));
RegExp.prototype[Symbol.split] = split0;
out.push(t43.split(/\s+/).length);
Object.defineProperty(RegExp, Symbol.species, { value: function (source, flags) { calls += 100; return new RegExp(source, flags); }, configurable: true });
calls = 0;
out.push(t43.split(/\s+/).length, calls >= 100);
delete RegExp[Symbol.species];
class Words extends RegExp { [Symbol.split](s) { return ["sub", s.length]; } }
out.push(t43.split(new Words("\\s+")).join("|"), t43.split(/\s+/).length);
String.prototype[Symbol.split] = function () { return "never"; };
out.push(t43.split(" ").length);
delete String.prototype[Symbol.split];
const sep = { [Symbol.split](s) { return ["object", s.length]; } };
out.push(t43.split(sep).join("|"), t43.split(" ").length);

print(out.join("\n"));
