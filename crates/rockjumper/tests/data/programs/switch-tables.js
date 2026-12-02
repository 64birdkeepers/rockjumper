// `switch` through its table in compiled code (`End::Switch`), and every way a value can miss it.
function dense(k) {
  let s = 0;
  switch (k) {
    case 0: s += 1;
    case 1: s += 10; break;
    case 2: s += 100; break;
    case 3: s += 1000;
    default: s += 7;
    case 5: s += 50000; break;
    case 6: s -= 3; break;
    case 7: return "seven";
  }
  return s;
}
function negative(k) {
  switch (k) {
    case -3: return "a";
    case -2: return "b";
    case -1: return "c";
    case 0: return "d";
    case 1: return "e";
    default: return "z";
  }
}
function wide(k) {
  let out = k;
  switch (k & 31) {
    case 0: case 1: case 2: case 3: out += 1; break;
    case 4: case 5: case 6: case 7: out *= 2; break;
    case 8: case 9: case 10: case 11: out -= 5; break;
    case 12: case 13: case 14: case 15: out = -out; break;
    case 16: case 17: case 18: case 19: out ^= 0x55; break;
    case 20: case 21: case 22: case 23: out = out >> 1; break;
    case 24: case 25: case 26: case 27: out = out % 7; break;
    case 28: case 29: case 30: case 31: out = 0; break;
  }
  return out;
}
// Sparse, a lexer's character codes (a table with holes), a spread of kinds only a binary search
// takes, and cases that are no integer, which no integer discriminant can equal.
function lexeme(ch) {
  switch (ch) {
    case 9: case 11: case 12: case 32: case 160: return 1;
    case 10: case 13: return 2;
    case 34: case 39: return 3;
    case 40: case 41: case 91: case 93: case 123: case 125: return 4;
    case 47: return 5;
    default: return 0;
  }
}
function spread(k) {
  switch (k) {
    case -70000: return 1; case 3: return 2; case 17: return 3; case 250: return 4; case 999: return 5;
    case 4096: return 6; case 8191: return 7; case 65536: return 8; case 1.5: return 9; case 2 ** 40: return 10;
    case 123456789: return 11; case -1: return 12; case 70000: return 13;
    default: return 0;
  }
}
const spreadKeys = [-70000, 3, 17, 250, 999, 4096, 8191, 65536, 1.5, 2 ** 40, 123456789, -1, 70000, 0, 5, 1e9, -0, "3"];
let answer = 0, texts = "";
for (let i = 0; i < 60000; i++) {
  const d = dense(i % 10);
  answer = (answer * 31 + (typeof d === "string" ? d.length : d)) | 0;
  texts = negative((i % 7) - 4);
  answer = (answer + wide(i) + texts.charCodeAt(0)) | 0;
  answer = (answer * 7 + lexeme(i % 200) + spread(spreadKeys[i % spreadKeys.length])) | 0;
}
const odd = { valueOf() { throw new Error("a switch compares, it never converts"); } };
const misses = [dense("1"), dense(1.5), dense(-0), dense(NaN), dense(odd), dense(3.0), dense(2 ** 40), dense(-1), dense(8),
  negative(-4), negative(-0), negative("-1"), negative(2)];
print(answer + " " + texts + " " + misses.join(","));
