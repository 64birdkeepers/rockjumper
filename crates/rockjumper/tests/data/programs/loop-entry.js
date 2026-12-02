// Each kernel is called once, compilation must take effect in its running frame.
var starts = 0;
function integerLoop(n) {
  starts++;
  var sum = 0;
  for (var i = 0; i < n; i++) sum += i & 31;
  return sum;
}
function wideLoop(n) {
  starts++;
  var sum = 0;
  for (var i = 0; i < n; i++) sum += i;
  return sum;
}
function doubleLoop(n) {
  starts++;
  var x = 0.5, y = 1.25;
  for (var i = 0; i < n; i++) {
    x = x * 0.999999 + y;
    y = y * 0.999999 + 0.000001;
  }
  return Math.floor(x);
}
var a = integerLoop(8000000);
var b = wideLoop(8000000);
var c = doubleLoop(8000000);
if (starts !== 3 || a !== 124000000 || b !== 31999996000000) throw new Error('loop state');
print('loop-entry ' + starts + ' ' + a + ' ' + b + ' ' + c);
