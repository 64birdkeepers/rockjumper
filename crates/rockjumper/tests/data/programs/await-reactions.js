// An `await`'s two reactions are the engine's own, the resumption and throw arriving in the same
// job queue turns as before.
const log = [];

async function adds(from) {
  let total = 0;
  for (let i = 0; i < 4; i++) { total += await Promise.resolve(i + from); }
  return total;
}

async function catches() {
  const seen = [];
  try {
    await Promise.reject("first");
  } catch (error) { seen.push("caught " + error); }
  try {
    await Promise.resolve(1);
    throw new Error("thrown after an await");
  } catch (error) { seen.push("caught " + error.message); } finally { seen.push("finally"); }
  return seen.join("|");
}

// The order two async functions interleave in is something a program can watch, and it is decided
// by how many turns of the queue each `await` costs.
async function interleaves(name, turns, into) {
  for (let i = 0; i < turns; i++) { into.push(name + i); await null; }
}

// A thenable is adopted rather than resolved, which the specification gives extra turns.
const thenable = { then(resolve) { resolve("thenable"); } };

// Awaiting a primitive makes no wrapper promise, yet comes back in step with awaiting a promise.
async function primitives(into) {
  for (const value of [undefined, null, 0, -0, NaN, 1.5, "s", true, false, 9007199254740993n, Symbol.iterator]) {
    const back = await value;
    into.push(typeof back + ":" + (typeof back === "symbol" ? "sym" : String(back)));
  }
}

async function racesAPromise(name, into) {
  for (let i = 0; i < 3; i++) { into.push(name + "p" + i); await Promise.resolve(); }
}
async function racesAPrimitive(name, into) {
  for (let i = 0; i < 3; i++) { into.push(name + "v" + i); await 7; }
}

async function everything() {
  const order = [];
  await Promise.all([interleaves("a", 3, order), interleaves("b", 3, order)]);
  log.push(order.join(","));
  log.push(await adds(10));
  log.push(await catches());
  log.push(await thenable);
  const kinds = [];
  await primitives(kinds);
  log.push(kinds.join(","));
  // The two must interleave as specified, awaiting a primitive and awaiting an
  // already-resolved promise each cost one turn of the queue.
  const race = [];
  await Promise.all([racesAPromise("a", race), racesAPrimitive("b", race)]);
  log.push(race.join(","));
  // An await inside a loop, many times, which is what the allocation was about.
  let total = 0;
  for (let i = 0; i < 20000; i++) { total += await Promise.resolve(1); }
  log.push(total);
  // And one that rejects every time, so the throwing reaction runs as often as the other.
  let caught = 0;
  for (let i = 0; i < 20000; i++) {
    try { await Promise.reject(i); } catch (error) { caught += error === i ? 1 : 0; }
  }
  log.push(caught);
  print("await-reactions " + log.join(";"));
}
everything();
