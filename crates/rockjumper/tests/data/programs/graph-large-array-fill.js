function fillBig(n) { const a = new Array(n); for (let i = 0; i < n; i++) a[i] = i; return a; }
function fillSmall(n) { const a = new Array(n); for (let i = 0; i < n; i++) a[i] = i; return a; }
let s = 0;
for (let r = 0; r < 100; r++) { s += fillBig(40000)[39999]; s += fillSmall(1000)[999]; }
print(s);
