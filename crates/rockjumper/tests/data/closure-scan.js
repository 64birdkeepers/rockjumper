// A scanner over captured variables, its loops reading unwritten captures once
// and written ones every turn.
function createScanner(text) {
    var pos = 0, end = text.length, source = text, last = 0, seen = 0;
    function size(c) { return c >= 65536 ? 2 : c === -1 ? 0 : 1; }
    function at(i) { return source.codePointAt(i); }
    function word(c) { return c >= 65 && c <= 90 || c >= 97 && c <= 122 || c >= 48 && c <= 57 || c === 95; }
    function part(c) { return word(c) || c === 36 || c > 127 && c !== 0x2028; }
    function note(c) { seen += c & 7; }
    function identifier() {
        var c = 0;
        while (pos < end && part(c = at(pos))) pos += size(c);
        last = c;
        return source.substring(0, pos);
    }
    function counting() {
        var c = 0, n = 0;
        while (pos < end && part(c = at(pos))) { note(c); pos += size(c); n++; }
        return n + seen;
    }
    function moving() {
        var c = 0, flips = 0;
        while (pos < end && (c = at(pos)) !== 32) {
            var both = word(c) && c !== 120;
            if (both || c === 36) flips++;
            if (c === 33) source = source.replace("!", "?");
            pos += size(c);
        }
        return flips * 1000 + (both ? 1 : 0) + source.length;
    }
    return {
        run(kind) { pos = 0; seen = 0; return kind === 0 ? identifier().length + last : kind === 1 ? counting() : moving(); },
        reset(t) { source = t; end = t.length; pos = 0; },
    };
}

var scanner = createScanner("abc_DEF$123é" + "x".repeat(300) + " tail");
var other = createScanner("q!w!e!r" + "z".repeat(200) + " end");
var closureScanResult = 0;
for (var round = 0; round < 3000; round++) {
    closureScanResult += scanner.run(0) + scanner.run(1) * 3 + other.run(2) * 7;
    if (round === 1500) other.reset("a!b!" + "y".repeat(100) + "x end");
    if (round === 2500) scanner.reset("\u{1F600}" + "a".repeat(50) + "-");
}
closureScanResult = String(closureScanResult);
