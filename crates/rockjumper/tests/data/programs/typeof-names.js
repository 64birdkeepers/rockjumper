// `typeof` against its eight answers every way a program writes it, compiled code comparing handles
// and the interpreter strings.
const values = [undefined, null, true, 0, 1.5, "s", Symbol("q"), 10n, {}, [], () => 1, class A {}, NaN, -0, ""];
const names = ["undefined", "object", "boolean", "number", "string", "symbol", "bigint", "function"];
function kind(v) {
  switch (typeof v) {
    case "undefined": return 0; case "object": return 1; case "boolean": return 2; case "number": return 3;
    case "string": return 4; case "symbol": return 5; case "bigint": return 6; case "function": return 7;
  }
  return -1;
}
let acc = 0;
for (let r = 0; r < 20000; r++) {
  for (let i = 0; i < values.length; i++) {
    const v = values[i];
    acc += kind(v);
    for (let n = 0; n < names.length; n++) {
      if (typeof v === names[n]) acc += n;
      if (names[n] === typeof v) acc += n;
      if (typeof v == names[n]) acc += 1;
      if (typeof v !== names[n]) acc += 2;
      if (!(typeof v != names[n])) acc += 3;
    }
    if (typeof v === "number") acc += 10;
    if ("function" === typeof v) acc += 20;
    if (typeof v !== "object") acc += 30;
    for (let j = 0; j < values.length; j++) { if (typeof v === typeof values[j]) acc += 1; if (typeof v != typeof values[j]) acc += 2; }
    const t = typeof v; acc += t.length; if (t) acc += 1; acc += (t + "!").length;
  }
}
print("typeof-names " + acc);
