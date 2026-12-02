// A stateful object exposes a small method chain. Leaf calls stay observable
// through their field updates and reads, including a second receiver.
function Meter(value) { this.value = value; }
Meter.prototype.add = function(value) { this.value = (this.value + value) & 65535; return this.read(); };
Meter.prototype.read = function() { return this.value; };
Meter.prototype.step = function(value) { return this.add(value) + this.read(); };
function batch(object, offset) {
    var sum = 0;
    for (var i = 0; i < 1024; i++) sum += object.step((i + offset) & 15);
    return sum;
}
var first = new Meter(3), second = new Meter(8), total = 0;
for (var round = 0; round < 400; round++) total += batch(round & 1 ? first : second, round);
print('method-chain ' + total + ':' + first.value + ':' + second.value);
