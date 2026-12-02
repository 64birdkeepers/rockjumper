// A loop of calls to small integer helpers, the shape inlining is for.
function mix(a, b) { return (a * 3 + b) & 0xffff; }
function step(x) { return (x * 7 + 13) & 1023; }

function run(n) {
  var total = 0, held = 1;
  for (var i = 0; i < n; i++) {
    total = mix(i & 0xffff, total);
    held = step(held);
  }
  return total + held;
}

var answer = 0;
for (var k = 0; k < 60; k++) answer = run(200000);
print("helpers " + answer);
