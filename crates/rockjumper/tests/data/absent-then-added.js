// A name read before it is written at sites of more layouts than they remember, then given to and
// taken from the prototype as a value and as an accessor.
var proto = {};
function make(i) {
  var o = Object.create(proto);
  o['f' + (i % 12)] = i;
  return o;
}
function cached(o, v) {
  if (o.memo === undefined) o.memo = v;
  return o.memo;
}
function put(o, v) {
  o.memo = v;
}
function has(o) {
  return 'memo' in o;
}

function round(n, value) {
  var sum = 0, before = 0, after = 0, own = 0;
  for (var i = 0; i < n; i++) {
    var o = make(i);
    if (has(o)) before++;
    sum += cached(o, value(i));
    sum += cached(o, -1);
    if (has(o)) after++;
    if (Object.prototype.hasOwnProperty.call(o, 'memo')) own++;
  }
  return [sum, before, after, own].join(':');
}

var out = [];
out.push(round(6000, function (i) { return i; }));

// A value on the prototype, every read finds it, and no write is made.
proto.memo = 7;
out.push(round(3000, function (i) { return i; }));

// An accessor on the prototype, its getter answers, and a write calls its setter.
var set = 0;
Object.defineProperty(proto, 'memo', {
  get() { return 5; },
  set(v) { set += v; },
  configurable: true
});
out.push(round(3000, function (i) { return i; }));
for (var i = 0; i < 3000; i++) put(make(i), 1);
out.push(set);

// Gone again, the reads find nothing, and the writes add it.
delete proto.memo;
out.push(round(6000, function (i) { return i + 1; }));

// An object that may not grow, the write is refused, and the read still finds nothing.
var refused = 0;
for (var i = 0; i < 3000; i++) {
  var o = make(i);
  if (i % 3 === 0) Object.preventExtensions(o);
  if (cached(o, 1) === undefined) refused++;
}
out.push(refused);

var absentThenAddedResult = out.join(' ');
