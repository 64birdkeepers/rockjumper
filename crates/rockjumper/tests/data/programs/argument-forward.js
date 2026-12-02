// A wrapper forwards its own arguments to changing targets with an observable receiver.
var receiver = {value: 3};
function add(a, b, c) { this.value = (this.value + a + b + c) & 65535; return this.value; }
function subtract(a, b, c) { this.value = (this.value + a - b + c) & 65535; return this.value; }
var target = add;
function forward() { return target.apply(receiver, arguments); }
var total = 0;
for (var batch = 0; batch < 500; batch++) {
  target = batch & 1 ? add : subtract;
  for (var i = 0; i < 1024; i++) total += forward(i & 7, i & 3, i & 15);
}
print('argument-forward ' + total + ':' + receiver.value);
