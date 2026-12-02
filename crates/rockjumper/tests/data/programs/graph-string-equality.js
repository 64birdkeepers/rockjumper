// Strict equality of strings from compiled code, typeof against constants and against itself,
// built strings equal to constants, ropes, different lengths, and strings against other kinds.
(function () {
  const values = [1, "s", {}, null, undefined, true, () => 1, 2.5, BigInt(10), Symbol.iterator];
  const built = ["num" + "ber", "obj" + "ect", "x".repeat(3), "a" + "b", String(12)];
  let hits = 0;
  for (let i = 0; i < 200000; i++) {
    const a = values[i % values.length], b = values[(i * 3) % values.length];
    if (typeof a === typeof b) hits++;
    switch (typeof a) { case "object": hits += 2; break; case "function": hits += 3; break; case "number": hits += 5; break; default: hits += 7; }
    const s = built[i % built.length];
    if (s === "number") hits += 11;
    if (s === typeof 1) hits += 13;
    if (s === "xxx") hits += 17;
    if (s === a) hits += 19;
    if (s !== "ab") hits += 1;
    if (typeof a == "bigint") hits += 23;
    const t = "1" + (i % 3);
    if (t === "12") hits += 29;
    if (typeof a === "bigint" && a === values[8] && b !== values[8]) hits += 31;
  }
  print("streq", hits);
})();
