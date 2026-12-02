function boom() {
  throw new Error("x");
}
function guarded() {
  try {
    boom();
    return "not reached";
  } catch {
    return "caught";
  }
}
console.log(guarded());
console.log("before");
boom();
console.log("after");
function later() {
  return 1;
}
