let a = null;
let b = 0;
a ??= "set";
b ||= compute();
b &&= 0;
function compute() {
  return 5;
}
const deep = a === "x"
  ? 1
  : a === "set"
    ? 2
    : 3;
const chain = a
  && b
  && compute();
const either = b
  || "fallback";
const opt = a?.missing
  ?.deeper;
const call = Math.max(
  1,
  2,
);
const fn = function named() {
  return 1;
};
const arrow = () => {
  return 1;
};
