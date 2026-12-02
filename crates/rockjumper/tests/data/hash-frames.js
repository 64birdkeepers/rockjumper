// A sum whose product a hand-back frame names, kept a double for the frame while the recurrence
// wraps a copy.
function hash(s) {
    var h = 0;
    for (var i = 0; i < s.length; i++) h = (h * 31 + s.charCodeAt(i)) | 0;
    return h;
}
function djb(s) {
    var h = 5381;
    for (var i = 0; i < s.length; i++) h = ((h << 5) - h + s.charCodeAt(i)) | 0;
    return h;
}
function digit(i, n) {
    return i < n ? (i * 7919) & 1023 : "e-9";
}
function mixed(n, m) {
    var h = 1;
    for (var i = 0; i < m; i++) h = (h * 31 + digit(i, n)) | 0;
    return h;
}
var text = "";
for (var i = 0; i < 3000; i++) text += String.fromCharCode(32 + (i * 7) % 90);
var hashFramesResult = "";
for (var round = 0; round < 60; round++) {
    var a = hash(text), b = djb(text), c = mixed(3000, 3000);
    if (round === 59) hashFramesResult = [a, b, c, mixed(3000, 3001), hash(text + "中")].join(",");
}
