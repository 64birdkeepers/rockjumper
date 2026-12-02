// `box.items.length` where the field has held only arrays is two loads, and each way that field
// type can be broken, in bodies of their own.
var arrayLengthByFieldResult = (function () {
  var texts = 0;
  // A constructor, a reader of its field's length, and eight boxes the reader was compiled on.
  function kit(first) {
    var own = " // " + texts++;
    var Box = eval("(function Box(items) { this.items = items; this.tag = 1; })" + own);
    var count = eval("(function (box) { return box.items.length; })" + own);
    var boxes = [], sum = 0;
    for (var i = 0; i < 8; i++) boxes.push(new Box(first(i)));
    var live = boxes.filter(function (box) { return box.items !== null; });
    for (var i = 0; i < 40000; i++) sum += count(live[i % live.length]);
    return { Box: Box, count: count, boxes: boxes, sum: sum };
  }
  var log = [];
  function answers(what, kit, value, wanted) {
    var box = kit.boxes[3];
    box.items = value;
    var seen;
    try { seen = kit.count(box); } catch (error) { seen = error.constructor.name; }
    // And a box made after it, and the boxes that still hold arrays.
    var later = new kit.Box(value), again;
    try { again = kit.count(later); } catch (error) { again = error.constructor.name; }
    var rest = kit.count(kit.boxes[5]);
    if (seen !== wanted || again !== wanted || rest !== 3) log.push(what + ": " + [seen, again, rest] + " for " + [wanted, wanted, 3]);
  }
  var three = function (i) { return [i, i, i]; };
  if (kit(three).sum !== 120000) log.push("the training itself went wrong");
  answers("a string", kit(three), "four", 4);
  answers("an object with a length", kit(three), { length: 9 }, 9);
  answers("a typed array", kit(three), new Uint8Array(5), 5);
  answers("an arguments object", kit(three), (function () { return arguments; })(1, 2), 2);
  answers("a function", kit(three), function (a, b, c, d, e, f) {}, 6);
  answers("null", kit(three), null, "TypeError");
  answers("undefined", kit(three), undefined, "TypeError");
  answers("a number", kit(three), 7, undefined);
  var longer = [1, 2, 3, 4, 5, 6, 7]; longer.named = true;
  answers("an array with a name", kit(three), longer, 7);
  class Sub extends Array {}
  answers("an array of a subclass", kit(three), Sub.from([1, 2]), 2);
  // A field that holds `null` beside its arrays, the reader met arrays alone, and `null` comes.
  var some = function (i) { return i === 3 ? null : [i, i, i]; };
  var nullable = kit(some), seen;
  try { seen = nullable.count(nullable.boxes[3]); } catch (error) { seen = error.constructor.name; }
  if (seen !== "TypeError" || nullable.count(nullable.boxes[5]) !== 3) log.push("a field of arrays and null: " + seen);
  answers("a string beside null", kit(some), "four", 4);
  // A field typed by a layout of its own, where storing an object of another layout takes the
  // reading body out.
  var own = " // " + texts++;
  var Inner = eval("(function Inner(x) { this.pad = -1; this.x = x; })" + own);
  var Other = eval("(function Other(x) { this.x = x; this.pad = -2; })" + own);
  var Holder = eval("(function Holder(inner) { this.inner = inner; })" + own);
  var readX = eval("(function (box) { return box.inner.x; })" + own);
  var isThere = eval("(function (box) { return box.inner ? 1 : 0; })" + own);
  var holders = [], sum = 0;
  for (var i = 0; i < 8; i++) holders.push(new Holder(new Inner(i)));
  for (var i = 0; i < 40000; i++) sum += readX(holders[i & 7]) + isThere(holders[i & 7]);
  holders[3].inner = new Other(70);
  var typed = [readX(holders[3]), isThere(holders[3]), readX(holders[5]), isThere(holders[5]), sum];
  if (typed.join() !== "70,1,5,1,180000") log.push("a field of one layout given another: " + typed);
  return log.length ? "array length by field failed: " + log.join("; ") : "array length by field ok";
})();
