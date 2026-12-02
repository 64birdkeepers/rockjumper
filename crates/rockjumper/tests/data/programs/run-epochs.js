// A held run good until storage moves, and a run held as integers good only until a non-integer
// arrives.
const log = [];

// A values run held across a call that widens a *different* array's integer run. The values run
// must survive, nothing moved its buffer.
const values = ["a", "b", "c", "d", "e", "f", "g", "h"];
const ints = [1, 2, 3, 4, 5, 6, 7, 8];
function widenOther(at, to) { ints[at] = to; return ints[at]; }
function heldAcrossWidening(turns) {
  let total = 0;
  for (let i = 0; i < turns; i++) {
    const k = i & 7;
    total += values[k].length;
    // Every eighth turn the other array stops being a run of integers, and every turn after
    // that it is put back to integers, which does not restore the promise.
    if (k === 7) { widenOther(3, i % 2 === 0 ? 1.5 : 4); }
    total += values[(k + 1) & 7].length;
  }
  return total;
}
log.push(heldAcrossWidening(300000));

// An integer run that widens under itself, the element read after it must be the whole value,
// not the low half of it.
function widenSelf(turns) {
  const row = [0, 0, 0, 0, 0, 0, 0, 0];
  let seen = 0;
  for (let i = 0; i < turns; i++) {
    const k = i & 7;
    seen += row[k];
    if (k === 7) { row[3] = 0.5; }
    seen += row[3];
    if (k === 7) { row[3] = 0; }
  }
  return seen;
}
log.push(widenSelf(300000));

// The buffer moving under a held run, grown past its capacity, truncated, shifted and spliced.
function moved(turns) {
  const held = [1, 2, 3, 4];
  let total = 0;
  for (let i = 0; i < turns; i++) {
    total = (total + held[i % held.length]) | 0;
    if (i % 512 === 0) {
      held.push(i);                 // may grow past the buffer
      if (held.length > 40) held.length = 4;   // truncated
    }
    if (i % 1024 === 0) { held.push(9); held.shift(); }
    if (i % 2048 === 0) { held.splice(1, 1, 7, 8); held.length = 4; }
  }
  return total;
}
log.push(moved(300000));

// A run of integers and a run of values over the same array, in one body, the read-only values
// run may answer for an integer buffer, and it must keep answering after the promise breaks.
function bothKinds(turns) {
  const row = [1, 2, 3, 4, 5, 6, 7, 8];
  let asNumbers = 0;
  let asValues = 0;
  for (let i = 0; i < turns; i++) {
    const k = i & 7;
    asNumbers = (asNumbers + row[k]) | 0;
    asValues += typeof row[k] === "number" ? 1 : 0;
    if (k === 7 && (i & 1023) === 7) { row[2] = "x"; asValues += row[2].length; row[2] = 3; }
  }
  return asNumbers + asValues;
}
log.push(bothKinds(300000));

// A typed array, whose run is its buffer's, detaching is a buffer move and nothing else is.
function typed(turns) {
  const view = new Int32Array(8);
  for (let i = 0; i < 8; i++) view[i] = i;
  let total = 0;
  for (let i = 0; i < turns; i++) total = (total + view[i & 7]) | 0;
  return total;
}
log.push(typed(300000));

print("run-epochs " + log.join(","));
