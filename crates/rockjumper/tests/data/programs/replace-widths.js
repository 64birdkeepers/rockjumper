// `String.prototype.replace` with a regexp at every width, every `$` form, replacer functions,
// empty matches and flags.
const out = [];
const subjects = ["the quick brown fox", "aaa", "", "héllo wörld", "a€b€c", "x-y-z", "Ünïcödé 😀 text 😀"];
const cases = [
  [/o/g, "0"], [/o/, "0"], [/\s+/g, "_"], [/(\w)(\w)/g, "$2$1"], [/(?<first>\w)/g, "[$<first>]"],
  [/q/g, "$&$&"], [/b/g, "$`|$'"], [/$/g, "!"], [/(?:)/g, "-"], [/x/g, "$$"], [/o/g, "€"],
  [/€/g, "E"], [/ö/g, "oe"], [/😀/gu, ":)"], [/./gu, "."], [/a/y, "b"], [/a/gy, "b"], [/(z)?y/g, "[$1]"],
];
for (let r = 0; r < 200; r++) {
  const res = [];
  for (const s of subjects) {
    for (const [re, rep] of cases) { re.lastIndex = 0; res.push(s.replace(re, rep)); }
    res.push(s.replace(/o/g, (m, i) => m.toUpperCase() + i));
    res.push(s.replace(/(\w)/g, (m, g, i, whole) => (i % 2 ? g : "") + whole.length));
    res.push(s.replaceAll("o", "0"), s.replaceAll(/a/g, "€"), s.replace("o", "$&$&"));
  }
  if (r === 0 || r === 199) out.push(res.join(" | "));
}
const big = "ab".repeat(5000); out.push(big.replace(/b/g, "cd").length, big.replace(/b/g, "€").length);
print(out.join("\n"));
