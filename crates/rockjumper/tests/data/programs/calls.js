// `f.call(receiver, …)` recognised at the call site, as pre-class code calls everything.
function add(a, b) {
  return this.base + a + b;
}

var receiver = { base: 1 };
var sum = 0;
for (var i = 0; i < 3000000; i++) sum += add.call(receiver, i, 1);

// And through a bound function, which takes the other path.
var bound = add.bind({ base: 2 });
for (var i = 0; i < 500000; i++) sum += bound(i, 1);

print("calls " + sum);
