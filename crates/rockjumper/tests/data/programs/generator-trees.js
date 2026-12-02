// Many small generators over a tree, as sync-fs walks directories, most made and stepped once.
class Node {
  constructor(depth) { this.children = new Map(); this.depth = depth; if (depth < 4) for (let i = 0; i < 4; i++) this.children.set("n" + i, new Node(depth + 1)); }
  * ls() { for (const [name, child] of this.children) yield { name, child }; }
  * walk() { for (const item of this.ls()) { yield* item.child.walk(); yield item; } }
  count() { let n = 0; for (const item of this.ls()) n += item.child.depth; return n; }
}
const root = new Node(0);
function plain() { let s = 0; for (let r = 0; r < 20; r++) s += root.count(); return s; }
function nested() { let s = 0; for (const item of root.walk()) s += item.name.length; return s; }
for (let r = 0; r < 300; r++) { plain(); nested(); }
let s = 0;
for (let r = 0; r < 300; r++) s += plain() + nested();
print("generator-trees " + s);
