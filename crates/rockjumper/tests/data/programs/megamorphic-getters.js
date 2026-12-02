// A getter each class defines read at one site, the shared table calling it on the receiver, and
// getters that must leave.
const out = [];
function log(x) { out.push(String(x)); }
const classes = [];
for (let c = 0; c < 24; c++) {
  const K = class { constructor(v) { this._origin = v; this["f" + (c % 5)] = c; } };
  Object.defineProperty(K.prototype, "origin", { get() { return this._origin + c; }, configurable: true });
  classes.push(K);
}
class Thrower { get origin() { throw new Error("no origin"); } }
class SetterOnly { set origin(v) { this.v = v; } }

function read(nodes) {
  let s = 0;
  for (let i = 0; i < nodes.length; i++) {
    const node = nodes[i];
    try {
      const o = node.origin;
      s += o === undefined ? -1 : o;
    } catch (e) {
      s += 1000;
    }
  }
  return s;
}

const nodes = [];
for (let i = 0; i < 480; i++) nodes.push(new classes[i % 24](i));
let total = 0;
for (let r = 0; r < 300; r++) total += read(nodes);
log(total);
nodes.push(new Thrower(), new SetterOnly());
for (let r = 0; r < 50; r++) total += read(nodes);
log(total);
Object.defineProperty(classes[3].prototype, "origin", { get() { return -this._origin; }, configurable: true });
for (let r = 0; r < 50; r++) total += read(nodes);
log(total);
delete classes[5].prototype.origin;
for (let r = 0; r < 50; r++) total += read(nodes);
log(total);
Object.setPrototypeOf(classes[7].prototype, { get origin() { return 7; } });
delete classes[7].prototype.origin;
for (let r = 0; r < 50; r++) total += read(nodes);
log(total);

let hash = 0;
for (const line of out) for (let i = 0; i < line.length; i++) hash = (hash * 31 + line.charCodeAt(i)) | 0;
print(out.join("\n"));
print("megamorphic-getters " + out.length + " " + hash);
