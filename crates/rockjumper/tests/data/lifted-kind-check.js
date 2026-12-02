// A backwards loop's element kind check lifted to its entry, failing for an array it never enters
// without teaching the read.
function each(sink, list) {
  for (var i = list.length - 1; i >= 0; i--) sink.visit(list[i]);
}
var sink = {
  n: 0,
  visit(x) {
    this.n += typeof x === 'number' ? x : 1;
  }
};
var ints = [1, 2, 3];
var things = [{}, {}, 'x'];
var doubles = [0.5, 1.5];
for (var k = 0; k < 4000; k++) each(sink, ints);

// Empty, but of other kinds, the loop turns no times.
var noThings = [{}];
noThings.pop();
var noDoubles = [0.5];
noDoubles.pop();
for (var k = 0; k < 6000; k++) {
  each(sink, noThings);
  each(sink, noDoubles);
  each(sink, ints);
}
// And then arrays of those kinds that are not empty.
for (var k = 0; k < 400; k++) {
  each(sink, things);
  each(sink, doubles);
}

var liftedKindCheckResult = sink.n;
