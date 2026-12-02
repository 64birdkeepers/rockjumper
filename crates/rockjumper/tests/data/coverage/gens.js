function* inner() {
  yield 1;
  return 2;
}
function* outer() {
  const r = yield* inner();
  try {
    yield r;
  } finally {
    console.log("cleanup");
  }
  yield 99;
}
const o = outer();
o.next(); o.next(); o.next(); o.return();
async function* agen() {
  yield 1;
  await null;
  yield 2;
}
async function consume() {
  for await (const v of agen()) {
    if (v === 2) break;
  }
  return "done";
}
consume();
async function tryAwait() {
  try {
    await Promise.reject(new Error("no"));
    console.log("unreached");
  } catch {
    return 1;
  }
}
tryAwait();
const arrowAsync = async () => {
  await 1;
  return 2;
};
arrowAsync();
