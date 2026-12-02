// Higher-order loops and namespace helpers use ordinary data fields and arguments.
// Every selected target contributes to the checksum, including a changed callback.
var math = {
    bias: 13,
    mix: function(a, b) { return (a * 3 + b) & 65535; },
    step: function(value) { return (value * 7 + this.bias) & 1023; },
    combine: function(a, b) { return this.mix(a, b) + this.step(a); }
};
function fold(transform, count) {
    var total = 0;
    for (var i = 0; i < count; i++) total = transform(i & 65535, total) & 65535;
    return total;
}
function namespace(count) {
    var total = 0;
    for (var i = 0; i < count; i++) total = math.combine(i & 65535, total) & 65535;
    return total;
}
function other(a, b) { return (a * 5 + b) & 65535; }
var total = 0;
for (var round = 0; round < 12; round++) {
    total += fold(round & 1 ? other : math.mix, 131071 + round);
    total += namespace(131071 + round);
}
print('call-targets ' + total);
