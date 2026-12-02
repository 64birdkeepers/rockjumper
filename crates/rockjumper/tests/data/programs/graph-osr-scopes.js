// Loops entered from the interpreter inside scopes the body opened.
(function () {
  var captured = 0;
  function bump() { captured++; }
  var sum = 0;
  for (var i = 0; i < 200000; i++) { sum += i & 7; if ((i & 1023) === 0) bump(); }
  print("one", sum, captured);
})();
(function () {
  let total = 0;
  const fns = [];
  {
    let inner = 3;
    const get = () => inner;
    for (let i = 0; i < 300000; i++) {
      total += get() + (i & 3);
      if (i % 100000 === 0) fns.push(() => i);
      inner = (inner + 1) & 15;
    }
  }
  print("two", total, fns.map(f => f()).join(","));
})();
(function () {
  var out = 0;
  var f = function () { return out; };
  for (var k = 0; k < 3; k++) {
    let block = k * 10;
    const g = () => block;
    for (var j = 0; j < 100000; j++) {
      out += g() + (j & 1);
      if (j === 50000) block++;
    }
  }
  print("three", out, f());
})();
(function () {
  var acc = [];
  var s = 0;
  try {
    for (var i = 0; i < 200000; i++) {
      s += i % 13;
      if (i === 199999) throw new Error("done " + s);
    }
  } catch (e) {
    acc.push(e.message);
  }
  print("four", acc.join(), (() => s)());
})();
