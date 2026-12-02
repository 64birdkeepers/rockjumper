// Fixed work, convert floating-point numeric columns to integer binary fields.
// TypedArray.set must convert element values when source and destination kinds differ.
var size = 131072;
var source = new Float64Array(size);
var signed = new Int32Array(size);
var unsigned = new Uint32Array(size);
var expected = new Float64Array(size);
for (var i = 0; i < size; i++) {
    source[i] = (i - size / 2) * 123456.125;
    var word = Math.trunc(source[i]) % 4294967296;
    expected[i] = word < 0 ? word + 4294967296 : word;
}
var checksum = 0;
for (var round = 0; round < 24; round++) {
    signed.set(source);
    unsigned.set(source);
    // Check all fields on each pass, including signed and modulo-2^32 results.
    for (var i = 0; i < size; i++) {
        var word = expected[i];
        if (unsigned[i] !== word || signed[i] !== (word >= 2147483648 ? word - 4294967296 : word)) {
            throw new Error('changed integer column');
        }
    }
    checksum += unsigned[(round * 997) % size] + signed[(round * 991) % size];
}
print('typed-convert', checksum);
