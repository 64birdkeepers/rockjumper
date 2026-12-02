function* counter() {
  yield 1;
  yield 2;
  yield 3;
}
const it = counter();
it.next();
function* idle() {
  yield 0;
}
const obj = {
  method() {
    return 1;
  },
  other() {
    return 2;
  },
  get value() {
    return 3;
  },
};
obj.method();
obj.value;
const result = [1, 2, 3].map((n) => n * 2).filter((n) => n > 2);
[].forEach((n) => {
  console.log(n);
});
const fallback = null ?? "default";
const kept = "set" ?? compute();
function compute() {
  return "computed";
}
const optional = obj.missing?.();
