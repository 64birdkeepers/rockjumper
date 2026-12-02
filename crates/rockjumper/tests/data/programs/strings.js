// Strings built by repeated `+` and then measured, sliced and searched.
var parts = "";
for (var i = 0; i < 60000; i++) parts += "item-" + i + ";";
var total = parts.length;
var count = 0;
for (var j = 0; j < 60000; j += 7) {
  var at = parts.indexOf("item-" + j + ";");
  if (at >= 0) count++;
}
var upper = 0;
var slice = parts.slice(0, 200000);
for (var k = 0; k < slice.length; k += 997) upper += slice.charCodeAt(k);
print("strings " + total + " " + count + " " + upper);
