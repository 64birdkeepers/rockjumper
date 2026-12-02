function f() {
  try {
    JSON.parse("{");
  } catch (error) {
    g();
  } finally {
    h();
  }
  k();
}
function g() {}
function h() {}
function k() {}
f();
