// A multiply by a constant that overflows thirty-two bits, handed back with its constant operand
// made again.
var checksum = 0;
function mix(value) { checksum = (checksum * 31 + value) % 1000000007; }
function mixTimes(value, k) { checksum = (checksum * k + value) % 1000000007; }
for (var i = 0; i < 20000; i++) { mix(i % 97); mixTimes(i & 7, 131); }
print(checksum);
