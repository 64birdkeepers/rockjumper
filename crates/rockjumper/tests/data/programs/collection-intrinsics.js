// The collection methods compiled code does itself, and subclasses, foreign receivers and
// inheritors that must leave the fast way.
const out = [];
function log(x) { out.push(String(x)); }
class Counted extends Map { get(k) { return super.get(k); } }
class Tagged extends Set {}

function hot(m, s, n) {
  let acc = 0;
  for (let i = 0; i < n; i++) {
    const k = i & 31;
    m.set(k, (m.get(k) | 0) + 1);
    if (!s.has(k)) s.add(k);
    if (m.has(k + 100)) acc -= 1000;
    acc += m.size + s.size;
    if ((i & 127) === 0) m.delete(k);
  }
  return acc;
}

function round(r) {
  const m = new Map(), s = new Set();
  log(hot(m, s, 3000 + r));
  const c = new Counted([[1, "a"]]), t = new Tagged([1, 2]);
  log(hot(c, t, 200) + ":" + c.get(1) + ":" + t.size);
  let threw = 0;
  try { Map.prototype.get.call(new Set([1]), 1); } catch (e) { threw += e instanceof TypeError ? 1 : 100; }
  try { Set.prototype.has.call(new Map([[1, 1]]), 1); } catch (e) { threw += e instanceof TypeError ? 1 : 100; }
  try { Object.create(Map.prototype).size; } catch (e) { threw += e instanceof TypeError ? 1 : 100; }
  try { hot(Object.create(Map.prototype), new Set(), 5); } catch (e) { threw += e instanceof TypeError ? 1 : 100; }
  log("threw " + threw);
  const chained = new Map().set(-0, "zero").set(NaN, "nan").set(0, "zero again");
  log(chained.size + ":" + chained.get(0) + ":" + chained.get(NaN) + ":" + Object.is([...chained.keys()][0], 0));
  const added = new Set().add(1).add(1).add("1");
  log(added.size);
}

for (let r = 0; r < 40; r++) round(r);

// Replaced while hot, the loop above has been compiled with the built-ins, now they are not.
const savedGet = Map.prototype.get, savedHas = Set.prototype.has;
const sizeGetter = Object.getOwnPropertyDescriptor(Map.prototype, "size");
Map.prototype.get = function (k) { return 7; };
Set.prototype.has = function (k) { return k === 3; };
Object.defineProperty(Map.prototype, "size", { get() { return -1; }, configurable: true });
log(hot(new Map(), new Set(), 500));
Map.prototype.get = savedGet;
Set.prototype.has = savedHas;
Object.defineProperty(Map.prototype, "size", sizeGetter);
log(hot(new Map(), new Set(), 500));

let hash = 0;
for (const line of out) for (let i = 0; i < line.length; i++) hash = (hash * 31 + line.charCodeAt(i)) | 0;
print(out.slice(0, 8).join("\n"));
print("collection-intrinsics " + out.length + " " + hash);
