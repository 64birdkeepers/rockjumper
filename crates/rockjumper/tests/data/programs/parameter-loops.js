// Fixed-size signal blocks, affine transform, then correlate with reference weights.
// Helpers advance their cursor/count and carry a caller-supplied numeric accumulator.
function transform(source, output, at, count, scale, bias, total) {
    while (count-- > 0) {
        var value = source[at] * scale + bias;
        output[at++] = value;
        total += value;
    }
    return total;
}
function dot(left, right, at, count, total) {
    while (count-- > 0) {
        total += left[at] * right[at];
        at++;
    }
    return total;
}
function processBlock(source, weights, output, start) {
    var sum = transform(source, output, start, 128, 0.75, 0.5, 0.25);
    return sum + dot(output, weights, start, 128, 0.5);
}
var source = new Array(4096), weights = new Array(4096), output = new Array(4096);
var expected = 0.75 * (source.length / 128);
for (var i = 0; i < source.length; i++) {
    source[i] = ((i * 17) & 255) * 0.125 - 16;
    weights[i] = ((i * 13) & 31) * 0.0625 - 1;
    output[i] = 0;
    var transformed = source[i] * 0.75 + 0.5;
    expected += transformed + transformed * weights[i];
}
// Binary fractions make both reference and helper accumulation exact at this scale.
var checksum = 0;
for (var pass = 0; pass < 1536; pass++) {
    var result = 0;
    for (var start = 0; start < source.length; start += 128)
        result += processBlock(source, weights, output, start);
    if (result !== expected) throw new Error('parameter block aggregate changed');
    checksum += result;
}
print('parameter-loops', checksum, output[17], output[4095]);
