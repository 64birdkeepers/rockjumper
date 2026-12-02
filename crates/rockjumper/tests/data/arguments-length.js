// `arguments.length` answered without the object, strict and mapped, written, deleted, in
// generators and arrows, and the object made after.
var out = [];
function strict3(a, b, c) { 'use strict'; return arguments.length; }
function sloppy3(a, b, c) { return arguments.length; }
function writes(a, b) { 'use strict'; a = 9; var n = arguments.length; return n + ':' + arguments[0] + ':' + arguments.length; }
function mapped(a, b) { var n = arguments.length; a = 9; return n + ':' + arguments[0]; }
function setLength(a) { arguments.length = 7; return arguments.length; }
function deleteLength(a) { delete arguments.length; return arguments.length; }
function branch(c, o) { return (c ? o : arguments).length; }
function* gen(a, b) { yield arguments.length; yield arguments.length + arguments[1]; }
function outer(a, b, c) { var f = () => arguments.length; return f(1); }
function forward() { var n = arguments.length; return n + '/' + Array.prototype.join.call(arguments, '-'); }
var total = 0;
for (var i = 0; i < 300; i++) total += strict3(i) + strict3() + strict3(1, 2, 3, 4) + sloppy3(1, 2) + sloppy3();
out.push(total, writes(1, 2), mapped(1, 2), setLength(1), deleteLength(1), branch(true, [1, 2]), branch(false, null, 3));
var g = gen(1, 5);
out.push(g.next().value, g.next().value, outer(1, 2, 3), forward(4, 5, 6));
var argumentsLengthResult = out.join(' ');
