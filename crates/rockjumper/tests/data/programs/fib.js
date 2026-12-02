// Recursive Fibonacci, nothing but calls and comparisons, the cost of one function call.
function fib(n) {
  if (n < 2) return n;
  return fib(n - 1) + fib(n - 2);
}
var total = 0;
for (var i = 0; i < 5; i++) total += fib(27);
print("fib " + total);
