// A script's `const` namespace folded into compiled code, then a token type
// replaced, deleted and added.
const NS = {};
class Kind { constructor(label) { this.label = label; } }
NS.types = { name: new Kind("name"), num: new Kind("num"), string: new Kind("string"), dot: new Kind("dot") };
let answers = [];
{
  const tt = NS.types;
  function classify(kind) {
    switch (kind) {
      case tt.name: return 1;
      case tt.num: return 2;
      case tt.string: return 3;
      case tt.dot: return 4;
      default: return 0;
    }
  }
  function run(kinds) { let sum = 0; for (let i = 0; i < 400; i++) sum += classify(kinds[i % kinds.length]); return sum; }
  const all = [NS.types.name, NS.types.num, NS.types.string, NS.types.dot];
  answers.push(run(all));
  const old = NS.types.num;
  NS.types.num = new Kind("num2");
  answers.push(run(all), run([NS.types.num, old]));
  delete NS.types.string;
  answers.push(run(all));
  NS.types.extra = new Kind("extra");
  answers.push(run([NS.types.extra, NS.types.dot]));
}
answers.join(",");
