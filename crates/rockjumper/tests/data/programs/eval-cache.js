// The eval cache (`crate::eval::EvalCached`) at one and two places, strict and sloppy, indirect,
// with functions and in a second realm.
(function () {
  const out = [];
  function bits(n) {
    let s = 0;
    for (let i = 0; i < n; i++) s += eval("i & 1");
    return s;
  }
  out.push(bits(3000));

  // One text, two places, where a `let x` is around it, its `var x` is a SyntaxError.
  const declares = "var x = 2; x * 10";
  function plain() { return eval(declares); }
  function fenced() {
    let x = 1;
    try { return eval(declares) + x; } catch (error) { return error.constructor.name; }
  }
  let seen = "";
  for (let i = 0; i < 400; i++) seen = (i & 1 ? plain() : fenced()) + "," + seen.slice(0, 40);
  out.push(seen);

  // One text, strict and sloppy, only the sloppy one leaves its `var` behind.
  const leaks = "var q = 3; typeof q";
  function sloppy() { const inner = eval(leaks); return inner + "/" + typeof q; }
  function strict() { "use strict"; const inner = eval(leaks); return inner + "/" + typeof q; }
  let both = "";
  for (let i = 0; i < 300; i++) both = sloppy() + " " + strict();
  out.push(both);

  // Indirect, a global `var` counted up, a `let` of its own each time, a function made again.
  const indirect = eval;
  const counter = "var counted = (typeof counted === 'number' ? counted : 0) + 1; counted";
  const own = "let mine = typeof counted; mine.length";
  const makes = "function made() { return typeof made; } made() + (typeof made)";
  let total = 0, mines = 0, made = "";
  function first() { return indirect(counter); }
  function second() { return (0, eval)(counter); }
  for (let i = 0; i < 500; i++) {
    total += i & 1 ? first() : second();
    mines += indirect(own);
    made = indirect(makes);
  }
  out.push(total, mines, made, typeof counted, typeof mine);

  // The same text in a second realm counts its own global, not this one's.
  if (typeof Realm !== "undefined") {
    const other = Realm.createAllowCrossRealmAccess();
    const elsewhere = Realm.global(other).eval;
    let theirs = 0;
    for (let i = 0; i < 200; i++) theirs = elsewhere(counter);
    out.push(theirs, indirect(counter), Realm.eval(other, "counted"));
    // And its literals are made under its own prototypes.
    const own = "Object.getPrototypeOf({ a: 1 }) === Object.prototype && Object.getPrototypeOf([1]) === Array.prototype && Object.getPrototypeOf(/x/) === RegExp.prototype && (() => 1).constructor === Function";
    let mine = 0, yours = 0;
    for (let i = 0; i < 200; i++) {
      if (i & 1 ? indirect(own) : elsewhere(own)) i & 1 ? mine++ : yours++;
    }
    out.push(mine, yours);
  }

  // A text built anew each time, equal but not the same string.
  let built = 0;
  for (let i = 0; i < 300; i++) built += eval("i" + " % 3");
  out.push(built);

  // A direct eval whose text defines and calls a function, at one place.
  function closes(k) { return eval("(function (y) { return y * k; })")(3); }
  let closed = 0;
  for (let i = 0; i < 300; i++) closed += closes(i);
  out.push(closed);
  print(out.join(" | "));
})();
