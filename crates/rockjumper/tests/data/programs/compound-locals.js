// Interacting integer state and a widening accumulator, updated with compound assignments.
function mix(count) {
    var x = 1, y = 3, sum = 0;
    for (var i = 0; i < count; i++) {
        x += y;
        x &= 65535;
        y -= x;
        y &= 65535;
        sum += x + y;
    }
    return x + ':' + y + ':' + sum;
}
print('compound-locals ' + mix(4000000));
