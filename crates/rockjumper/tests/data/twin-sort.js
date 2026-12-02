// `sort` with a comparator as its twin (`builtins::twins`), holes, NaN answers, throws, mutation
// and array-likes.
function twinSort() {
  var out = [];
  function byRank(a, b) { return (b.codePointAt(0) & 15) - (a.codePointAt(0) & 15); }
  for (var round = 0; round < 400; round++) {
    out.length = 0;
    var cards = ['\u{1F0A3}', '\u{1F0B1}', '\u{1F0CD}', '\u{1F0D7}', '\u{1F0A9}'];
    out.push(cards.sort(byRank).map(function (c) { return c.codePointAt(0) & 15; }).join(''));
    out.push([5, 1, 4, 2, 3].sort(function (a, b) { return a - b; }).join(''));
    out.push([3, , 1, undefined, 2, , undefined].sort(function (a, b) { return b - a; }).length);
    var holes = [3, , 1, undefined, 2];
    holes.sort(function (a, b) { return a - b; });
    out.push(Object.keys(holes).join('') + ':' + holes[3] + ':' + (4 in holes));
    out.push([3, 1, 2].sort(function () { return NaN; }).join(''));
    out.push([3, 1, 2].sort(function (a, b) { return String(a - b); }).join(''));
    out.push([3, 1, 2].sort(function (a, b) { return a > b; }).join(''));
    var kept = [3, 1, 2];
    try { kept.sort(function (a, b) { if (a === 2) throw a; return a - b; }); } catch (e) { out.push('threw ' + e + ' ' + kept.join('')); }
    var changed = [4, 3, 2, 1];
    changed.sort(function (a, b) { changed.length = 1; return a - b; });
    out.push(changed.join('') + changed.length);
    var like = { 0: 'c', 1: 'a', 2: 'b', length: 3 };
    Array.prototype.sort.call(like, function (a, b) { return a < b ? -1 : a > b ? 1 : 0; });
    out.push(like[0] + like[1] + like[2]);
    var long = [];
    for (var i = 0; i < 40; i++) long.push((i * 37) % 40);
    out.push(long.sort(function (a, b) { return a - b; }).slice(0, 5).join('') + long[39]);
    var doubles = [];
    for (var i = 0; i < 40; i++) doubles.push(((i * 37) % 40) / 4);
    out.push(doubles.sort(function (a, b) { return a < b ? 1 : -1; }).slice(0, 3).join(',') + ';' + doubles[39]);
    var stable = [{ k: 1, i: 0 }, { k: 0, i: 1 }, { k: 1, i: 2 }, { k: 0, i: 3 }];
    out.push(stable.sort(function (a, b) { return a.k - b.k; }).map(function (x) { return x.i; }).join(''));
    try { [1, 2].sort(7); } catch (e) { out.push(e.constructor.name + ': ' + e.message); }
    out.push(['b', 'c', 'a'].sort().join('') + [10, 9, 1].sort().join());
    var order = [];
    [2, 1, 3].sort(function (a, b) { order.push(a + '' + b); return a - b; });
    out.push(order.length > 0);
  }
  // Last, since it changes every array, an index with a getter and a setter on `Object.prototype`,
  // which the sort's own list of values must not meet (test262's `precise-comparefn-throws`).
  var logs = [];
  Object.defineProperty(Object.prototype, '2', {
    get: function () { logs.push('get'); return 4; },
    set: function (v) { logs.push('set ' + v); },
    configurable: true
  });
  for (var again = 0; again < 200; again++) {
    logs.length = 0;
    var sparse = [undefined, 3, , 2, undefined, , 1];
    var calls = 0;
    try { sparse.sort(function (a, b) { if (++calls === 3) throw new Error('stop'); return b - a; }); } catch (e) { logs.push(e.message); }
  }
  out.push(logs.join(','));
  delete Object.prototype[2];
  return out.join(' | ');
}
var twinSortResult = twinSort();
