const k = "m";
var holder = {};
const nums = { 7: { a: [function () { return 1; }] } };
const strs = { "two words": [function () { return 2; }] };
const inArgs = wrap({ key: [function () { return 3; }] });
const assignInArgs = wrap(x = [function () { return 4; }]);
var x;
wrap(class { [k]() { return 5; } });
const made = new Wrap(class { [k]() { return 6; } });
holder.x = wrap(class { [k]() { return 7; } });
const nested = { a: { b: class { [k]() { return 8; } } } };
const inClassField = class Outer { f = class { [k]() { return 9; } }; };
const computedKey = { [k]: [function () { return 10; }] };
function wrap(v) { return v; }
function Wrap(v) {}
