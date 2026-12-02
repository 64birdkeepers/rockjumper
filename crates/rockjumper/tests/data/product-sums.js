// A product in a sum read as thirty-two bits by `& 0xffff`, `| 0` or `>>> 0`, exact below 2^53, at
// its edges.
function decrypt(stream, key) {
    var r = key, c1 = 52845, c2 = 22719, out = [];
    for (var i = 0; i < stream.length; i++) {
        var value = stream[i];
        out[i] = value ^ (r >> 8);
        r = ((value + r) * c1 + c2) & ((1 << 16) - 1);
    }
    return out;
}
function edges(xs) {
    var a = 0, b = 0, c = 0, d = 0;
    for (var i = 0; i < xs.length; i++) {
        var x = xs[i];
        a = (x * 2097151 + a) | 0;
        b = (x * -2097151 - 12345 + b) >>> 0;
        c = (x * 3 + a * 5 + 7) | 0;
        d = (x * 4194305 + d) | 0;
    }
    return [a, b, c, d];
}
var bytes = new Uint8Array(4000), plain = [], wide = [];
for (var i = 0; i < 4000; i++) {
    bytes[i] = (i * 37) & 255;
    plain.push((i * 53) & 255);
    wide.push(i % 3 === 0 ? 2147483647 - i : i % 3 === 1 ? -2147483648 + i : i * 1000003);
}
var productSumsResult = "";
for (var round = 0; round < 60; round++) {
    var one = decrypt(bytes, 55665), two = decrypt(plain, 4330), three = edges(wide);
    if (round === 59) productSumsResult = [one[17], one[3999], two[2000], two.length].concat(three).join(",");
}
