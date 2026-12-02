// `Array.from` of a typed array reading elements directly unless iteration was changed anywhere,
// subclasses, BigInt kinds and detached.
const out = [];
const show = (label, run) => { try { out.push(label + ":" + JSON.stringify(run(), (k, v) => typeof v === "bigint" ? v + "n" : v)); } catch (e) { out.push(label + ":" + e.constructor.name); } };
const bytes = new Uint8Array([1, 2, 3, 250]);
show("plain", () => Array.from(bytes));
show("floats", () => Array.from(new Float64Array([0.5, -0, NaN, 1e300])).map(String));
show("subarray", () => Array.from(new Int16Array([1, -2, 3, -4]).subarray(1, 3)));
show("mapped", () => Array.from(bytes, (v, i) => v * 10 + i));
show("bigint", () => Array.from(new BigInt64Array([1n, -2n])));
class Mine extends Uint8Array {}
Mine.prototype[Symbol.iterator] = function* () { yield "mine"; };
show("subclass", () => Array.from(new Mine(3)));
const own = new Uint8Array([7, 8]);
own[Symbol.iterator] = function* () { yield "own"; };
show("own", () => Array.from(own));
const buffer = new ArrayBuffer(4);
const view = new Uint8Array(buffer);
if (typeof buffer.transfer === "function") { buffer.transfer(); show("detached", () => Array.from(view)); } else out.push("detached:TypeError");
for (let i = 0; i < 3; i++) show("warm" + i, () => Array.from(new Uint8Array([i, i + 1])));
const kind = Uint8Array.prototype;
kind[Symbol.iterator] = function* () { yield "kind"; };
show("kind", () => Array.from(new Uint8Array(2)));
delete kind[Symbol.iterator];
show("kind gone", () => Array.from(new Uint8Array([5])));
const values = Object.getPrototypeOf(Uint8Array.prototype)[Symbol.iterator];
Object.getPrototypeOf(Uint8Array.prototype)[Symbol.iterator] = function* () { yield "typed"; };
show("typed", () => Array.from(new Uint8Array(2)));
Object.getPrototypeOf(Uint8Array.prototype)[Symbol.iterator] = values;
show("typed back", () => Array.from(new Uint8Array([6])));
const next = Object.getPrototypeOf([][Symbol.iterator]()).next;
Object.getPrototypeOf([][Symbol.iterator]()).next = function () { return { done: true }; };
show("next", () => Array.from(new Uint8Array([9, 9])));
Object.getPrototypeOf([][Symbol.iterator]()).next = next;
show("next back", () => Array.from(new Uint8Array([4])));
print(out.join(" "));
