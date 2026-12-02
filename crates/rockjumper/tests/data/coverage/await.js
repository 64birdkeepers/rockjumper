async function waits() {
  console.log("start");
  await new Promise(() => {});
  console.log("never");
}
waits();
async function done() {
  await null;
  return 1;
}
done();
function* gen() {
  const x = yield 1;
  console.log(x);
}
const g = gen();
g.next();
g.next(5);
