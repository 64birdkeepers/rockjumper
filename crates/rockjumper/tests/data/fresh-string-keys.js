// Keyed reads and writes by strings made fresh for each access, a slice of a text, a join,
// which no shared-table probe has met.
var text = 'alpha beta gamma delta length 12 __proto__ toString';
var words = text.split(' ');
var at = [];
for (var i = 0, from = 0; i < words.length; i++) {
  at.push([from, from + words[i].length]);
  from += words[i].length + 1;
}
function key(i) {
  return text.slice(at[i][0], at[i][1]);
}

var proto = { gamma: 30 };
Object.defineProperty(proto, 'delta', { get() { return this.alpha * 1000; }, configurable: true });
var o = Object.create(proto);
o.alpha = 1;
o.beta = 2;
o[12] = 'twelve';

function read(obj, i) {
  return obj[key(i)];
}
var reads = 0;
var seen = '';
for (var n = 0; n < 4000; n++) {
  var i = n % 8;
  var v = read(o, i);
  if (typeof v === 'number') reads += v;
  if (n < 8) seen += String(typeof v === 'function' ? 'fn' : v) + ',';
}

// An array's `length` and an index by a fresh string.
var arr = [5, 6, 7];
var lengths = 0;
for (var n = 0; n < 2000; n++) lengths += arr[key(4)] + (arr['' + (n % 3)] | 0);

// Writes by fresh keys, an addition, an overwrite, a setter on the prototype.
var written = 0;
Object.defineProperty(proto, 'beta2', { set(v) { written += v; }, configurable: true });
function write(obj, name, v) {
  obj[name] = v;
}
var made = [];
for (var n = 0; n < 3000; n++) {
  var t = {};
  write(t, 'al' + 'pha'.slice(0, 3), n);
  write(t, key(1), n + 1);
  write(t, key(1), n + 2);
  write(o, 'beta' + (n & 1 ? '2' : ''), 1);
  made.push(t.alpha + t.beta);
}
var madeSum = made.reduce(function (a, b) { return a + b; }, 0);

var freshStringKeysResult = [reads, seen, lengths, written, o.beta, madeSum].join(' ');
