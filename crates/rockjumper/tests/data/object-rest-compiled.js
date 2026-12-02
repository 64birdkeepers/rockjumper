// `{a, ...rest}` in compiled code: the rest of plain objects, of one with a getter that counts its
// reads, symbols and non-enumerable properties, a computed key taken, a proxy whose traps log,
// a source that is null part way, and a getter that throws.
var objectRestCompiledResult = (function () {
  const out = [];
  function pick(o) {
    const { a, ...rest } = o;
    return a + (rest.b | 0) + (rest.c | 0) + Object.keys(rest).length;
  }
  let total = 0;
  for (let i = 0; i < 5000; i++) total += pick({ a: i, b: 1, c: 2, d: 3 });
  out.push(total);

  let reads = 0;
  const counted = { a: 1, get g() { reads++; return 5; } };
  const sym = Symbol('s');
  Object.defineProperty(counted, 'hidden', { value: 7, enumerable: false });
  counted[sym] = 9;
  function shape(o, k) {
    const { a, [k]: taken, ...rest } = o;
    return [a, taken, Object.keys(rest).join(','), rest.hidden, rest[sym], rest.g].join('|');
  }
  let last = '';
  for (let i = 0; i < 3000; i++) last = shape(counted, i % 2 ? 'g' : 'x');
  out.push(last, reads);

  const log = [];
  const proxy = new Proxy({ a: 1, b: 2 }, {
    ownKeys(target) { log.push('keys'); return Reflect.ownKeys(target); },
    getOwnPropertyDescriptor(target, key) {
      log.push('desc ' + String(key));
      return Reflect.getOwnPropertyDescriptor(target, key);
    },
    get(target, key) { log.push('get ' + String(key)); return Reflect.get(target, key); },
  });
  for (let i = 0; i < 3000; i++) { log.length = 0; pick(proxy); }
  out.push(log.join(';'));

  let thrown = '';
  for (let i = 0; i < 3000; i++) {
    try {
      pick(i === 2999 ? null : { a: 1 });
    } catch (error) {
      thrown = error.constructor.name;
    }
  }
  out.push(thrown);
  const bad = { a: 1, get b() { throw new RangeError('b'); } };
  try {
    pick(bad);
  } catch (error) {
    out.push(error.message);
  }
  return out.join(' ');
})();
