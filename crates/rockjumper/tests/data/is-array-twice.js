// A value read as an array or a `Uint32Array` several times a round, each `Array.isArray` merged,
// and a proxy of an array.
function rounds(b, n) {
    let s = 0;
    for (let c = 0; c < n; c++) {
        const x = b[c & 15], y = b[(c + 1) & 15], z = b[(c + 14) & 15];
        b[c & 15] = (x ^ (y >>> 3) ^ (z << 5)) >>> 0;
        s = (s + x + Array.isArray(b) + (Array.isArray(b) ? 1 : 2)) | 0;
    }
    return s;
}
const plain = [];
const typed = new Uint32Array(16);
for (let i = 0; i < 16; i++) { plain.push(i * 2654435761 >>> 0); typed[i] = (i * 40503) >>> 0; }
let out = [];
for (let i = 0; i < 4000; i++) {
    const a = rounds(i & 1 ? plain : typed, 64);
    if (i % 1000 === 999) out.push(a);
}
const proxied = new Proxy([1, 2, 3], {});
out.push(Array.isArray(proxied), rounds(new Proxy(plain.slice(), {}), 64));
out.join(',')
