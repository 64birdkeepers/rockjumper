// Two forwarding sites in one activation, as in staged constructor wrappers.
var receiver = {value: 3};
function add(a, b, c) { this.value = (this.value + a + b + c) & 65535; return this.value; }
function subtract(a, b, c) { this.value = (this.value + a - b + c) & 65535; return this.value; }
function forward() {
  return add.apply(receiver, arguments) + subtract.apply(receiver, arguments);
}
var total = 0;
for (var batch = 0; batch < 250; batch++) {
  for (var i = 0; i < 1024; i++) total += forward(i & 7, i & 3, i & 15);
}
print('argument-reuse ' + total + ':' + receiver.value);
