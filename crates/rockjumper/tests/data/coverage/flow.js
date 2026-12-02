function sw(x) {
  switch (x) {
    case 1: {
      return "one";
    }
    default:
      x++;
    case 2:
      x += 2;
      break;
    case 3:
      return "three";
  }
  return x;
}
sw(1); sw(2); sw(9);
function loops() {
  let n = 0;
  outer: for (let i = 0; i < 3; i++) {
    for (let j = 0; j < 3; j++) {
      if (j === 1) continue outer;
      if (i === 2) break outer;
      n++;
    }
  }
  do {
    n--;
    if (n > 100) continue;
  } while (n > 0);
  for (const x of [1, 2]) {
    try {
      if (x === 1) continue;
      n += x;
    } finally {
      n++;
    }
  }
  while (n < 10) {
    try {
      n += 5;
      break;
    } catch (e) {
      n = 0;
    }
  }
  return n;
}
loops();
function nested() {
  try {
    try {
      throw new Error("inner");
    } finally {
      console.log("inner finally");
    }
  } catch (e) {
    return e.message;
  } finally {
    console.log("outer finally");
  }
}
nested();
const iife = (function () {
  return 1;
})();
const concise = (a) => a ? "yes" : "no";
concise(1);
const seq = (1, 2, concise(0));
