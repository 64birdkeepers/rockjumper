// An async generator's promises settled by the engine and its `await` as `PerformPromiseThen`,
// never reading `constructor`.
const log = [];

// The defect this was written for, `Await` reads `constructor` once, not twice.
async function* watchesItsAwait(into) {
  const p = Promise.resolve(1);
  let reads = 0;
  Object.defineProperty(p, "constructor", { get() { reads += 1; return Promise; }, configurable: true });
  await p;
  into.push("constructor reads " + reads);
  yield reads;
}

// A promise handed out by `next()` is resolved, not fulfilled, a `then` on `Object.prototype` is
// read off the `{value, done}` object, and a program can count that too.
async function* plain() { yield 1; yield 2; return 3; }

async function* delegates() { yield 0; yield* plain(); yield 9; }

async function* rejects() { yield 1; throw new Error("from the body"); }

async function* closes(into) {
  try { yield 1; yield 2; } finally { into.push("finally ran"); }
}

async function* interleaves(name, into) {
  for (let i = 0; i < 3; i++) { into.push(name + i); yield i; }
}

async function everything() {
  const notes = [];
  for await (const seen of watchesItsAwait(notes)) { notes.push("yielded " + seen); }
  log.push(notes.join("|"));

  const items = [];
  for await (const item of delegates()) { items.push(item); }
  log.push(items.join(","));

  // `next()` three times by hand, and what each promise settles with.
  const it = plain();
  const steps = [];
  for (let i = 0; i < 4; i++) {
    const { value, done } = await it.next();
    steps.push(value + ":" + done);
  }
  log.push(steps.join(","));

  // Closing early runs the `finally` and answers `{undefined, true}`.
  const shut = [];
  const closing = closes(shut);
  await closing.next();
  const ended = await closing.return("given back");
  log.push(shut.join("|") + "|" + ended.value + ":" + ended.done);

  // A body that throws rejects the promise in hand and stays finished.
  const broke = rejects();
  await broke.next();
  let caught = "nothing";
  try { await broke.next(); } catch (error) { caught = error.message; }
  const after = await broke.next();
  log.push(caught + "|" + after.value + ":" + after.done);

  // `throw()` into a suspended generator is a throw at the `yield`.
  const thrown = closes([]);
  await thrown.next();
  let intoBody = "nothing";
  try { await thrown.throw(new Error("thrown in")); } catch (error) { intoBody = error.message; }
  log.push(intoBody);

  // Two of them interleave by how many turns each step costs.
  const order = [];
  const [a, b] = [interleaves("a", order), interleaves("b", order)];
  for (let i = 0; i < 3; i++) { await a.next(); await b.next(); }
  log.push(order.join(","));

  // And many steps, which is what the allocation was about.
  let total = 0;
  for await (const value of interleavesMany(20000)) { total += value; }
  log.push(total);

  print("async-generators " + log.join(";"));
}
async function* interleavesMany(turns) { for (let i = 0; i < turns; i++) { yield await i; } }
everything();
