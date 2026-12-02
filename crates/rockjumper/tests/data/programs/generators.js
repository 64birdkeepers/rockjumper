// A generator resumed into compiled code without an interpreter frame, keeping its state and the
// generator it belongs to.
const log = [];

function* counts(turns) { for (let i = 0; i < turns; i++) { yield i; } }

// Enough steps that the body is compiled and resumed from its form, not its bytecode.
function driven(turns) {
  let total = 0, seen = 0;
  for (const value of counts(turns)) { total += value; seen++; }
  return seen + ":" + total;
}
log.push(driven(40000));

// The same by hand, which is the other way a generator is stepped.
function byHand(turns) {
  const it = counts(turns);
  let total = 0, step;
  while (!(step = it.next()).done) { total += step.value; }
  return total;
}
log.push(byHand(40000));

// A body that calls out on every step, the call leaves the form and comes back, and what the
// activation knows about itself has to survive that.
function* callsOut(turns) {
  const twice = (n) => n * 2;
  for (let i = 0; i < turns; i++) { yield twice(i); }
}
function sums(turns) { let total = 0; for (const value of callsOut(turns)) { total += value; } return total; }
log.push(sums(30000));

// A captured variable read from inside the body, which asks the engine which scope is current.
function* closesOver(turns) {
  let carried = 7;
  const read = () => carried;
  for (let i = 0; i < turns; i++) { carried = i; yield read(); }
}
function lastOf(turns) { let last = -1; for (const value of closesOver(turns)) { last = value; } return last; }
log.push(lastOf(30000));

// Delegation, which resumes one generator from inside another.
function* inner(turns) { for (let i = 0; i < turns; i++) { yield i; } return "inner done"; }
function* outer(turns) { yield -1; const answer = yield* inner(turns); yield answer === "inner done" ? -2 : -3; }
function delegated(turns) { const seen = []; for (const value of outer(turns)) { if (value < 0) { seen.push(value); } } return seen.join(","); }
log.push(delegated(20000));

// Two of them interleaved by hand, each step of one happens between two steps of the other.
function interleaved(turns) {
  const a = counts(turns), b = counts(turns);
  let total = 0;
  for (let i = 0; i < turns; i++) { total += a.next().value * 2 + b.next().value; }
  return total;
}
log.push(interleaved(20000));

// Closed early, and closed by a `throw`, both unwind the body from the `yield` it stopped at.
function* holds(into) { try { for (let i = 0; ; i++) { yield i; } } finally { into.push("finally"); } }
function closedEarly() {
  const notes = [];
  const it = holds(notes);
  for (let i = 0; i < 30000; i++) { it.next(); }
  const ended = it.return("given back");
  let after = "nothing";
  try { it.throw(new Error("after the end")); } catch (error) { after = error.message; }
  return notes.join("|") + "|" + ended.value + ":" + ended.done + "|" + after;
}
log.push(closedEarly());

// A generator resumed from inside another generator's body, nested three deep.
function* deep(level, turns) {
  for (let i = 0; i < turns; i++) {
    if (level > 0) { for (const value of deep(level - 1, 3)) { yield value; } } else { yield i; }
  }
}
function nested() { let total = 0; for (const value of deep(3, 12)) { total += value; } return total; }
log.push(nested());

print("generators " + log.join(";"));
