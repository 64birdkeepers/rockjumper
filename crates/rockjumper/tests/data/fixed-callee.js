// A never written function declaration called after a hot loop in a body compiled at the loop,
// inlined from what the binding holds.
function Field(scale) {
  function weigh(a, c, x) { return (x * a + scale) / c / 1; }
  function run(n) {
    var sum = 0;
    for (var i = 0; i < n; i++) sum += (i % 7) * 1;
    sum = weigh(1, 4, sum);
    return sum;
  }
  this.run = run;
  for (var k = 0; k < 10; k++) this.first = weigh(0, 1, k);
}
var fixedCalleeResult = (function () {
  var one = new Field(1), out = [];
  for (var round = 0; round < 20; round++) {
    var a = one.run(20000 + round);
    if (round % 5 === 0) out.push(a);
  }
  var two = new Field(-0.5);
  for (var again = 0; again < 20; again++) {
    var b = two.run(20000 + again), c = one.run(100 + again);
    if (again % 5 === 0) out.push(b + ':' + c);
  }
  return out.join(',');
})();
