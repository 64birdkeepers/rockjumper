// Searches over wide subjects, a first set with and without high units, windows, a match at a
// chunk's edge and in the tail, case folding, and unicode mode's characters.
const out = [];
const base = "ab€cdé日本x7y8z" + "q".repeat(40) + "Ω-ab12-日本-AB" + "w€".repeat(30) + "tail7zz";
const patterns = [/ab/g, /[a-c]\d/g, /[xyz]\d?/g, /日本/g, /€w/g, /[^\x00-\x7f]/g, /ab/gi, /\d\d/g, /[€Ω]/g, /q{3}/g, /[a-z]{2}\d/g, /.€/gu, /[日本]/gu, /\w+/g];
for (let r = 0; r < 300; r++) {
  const res = [];
  for (const re of patterns) {
    for (const s of [base, base.slice(3), base.slice(17), "€" + "a".repeat(50) + "b7", "x".repeat(33) + "日"]) {
      re.lastIndex = 0;
      const found = [];
      let m;
      while ((m = re.exec(s)) !== null) { found.push(m.index + ":" + m[0]); if (m[0] === "") re.lastIndex++; }
      res.push(found.join(","));
      res.push(String(s.search(re)), String(re.test(s)));
    }
  }
  if (r === 0 || r === 299) out.push(res.join("|"));
}
print(out.join("\n"));
