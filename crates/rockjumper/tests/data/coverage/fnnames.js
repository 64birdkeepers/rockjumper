const viaCall = Array.of(function () { return 1; });
Object.freeze(function () { return 2; });
const holder = { prop: { deep: [function () { return 3; }] } };
const wrapped = { list: Array.of(function () { return 4; }) };
const arrowInCall = [1].map((x) => x);
foo.bar = baz(function () { return 5; });
function foo() {}
function baz(f) { return f; }
const inArray = [function () { return 6; }];
const C2 = class { m() { return [function () { return 7; }]; } };
const cond = true ? function () { return 8; } : null;
