// A comparison returned as it is from an optimised body, an unboxed boolean that must come back a
// boolean.
function P(car, cdr) { this.car = car; this.cdr = cdr; }
function eq(x, y) {
  var l1, l2, r1, r2;
  if (x instanceof P)
    if (y instanceof P)
      if (((r1 = x.car), (r2 = y.car), r1 === r2) !== false) {
        l1 = x.cdr; l2 = y.cdr;
        while (true) {
          if (l1 === null) return l2 === null;
          else if (l2 === null) return false;
          else if (eq(l1.car, l2.car) !== false) { l1 = l1.cdr; l2 = l2.cdr; }
          else return false;
        }
      } else return false;
    else return false;
  else return x === y;
}
function quarter(a) { return a / 4; }
var A = [], B = [];
var t1 = new P(A, null), t2 = new P(A, new P(B, null)), t3 = new P(A, null);
var checksum = 0;
for (var i = 0; i < 100000; i++) {
  var r = eq(t1, t2), s = eq(t1, t3);
  checksum += (r === false ? 1 : typeof r === "number" ? 7 : 3) + (s === true ? 2 : 5);
  var q = quarter(i);
  checksum += typeof q === "number" ? q % 3 : 11;
}
print(checksum);
