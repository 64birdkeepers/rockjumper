// An element store that misses its run writes in place through the resolved run, and owes the same
// write barrier as the fast path.
const log = [];

function throughTheSlowPath(turns) {
  const rows = [], written = [];
  // Seeded with objects, so each row's run holds whole values from the start and the stores stay in
  // compiled code.
  for (let r = 0; r < 8; r++) { rows.push([{ n: -1 }, { n: -1 }, { n: -1 }, { n: -1 }]); written.push([-1, -1, -1, -1]); }
  // The rows are old by the time anything is stored into them, a minor collection has run, and
  // what they hold from here on is a reference out of the old generation into the young one.
  let waste = null;
  for (let i = 0; i < 200000; i++) { waste = { i }; }
  for (let i = 0; i < turns; i++) {
    const r = i & 7, at = (i >> 3) & 3;
    rows[r][at] = { n: i };
    written[r][at] = i;
    waste = { i };
  }
  // And minors go on running after the last store, with nothing but the rows holding them.
  for (let i = 0; i < 300000; i++) { waste = { i }; }
  let wrong = 0;
  for (let r = 0; r < 8; r++) {
    for (let at = 0; at < 4; at++) {
      const held = rows[r][at], want = written[r][at];
      if (held === null || typeof held !== "object" || held.n !== want) { wrong++; }
    }
  }
  return wrong + (waste === null ? 1 : 0);
}
log.push(throughTheSlowPath(200000));

// The same at a site of two element kinds, whose store misses both runs before resolving them.
function bothRunsThenTheSlowPath(turns) {
  const values = [], ints = [], written = [];
  for (let r = 0; r < 8; r++) { values.push([{ n: -1 }, { n: -1 }]); ints.push([1, 2]); written.push([-1, -1]); }
  let waste = null;
  for (let i = 0; i < 200000; i++) { waste = { i }; }
  function store(row, at, value) { row[at] = value; }
  for (let i = 0; i < turns; i++) {
    const r = i & 7, at = i & 1;
    store(ints[r], at, i & 3);
    store(values[r], at, { n: i });
    written[r][at] = i;
    waste = { i };
  }
  for (let i = 0; i < 300000; i++) { waste = { i }; }
  let wrong = 0;
  for (let r = 0; r < 8; r++) {
    for (let at = 0; at < 2; at++) {
      const held = values[r][at];
      if (held === null || typeof held !== "object" || held.n !== written[r][at]) { wrong++; }
    }
  }
  return wrong + (waste === null ? 1 : 0);
}
log.push(bothRunsThenTheSlowPath(200000));

print("element-store-barrier " + log.join(","));
