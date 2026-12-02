function bare() {
  {
    return 1;
  }
  dead();
}
bare();
function labeled() {
  out: {
    if (true) break out;
    dead();
  }
  return 2;
}
labeled();
function loops(n) {
  let s = 0;
  for (let i = 0; i < n; i++) {
    if (i > 5) {
      break;
    }
    s += i;
  }
  while (true) {
    s++;
    if (s > 3) break;
  }
  for (const k in { a: 1 }) {
    continue;
  }
  return s;
}
loops(3);
function fin() {
  try {
    return 1;
  } finally {
    console.log("finally");
  }
}
fin();
function fall(x) {
  switch (x) {
    case 1:
      console.log("one");
    case 2:
      console.log("two");
      break;
    default:
      console.log("none");
  }
}
fall(1);
