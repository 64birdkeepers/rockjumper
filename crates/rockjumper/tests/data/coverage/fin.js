function finallyOnly(c) {
  try {
    if (c) return 1;
    a();
  } finally {
    b();
  }
  return 2;
}
function a() {}
function b() {}
finallyOnly(true); finallyOnly(true); finallyOnly(false);
function catchFinally(c) {
  try {
    if (c) throw 1;
  } catch {
    a();
  } finally {
    if (c) {
      b();
    }
    a();
  }
  return 2;
}
catchFinally(true); catchFinally(false); catchFinally(false);
function forLetLast() {
  for (let i = 0; i < 2; i++) {
    if (i === 0) return;
  }
}
forLetLast();
function forOfConstLast() {
  for (const x of [1, 2]) {
    if (x === 1) return;
  }
}
forOfConstLast();
function doWhile() {
  let n = 3;
  do {
    n--;
  } while (n > 0);
  a();
}
doWhile();
function loopFinally() {
  for (let i = 0; i < 3; i++) {
    try {
      if (i === 1) continue;
      if (i === 2) break;
      a();
    } finally {
      b();
    }
  }
}
loopFinally();
