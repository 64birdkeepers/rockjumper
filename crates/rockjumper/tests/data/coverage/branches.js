function add(a, b) {
  return a + b;
}
function never() {
  return 0;
}
const square = (x) => x * x;
const unused = (x) =>
  x + 1;
let total = 0;
for (let i = 0; i < 3; i++) {
  if (i % 2 === 0) {
    total = add(total, i);
  } else {
    total -= 1;
  }
}
for (const item of []) {
  console.log(item);
}
const pick = total > 100
  ? "big"
  : "small";
switch (total) {
  case 1:
    console.log("one");
    break;
  case 2:
    console.log("two");
    break;
  default:
    console.log("other");
}
try {
  JSON.parse("{");
} catch (error) {
  console.log("caught");
} finally {
  total++;
}
try {
  total++;
} catch {
  console.log("not here");
}
function early(flag) {
  if (flag) {
    return "early";
  }
  return "late";
}
early(true);
class Point {
  constructor(x) {
    this.x = x;
  }
  get double() {
    return this.x * 2;
  }
  unusedMethod() {
    return 1;
  }
}
new Point(2).double;
console.log(square(total), pick);
const tail = total > 0 && add(1, 2);
const skipped = total < 0 && add(3, 4);
while (false) {
  total++;
}
do {
  total--;
} while (false);
label: for (let i = 0; i < 5; i++) {
  if (i === 1) continue;
  if (i === 2) break label;
  total += i;
}
