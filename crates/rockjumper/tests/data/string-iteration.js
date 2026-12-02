// Strings iterated by code point every way, then with the iterator and its `next` replaced and
// restored.
var out = [];
var text = 'aé😀b\ud800c\udc00';
var total = 0;
for (var r = 0; r < 2000; r++) {
  total += [...text].length;
  for (var ch of 'xy😀') total += ch.length;
  total += Array.from('abc').length;
  var [first, , third] = text;
  total += first.length + third.length;
}
out.push(total);
out.push([...text].map(function (piece) { return piece.length; }).join(''));
var it = text[Symbol.iterator]();
var steps = [];
for (var step = it.next(); !step.done; step = it.next()) steps.push(step.value.codePointAt(0).toString(16));
out.push(steps.join(','));
out.push(JSON.stringify(it.next()) + JSON.stringify(it.next()));

var saved = String.prototype[Symbol.iterator];
String.prototype[Symbol.iterator] = function* () { yield 'replaced'; };
out.push([...'abc'].join('|'));
String.prototype[Symbol.iterator] = saved;
out.push([...'abc'].join('|'));
var proto = Object.getPrototypeOf(''[Symbol.iterator]());
var savedNext = proto.next;
proto.next = function () { return { done: true, value: undefined }; };
out.push([...'abc'].length);
var counted = 0;
for (var ch of 'abc') counted++;
out.push(counted);
proto.next = savedNext;
out.push([...'abc'].length);

try { proto.next.call({}); out.push('no error'); } catch (e) { out.push(e instanceof TypeError ? 'not a string iterator' : 'wrong'); }
out.push([...String.prototype[Symbol.iterator].call(123)].join(''));
try { String.prototype[Symbol.iterator].call(null); out.push('no error'); } catch (e) { out.push(e instanceof TypeError ? 'null refused' : 'wrong'); }

// An object of another layout with the realm's `next` is no string iterator, whatever its fields
// hold, in a loop compiled or not.
var realNext = proto.next;
function iterateFake() {
  var fake = { text: 'abc', index: 0, next: realNext };
  fake[Symbol.iterator] = function () { return this; };
  var seen = '';
  try { for (var c of fake) seen += c; return 'read ' + seen; } catch (e) { return (e instanceof TypeError ? 'refused' : 'wrong') + ' after [' + seen + ']'; }
}
var fakes = [];
for (var r = 0; r < 2000; r++) { var said = iterateFake(); if (r === 0 || r === 1999) fakes.push(said); }
out.push(fakes.join(','));
// A narrow text in a compiled loop, a wide one, and an iterator broken out of and resumed.
function codes(s) { var n = 0; for (var c of s) n += c.charCodeAt(0); return n; }
var sum = 0;
for (var r = 0; r < 2000; r++) sum += codes('hello\u00ff') + codes('h\u0100') + codes('ab'.repeat(3) + 'c') + codes('a\ud83d\ude00');
out.push(sum);
var resumed = 'wxyz'[Symbol.iterator]();
for (var c of resumed) { if (c === 'x') break; }
out.push([...resumed].join(''));

var stringIterationResult = out.join(' ');
