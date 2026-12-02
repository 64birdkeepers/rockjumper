// Named object initialization with spilled properties and bounded live storage.
function makeObject(value) {
  return {a: value, b: value + 1, c: value + 2, d: value + 3,
          e: value + 4, f: value + 5, g: value + 6, h: value + 7};
}
var ring = new Array(1024);
var total = 0;
for (var i = 0; i < 300000; i++) {
  var object = makeObject(i);
  ring[i & 1023] = object;
  total += object.h;
}
ring[0].a = 17;
for (var j = 0; j < ring.length; j++) total += ring[j].a + ring[j].h;
print("object-literals " + total);
