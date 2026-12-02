// Update persistent filter states, measure their energy, then apply attenuation.
function filter(states, count) {
    var energy = 0;
    for (var i = 0; i < count; i++) {
        var at = i & 4095;
        states[at] = states[at] * 0.75 + (i & 31) * 0.125;
        energy += states[at] * states[at];
        states[at] -= states[at] * 0.0625;
        energy += states[at];
    }
    return energy;
}
var states = new Float64Array(4096);
for (var i = 0; i < states.length; i++) states[i] = i * 0.125;
var energy = filter(states, 2000000);
print('element-flow ' + energy.toFixed(6) + ' ' + states[17].toFixed(6));
