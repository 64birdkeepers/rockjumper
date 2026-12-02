// Objects made before a loop and taken apart across its turns (`opt::escape`), iterators, written
// fields and hand-backs mid-loop.
const out = [];
function warm(f, ...rest) { for (let r = 0; r < 30; r++) f(...rest); return f(...rest); }
const a8 = [3, 1, 4, 1, 5, 9, 2, 6];

// Order-sensitive sums, so that an element seen twice or skipped shows.
function sums(n, a) {
  let s = 0;
  for (let r = 0; r < n; r++) {
    for (const x of a) s = (s * 31 + x) | 0;
  }
  return s;
}
out.push(warm(sums, 50, a8));

// A hand-back at the fifth element, a double, then a string, where integers were.
const mixed = a8.slice();
out.push(warm(sums, 50, mixed));
mixed[4] = 2.5;
out.push(sums(3, mixed), warm(sums, 50, mixed));
mixed[5] = "s";
function joins(n, a) {
  let s = "";
  for (let r = 0; r < n; r++) {
    let k = 0;
    for (const x of a) { s += k + ":" + x + ","; k++; }
  }
  return s.length + "|" + s.slice(-40);
}
out.push(warm(joins, 20, a8), joins(2, mixed));

// The array changed while it is walked, pushed to, cut short, holed, widened.
function mutating(n, how) {
  let s = 0;
  for (let r = 0; r < n; r++) {
    const a = [1, 2, 3, 4, 5, 6];
    let k = 0;
    for (const x of a) {
      s = (s * 7 + (x === undefined ? 100 : x)) | 0;
      if (k === 2) {
        if (how === 1 && a.length < 9) a.push(7, 8);
        if (how === 2) a.length = 4;
        if (how === 3) delete a[4];
        if (how === 4) a[4] = 0.5;
      }
      k++;
    }
  }
  return s;
}
out.push(warm(mutating, 40, 0), mutating(3, 1), mutating(3, 2), mutating(3, 3), mutating(3, 4), warm(mutating, 40, 4));

// Every way out of a loop.
function exits(n, at) {
  let s = 0;
  for (let r = 0; r < n; r++) {
    for (const x of a8) {
      if (x === at) break;
      if (x === 1) continue;
      s = (s * 13 + x) | 0;
    }
  }
  return s;
}
function returns(a, at) { for (const x of a) { if (x === at) return x * 10; } return -1; }
function returning(n, at) { let s = 0; for (let r = 0; r < n; r++) s = (s * 3 + returns(a8, at)) | 0; return s; }
function thrower(x) { if (x === 9) throw new Error("nine"); return x; }
function catching(n) {
  let s = 0;
  for (let r = 0; r < n; r++) {
    try { for (const x of a8) s = (s * 5 + thrower(x)) | 0; } catch (error) { s = (s + error.message.length) | 0; }
  }
  return s;
}
out.push(warm(exits, 40, 9), exits(5, 4), warm(returning, 40, 5), returning(4, 99), warm(catching, 40));

// Nested over one array, and in a generator.
function nested(n) {
  let s = 0;
  for (let r = 0; r < n; r++) {
    for (const x of a8) for (const y of a8) s = (s * 3 + x * y) | 0;
  }
  return s;
}
function* pairs(a) { for (const x of a) { yield x; yield -x; } }
function generated(n) { let s = 0; for (let r = 0; r < n; r++) for (const v of pairs(a8)) s = (s * 3 + v) | 0; return s; }
out.push(warm(nested, 20), warm(generated, 20));

// A long call, entered in the middle of its loops.
function long(n) {
  let s = 0;
  for (let r = 0; r < n; r++) for (const x of a8) s = (s * 31 + x + r) | 0;
  return s;
}
out.push(long(200000), long(10));

// A plain object made before a loop, written on every turn, on one way only, and read after.
function tally(n, stop) {
  let s = 0;
  for (let r = 0; r < n; r++) {
    const acc = { n: 0, last: -1, odd: 0 };
    for (const x of a8) {
      if (x === stop) break;
      acc.n += x;
      acc.last = x;
      if (x & 1) acc.odd++;
    }
    s = (s * 17 + acc.n * 100 + acc.last * 10 + acc.odd) | 0;
  }
  return s;
}
out.push(warm(tally, 40, -1), warm(tally, 40, 2), tally(3, 3));
function counted(n) {
  let s = 0;
  for (let r = 0; r < n; r++) {
    const p = { x: 0, y: 0 };
    for (let i = 0; i < 16; i++) { p.x += i; p.y = p.x - p.y; }
    s = (s * 11 + p.x * 3 + p.y) | 0;
  }
  return s;
}
out.push(warm(counted, 50));

// A field added in the loop, the object the header saw has another layout than the one the way
// back brings.
function adds(n) {
  let s = 0;
  for (let r = 0; r < n; r++) {
    const o = { a: 1 };
    for (const x of a8) { s = (s * 7 + (o.b === undefined ? -1 : o.b) + o.a) | 0; o.b = x; }
  }
  return s;
}
out.push(warm(adds, 40));
// Read only on a way the compiled code leaves by, what the hand-back builds must have the field.
function addsCold(n, a) {
  let s = 0;
  for (let r = 0; r < n; r++) {
    const o = { a: 1 };
    for (const x of a) {
      if (x === 99) s = (s * 7 + (o.b === undefined ? -5 : o.b)) | 0;
      o.b = x;
      s = (s * 3 + o.a) | 0;
    }
  }
  return s;
}
out.push(warm(addsCold, 40, a8), addsCold(2, [1, 2, 99, 3]));
// Warmed on one element, so that the store has only ever added the field, then walked further.
out.push(warm(addsCold, 40, [7]), addsCold(2, [1, 2, 99, 3]));

// Entered mid-loop by a long first call and at the top after (`opt::apart`), each function fresh so
// its first call asks for code.
function entered(f, ...rest) {
  const seen = [f(...rest, 60000)];
  for (let r = 0; r < 40; r++) seen.push(f(...rest, 2 + (r & 3)));
  return seen.join(",");
}
function osrBreak(at, n) {
  let s = 0;
  for (let r = 0; r < n; r++) {
    for (const x of a8) { if (x === at) break; if (x === 1) continue; s = (s * 13 + x) | 0; }
  }
  return s;
}
out.push(entered(osrBreak, 9), osrBreak(4, 3), osrBreak(-1, 3));
// A user iterator let go by `break`, its `return` runs once a loop, whichever copy ran it.
let closed = 0;
const counting = {
  [Symbol.iterator]() {
    let i = 0;
    return { next() { return i < 6 ? { value: i++, done: false } : { value: undefined, done: true }; }, return() { closed++; return {}; } };
  },
};
function osrClose(at, n) {
  let s = 0;
  for (let r = 0; r < n; r++) for (const x of counting) { if (x === at) break; s = (s * 7 + x) | 0; }
  return s + "/" + closed;
}
out.push(entered(osrClose, 3), osrClose(-1, 2), osrClose(0, 2));
function osrReturn(at, n) {
  let s = 0;
  for (let r = 0; r < n; r++) {
    for (const x of a8) { if (x === at && r === n - 1) return s * 10 + x; s = (s * 3 + x) | 0; }
  }
  return -s;
}
out.push(entered(osrReturn, 5), osrReturn(99, 3));
// An object made in the loop, and the loop's counts, read after it.
function osrLast(n) {
  let s = 0;
  let last = null;
  let k = 0;
  for (let r = 0; r < n; r++) {
    for (const x of a8) { last = { v: x, r }; s = (s + x) | 0; k++; }
  }
  return s + ":" + k + ":" + (last && last.v) + ":" + (last && last.r);
}
out.push(entered(osrLast), osrLast(0));
// The outer loop's iterator, with the entry at the counted loop inside it.
function osrOuter(n) {
  let s = 0;
  for (const y of a8) for (let i = 0; i < n; i++) s = (s * 3 + y + i) | 0;
  return s;
}
out.push(entered(osrOuter));
// A hand-back in a call after the entry, a double where integers were.
function osrMixed(a, n) {
  let s = 0;
  for (let r = 0; r < n; r++) for (const x of a) s = (s * 31 + x) | 0;
  return s;
}
const mixedLate = a8.slice();
out.push(entered(osrMixed, a8));
mixedLate[6] = 0.25;
out.push(osrMixed(mixedLate, 3), osrMixed(a8, 3));

// An array's kind checked before the loop, frozen, holey, sparse, doubles and empty arrays of no
// kind.
function kinds(lists) {
  let s = 0;
  for (const list of lists) {
    for (const x of list) s = (s * 7 + (typeof x === "number" ? x | 0 : 3)) | 0;
    s = (s + 1) | 0;
  }
  return s;
}
const sparse = [];
sparse[100000] = 4;
const holey = [1, , 3];
const shapes = [[1, 2, 3], [], Object.freeze([]), Object.freeze([5, 6]), new Array(0), holey, sparse, [1.5, 2.5], [], ["a"],
  [].map((x) => x), [1].filter(() => false)];
out.push(warm(kinds, [[1, 2, 3], [4, 5]]));
for (let r = 0; r < 40; r++) out.push(kinds([shapes[r % shapes.length], [7]]));
out.push(warm(kinds, shapes));

print(out.join(" | "));
