// `a.slice()` and `a.slice(0)` made in place by compiled code for every run kind, and subclasses
// and a replaced species.
function copy(a) { return a.slice(0); }
function whole(a) { return a.slice(); }
function show(a) { return a.length + ":" + a.map(function (x) { return x === undefined ? "u" : String(x); }).join(","); }
var out = [];
var smis = [1, 2, 3], doubles = [1.5, -0, NaN], mixed = [1, "a", {}], holey = [1, , 3], empty = [];
for (var i = 0; i < 300; i++) { copy(smis); whole(doubles); copy(mixed); whole(holey); copy(empty); }
var c = copy(smis); c.push(4); smis[0] = 9;
out.push(show(c), show(smis));
var d = whole(doubles); d[0] = 2.25; out.push(show(d), Object.is(d[1], -0), show(doubles));
out.push(show(copy(mixed)), String(1 in whole(holey)), whole(holey).length, show(copy(empty)));
class Sub extends Array {}
var s = Sub.from([5, 6]);
out.push(copy(s) instanceof Sub, show(copy(s)));
var own = [7, 8]; own.extra = 1;
out.push(show(copy(own)), copy(own).extra);
var long = []; for (var j = 0; j < 2000; j++) long.push(j);
out.push(copy(long).length, copy(long)[1999]);
Array.prototype[1] = "proto";
out.push(show(whole(holey)));
delete Array.prototype[1];
class Mine extends Array {}
Array[Symbol.species] = undefined;
Object.defineProperty(Array, Symbol.species, { get: function () { return Mine; }, configurable: true });
out.push(copy(smis) instanceof Mine);
out.join(" | ");
