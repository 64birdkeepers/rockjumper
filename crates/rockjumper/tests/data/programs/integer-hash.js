// Fixed work, hash a binary column in blocks, as used for partitioning and deduplication.
// Validate the modular products independently with exact 16-bit partial products.
function multiplyWords(a, b) {
    var low = (a & 65535) * (b & 65535);
    var high = ((a >>> 16) * (b & 65535) + (a & 65535) * (b >>> 16)) & 65535;
    return (low + high * 65536) | 0;
}
function referenceHash(words, start, end, seed) {
    var hash = seed;
    for (var i = start; i < end; i++) {
        var word = multiplyWords(words[i], 0xcc9e2d51);
        word = (word << 15) | (word >>> 17);
        word = multiplyWords(word, 0x1b873593);
        hash ^= word;
        hash = (hash << 13) | (hash >>> 19);
        hash = (multiplyWords(hash, 5) + 0xe6546b64) | 0;
    }
    hash ^= (end - start) * 4;
    hash ^= hash >>> 16;
    hash = multiplyWords(hash, 0x85ebca6b);
    hash ^= hash >>> 13;
    hash = multiplyWords(hash, 0xc2b2ae35);
    return (hash ^ (hash >>> 16)) >>> 0;
}
function hashBlock(words, start, end, seed) {
    var hash = seed;
    for (var i = start; i < end; i++) {
        var word = Math.imul(words[i], 0xcc9e2d51);
        word = (word << 15) | (word >>> 17);
        word = Math.imul(word, 0x1b873593);
        hash ^= word;
        hash = (hash << 13) | (hash >>> 19);
        hash = (Math.imul(hash, 5) + 0xe6546b64) | 0;
    }
    hash ^= (end - start) * 4;
    hash ^= hash >>> 16;
    hash = Math.imul(hash, 0x85ebca6b);
    hash ^= hash >>> 13;
    hash = Math.imul(hash, 0xc2b2ae35);
    return (hash ^ (hash >>> 16)) >>> 0;
}
var words = new Uint32Array(65536);
for (var i = 0; i < words.length; i++) words[i] = (i * 2654435761 + 2246822519) >>> 0;
var expected = new Uint32Array(words.length / 256);
for (var block = 0; block < expected.length; block++) {
    expected[block] = referenceHash(words, block * 256, (block + 1) * 256, block);
}
var checksum = 0;
for (var round = 0; round < 24; round++) {
    for (var block = 0; block < expected.length; block++) {
        var hash = hashBlock(words, block * 256, (block + 1) * 256, block);
        if (hash !== expected[block]) throw new Error('changed block hash');
        checksum = (checksum + hash) | 0;
    }
}
print('integer-hash', checksum);
