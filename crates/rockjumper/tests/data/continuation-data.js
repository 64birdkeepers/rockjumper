// Every job runs in the context its `then`, `await` or adoption was made in, while two requests'
// jobs take turns in the queue and compiled code makes and runs them.
var continuationDataResult = 'pending';
(function () {
  async function inner(i) {
    await null;
    return i;
  }
  async function request(name, n) {
    let sum = 0;
    for (let i = 0; i < n; i++) {
      sum += await inner(i);
      sum += await Promise.resolve(i).then((v) => v);
      sum += await { then(resolve) { resolve(1); } };
      if (ctx() !== name) throw new Error(`${name} lost at ${i}, ${ctx()}`);
    }
    return `${name}:${sum}`;
  }
  async function* numbers(name) {
    for (let i = 0; i < 40; i++) {
      yield i;
      if (ctx() !== name) throw new Error(`${name} generator lost at ${i}, ${ctx()}`);
    }
  }
  async function walk(name) {
    let sum = 0;
    for await (const v of numbers(name)) {
      sum += v;
      if (ctx() !== name) throw new Error(`${name} walk lost at ${v}, ${ctx()}`);
    }
    return `${name}:${sum}`;
  }
  const made = [];
  for (const name of ['a', 'b', 'c']) {
    setCtx(name);
    made.push(request(name, 300));
    setCtx(`${name}-walk`);
    made.push(walk(`${name}-walk`));
  }
  setCtx('done');
  Promise.all(made).then(
    (all) => { continuationDataResult = `${all.join(' ')} then:${ctx()}`; },
    (error) => { continuationDataResult = `error: ${error.message}`; },
  );
  setCtx('outside');
})();
