// A site storing into arrays of two element kinds, its store trying both runs as its read does.
const log = [];

// One site, two arrays, one that stays integers and one that holds doubles from the start.
function store(row, at, value) { row[at] = value; return row[at]; }
function bothKinds(turns) {
  const ints = [1, 2, 3, 4, 5, 6, 7, 8];
  const doubles = [0.5, 1.5, 2.5, 3.5, 4.5, 5.5, 6.5, 7.5];
  let total = 0;
  for (let i = 0; i < turns; i++) {
    const k = i & 7;
    total += store(ints, k, k + 1);
    total += store(doubles, k, k + 0.5);
  }
  return total;
}
log.push(bothKinds(300000));

// The integer run taking something that is not an integer, the promise breaks and every later
// read of that array must see the whole value, not its low half.
function widenUnderTheStore(turns) {
  const row = [1, 2, 3, 4, 5, 6, 7, 8];
  let seen = 0;
  for (let i = 0; i < turns; i++) {
    const k = i & 7;
    row[k] = k;
    if (k === 7) { row[3] = 1.25; }
    seen += row[3];
    if (k === 7) { row[3] = 3; }
  }
  return seen;
}
log.push(widenUnderTheStore(300000));

// A hole under the store, and a store past the end, both the engine's.
function holesAndGrowth(turns) {
  const row = [0, 1, 2, 3];
  delete row[2];
  let total = 0;
  for (let i = 0; i < turns; i++) {
    const k = i & 3;
    row[k] = k;
    total = (total + (row[2] === undefined ? 1 : row[2])) | 0;
    if (i % 4096 === 0) { row[row.length] = i; row.length = 4; delete row[2]; }
  }
  return total;
}
log.push(holesAndGrowth(300000));

// A third kind at the same site, a typed array, which neither run answers for.
function thirdKind(turns) {
  const ints = [1, 2, 3, 4];
  const doubles = [0.5, 1.5, 2.5, 3.5];
  const view = new Float64Array(4);
  let total = 0;
  for (let i = 0; i < turns; i++) {
    const k = i & 3;
    total += store(ints, k, k);
    total += store(doubles, k, k + 0.25);
    total += store(view, k, k + 0.75);
  }
  return total;
}
log.push(thirdKind(200000));

// Storing an object into a run of values needs the write barrier, storing it into what was a run
// of integers must not take the integer path.
function references(turns) {
  const row = [1, 2, 3, 4];
  const held = { n: 7 };
  let total = 0;
  for (let i = 0; i < turns; i++) {
    const k = i & 3;
    row[k] = (i & 15) === 15 ? held : k;
    total = (total + (typeof row[k] === "object" ? row[k].n : row[k])) | 0;
  }
  return total;
}
log.push(references(300000));

print("element-store-kinds " + log.join(","));
