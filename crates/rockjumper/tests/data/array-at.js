function pick(a, i) { return a.at(i); }
const plain = [10, 20, 30, 40];
let warm = 0;
for (let r = 0; r < 500; r++) warm += pick(plain, (r % 4) - 2) ?? 0;
const holey = [1, , 3];
const long = [1, 2];
long.length = 5;
const got = [1, 2];
Object.defineProperty(got, 0, { get() { return 'got'; } });
class Sub extends Array {}
const like = { length: 2, 0: 'a', 1: 'b', at: Array.prototype.at };
const built = new Array(3);
built[0] = 1.5;
built[2] = 3.5;
const cases = [
  [plain, -5], [plain, -4], [plain, -1], [plain, 0], [plain, 3], [plain, 4],
  [plain, '1'], [plain, 1.7], [plain, -0.5], [plain, NaN], [plain, Infinity], [plain, -Infinity],
  [plain, { valueOf() { return 2; } }], [plain, 2 ** 31], [plain, -(2 ** 31)], [plain, -(2 ** 31) + 1],
  [holey, 1], [holey, -2], [holey, -1], [[1.5, 2.5, 3.5], -1], [[{ n: 1 }, 'two', null, undefined], 1],
  [[], 0], [[], -1], [long, -1], [long, 4], [long, 1], [got, -2], [Sub.from([7, 8]), -1],
  [Object.freeze([5, 6]), -1], [new Proxy([1, 2, 3], {}), -1], [like, -1], [like, 5],
  [[1.5, , 3.5], 1], [[1.5, , 3.5], -2], [built, 1], [built, 2], [built, -3],
];
let last = '';
for (let round = 0; round < 40; round++) {
  const seen = [];
  for (const [a, i] of cases) seen.push(String(pick(a, i)));
  if (round === 19 || round === 25 || round === 39) last += seen.join(',') + ';';
  if (round === 20) Array.prototype[1] = 'p';
  if (round === 30) delete Array.prototype[1];
}
try { pick(plain, { valueOf() { throw new Error('index'); } }); } catch (e) { last += 'threw ' + e.message; }
[warm, last].join(' ')
