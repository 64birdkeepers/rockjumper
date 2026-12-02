// Spread call lists written in place and array spreads appended whole, meaning what iteration
// means.
const log = [];
function count(...args) { return args.length + ":" + args.map(v => v === undefined ? "u" : v).join(""); }
function forward(...args) { return count(...args); }
class Base { finish(node, type) { node.type = type; return node; } }
class Derived extends Base { finish(...args) { const out = super.finish(...args); out.done = true; return out; } }

function run(label) {
  let total = 0;
  for (let i = 0; i < 3000; i++) {
    total += forward(i, 1, 2).length;
    const node = new Derived().finish({}, "T" + (i % 3));
    if (!node.done) throw new Error("not finished");
  }
  const holes = [1, , 3];
  const many = Array.from({ length: 20 }, (_, i) => i);
  log.push(label + " " + total + " " + count(...holes) + " " + count(...many) + " " + count(0, ...[1, 2], 3, ...[]) + " " +
    [...holes, ...many.slice(0, 3)].length);
  try { const notCallable = 5; notCallable(...holes); } catch (e) { log.push(label + " " + e.constructor.name); }
}

run("plain");
const own = [7, 8];
own[Symbol.iterator] = function* () { yield "own"; };
log.push("own " + count(...own) + " " + [...own].join(""));
const original = Array.prototype[Symbol.iterator];
Array.prototype[Symbol.iterator] = function* () { yield "patched"; yield this.length; };
log.push("patched " + count(...[1, 2, 3]) + " " + forward(...[4, 5]) + " " + [...[6, 7]].join(","));
Array.prototype[Symbol.iterator] = original;
const next = Object.getPrototypeOf([][Symbol.iterator]()).next;
Object.getPrototypeOf([][Symbol.iterator]()).next = function () { return { done: true }; };
log.push("next " + count(...[1, 2, 3]));
Object.getPrototypeOf([][Symbol.iterator]()).next = next;
run("restored");
print("spread-calls " + log.join(" | "));
