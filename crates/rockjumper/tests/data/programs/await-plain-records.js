// An `await` of a value no `then` can be read off, resumed in the job its promise would have taken.
const log = [];

async function* generator() {
  yield { a: 1 };
  yield 2;
  const record = await { b: 2 };
  log.push("r" + record.b);
  yield { then(resolve) { resolve(42); } };
  yield [3];
}

async function consumer() {
  for await (const value of generator()) log.push("v" + JSON.stringify(value));
  log.push("done");
}

async function plain() {
  const record = await { c: 3 };
  log.push("f" + record.c);
  const number = await 5;
  log.push("f" + number);
  const nested = await { d: { e: 6 } };
  log.push("f" + nested.d.e);
}

consumer();
plain();
let chain = Promise.resolve();
for (let i = 1; i <= 16; i++) chain = chain.then(() => log.push("t" + i));

// Many of them, as a benchmark's loop has, the queue must come out the same however long it is.
async function* counts(n) { for (let i = 0; i < n; i++) yield { i }; }
async function sums(n) {
  let total = 0;
  for await (const { i } of counts(n)) total += i;
  return total;
}

chain.then(async () => {
  log.push(await sums(20000));
  Object.prototype.then = function (resolve) {
    delete Object.prototype.then;
    resolve("patched");
  };
  const after = await { g: 7 };
  log.push(typeof after === "string" ? after : JSON.stringify(after));
  print("await-plain-records " + log.join(","));
});
