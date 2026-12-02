// `typeof` by tag compared with each of its answers over every kind of value, proxies included.
function kind(v) {
  switch (typeof v) {
    case "undefined": return 1; case "object": return v === null ? 2 : 3; case "boolean": return 4;
    case "number": return 5; case "string": return 6; case "symbol": return 7; case "bigint": return 8;
    case "function": return 9; default: return 100;
  }
}
const values = [1, 2.5, "s", Symbol("x"), 10n, true, false, undefined, null, {}, [], function () {}, class {},
  (() => 1).bind(null), new Map(), new Proxy({}, {}), new Proxy(function () {}, {})];
let t = 0;
for (let i = 0; i < 20000; i++) for (let j = 0; j < values.length; j++) t = (t * 7 + kind(values[j]) * (j + 1)) | 0;
print(t);
