// An `ArrayBuffer` read by index in a hot loop with no typed array made, answering `undefined`
// through the slot's window check.
function one(i) {
    const d = new ArrayBuffer(32);
    return d[i & 7];
}
let undefinedCount = 0;
for (let i = 0; i < 20000; i++) {
    if (one(i) === undefined) undefinedCount++;
}
// Then a view, and buffers read by index again.
const view = new Uint8Array(new ArrayBuffer(4));
view[1] = 7;
let sum = 0;
for (let i = 0; i < 20000; i++) {
    const d = new ArrayBuffer(16);
    sum += d[i & 3] === undefined ? view[1] : 1000;
}
`${undefinedCount} ${sum}`
