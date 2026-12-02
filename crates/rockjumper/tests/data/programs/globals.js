// A body reading globals whose slots mirror into the frame, guarded by the global object's layout.
var SCALE = 3;
var OFFSET = 7;
var counter = 0;

function step(n) {
  counter = counter + n * SCALE + OFFSET;
  return counter;
}

var last = 0;
for (var i = 0; i < 3000000; i++) last = step(1);

print("globals " + last + " " + counter);
