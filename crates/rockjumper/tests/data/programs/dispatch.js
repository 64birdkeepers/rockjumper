// A processing loop selects one handler for each batch. Call sites see both
// handlers repeatedly, and the result depends on each actual selection.
function sum(value, offset) { return value + offset; }
function difference(value, offset) { return value - offset; }
var handler = sum;
function batch(offset) {
    var total = 0;
    for (var i = 0; i < 2048; i++) total += handler(i & 255, offset);
    return total;
}
var total = 0;
for (var round = 0; round < 600; round++) {
    handler = round & 1 ? difference : sum;
    total += batch(round & 15);
}
print('dispatch ' + total);
