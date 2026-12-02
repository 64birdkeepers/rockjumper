// `indexOf` and `includes` searched in compiled code, small integers among the values, against
// runs of values, doubles, holes, -0, NaN, strings, objects, a proxy and an array-like.
function both(a, x) { return a.indexOf(x) + ':' + a.includes(x); }
const big = []; for (let i = 0; i < 40; i++) big.push(i);
const holey = [1, , 3];
const mixed = [1, 'a', { z: 1 }, 3, null, undefined, true];
const doubles = [1.5, 3, 2.25];
const negz = [-0, 1];
const nan = [NaN, 1];
const strs = ['a', 'bb', 'ccc'];
const obj = { k: 1 }; const objs = [{}, obj];
const proxy = new Proxy([1, 2, 3], {});
const like = { length: 3, 0: 7, 1: 8, 2: 9 };
const seen = new Set();
for (let round = 0; round < 400; round++) {
    const row = [];
    for (const x of [0, 1, 3, 9, 39, 40, -1]) row.push(both([5, 3, 8, 1, 9, 2, 7, 4], x), both(big, x), both(mixed, x), both(holey, x));
    row.push(both(doubles, 3), both(doubles, 1.5), both(negz, 0), both(negz, -0), both(nan, NaN), both(holey, undefined), both(mixed, undefined));
    row.push(both([-0, 'x'], 0), both([-3, 1.5], -3), both([-3, 1.5], 1));
    row.push(both(strs, 'bb'), both(strs, 'b' + 'b'), both(objs, obj), both(objs, {}), both(proxy, 2), Array.prototype.includes.call(like, 8), Array.prototype.indexOf.call(like, 9));
    seen.add(row.join(' '));
}
const arrayIncludesResult = seen.size + ' ' + [...seen][0];
