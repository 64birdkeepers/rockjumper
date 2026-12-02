// Scopes written whole right after they are made (`Lowering::stored_whole`), and young scope stores
// needing no barrier.
var scopeStoredWholeResult = (function () {
  function captured(a, b, c, d, e, f, g, h) {
    var x, y;
    const read = function () { return [a, b, c, d, e, f, g, h, x, y].join(","); };
    const before = read();
    x = a + h;
    y = { b: b };
    return before + "|" + read() + "|" + y.b;
  }
  function deadZone(a) {
    const read = function () { return y + a; };
    let caught = 0;
    try { read(); } catch (error) { caught = error instanceof ReferenceError ? 1 : 2; }
    let y = a * 2;
    return caught * 1000 + read();
  }
  function counter(start) {
    let n = start;
    return function () { return n++; };
  }
  function cases(i) {
    const next = counter(i);
    next();
    return [captured(i, "s", null, undefined, true, 1.5, { k: i }.k, i & 3), deadZone(i & 7), next()].join(";");
  }
  const reference = [];
  for (let i = 0; i < 16; i++) reference.push(cases(i));
  let same = true;
  for (let i = 0; i < 20000 && same; i++) same = cases(i & 15) === reference[i & 15];
  const late = cases(-1);
  return same && reference[3] === "3,s,,,true,1.5,3,3,,|3,s,,,true,1.5,3,3,6,[object Object]|s;1009;4" &&
    late === "-1,s,,,true,1.5,-1,3,,|-1,s,,,true,1.5,-1,3,2,[object Object]|s;1021;0"
    ? "scope stored whole ok"
    : "scope stored whole failed " + reference[3] + " / " + late;
})();
