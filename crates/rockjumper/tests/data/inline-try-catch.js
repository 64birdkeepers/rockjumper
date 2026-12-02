// Bodies with a `try` and a `catch` written out into their callers: a throw from a call, from a
// `throw` and from a property read inside the inlined `try`, a `catch` that answers and one that
// throws again, a `try` in the caller around an inlined one, a body with a `finally`, a bet lost
// inside the `try`, and the stack a `captureStackTrace` leaves, as node's hideStackFrames uses it.
var inlineTryCatchResult = (function () {
  var log = [];
  function hide(fn) {
    function wrapped() {
      try {
        return fn.apply(this, arguments);
      } catch (error) {
        Error.captureStackTrace(error, wrapped);
        throw error;
      }
    }
    return wrapped;
  }
  var check = hide(function (value, name) {
    if (typeof value !== "function") throw new TypeError(name + " is not a function");
    return 1;
  });
  function add(f, name) { return check(f, name) + 1; }
  function quiet(o) { try { return o.inner.value; } catch (e) { return "caught " + e.constructor.name; } }
  function thrower(n) { if (n % 7 === 6) throw new RangeError("seventh " + n); return n; }
  function answer(n) { try { return thrower(n); } catch (e) { return -1; } }
  function again(n) { try { return thrower(n); } catch (e) { throw new Error("again " + e.message); } }
  function outer(n) { try { return again(n); } catch (e) { return e.message; } }
  function both(n) { try { return answer(n) + answer(n + 1); } catch (e) { return "outer"; } }
  function stated(n) { try { if (n > 9990) throw n; return n & 3; } catch (thrown) { return "thrown " + thrown; } }
  function ending(n) { var s = 0; try { s = thrower(n); } finally { s += 100; } return s; }
  function kept(n) { try { return n.x; } catch (e) { return 0; } }
  var sum = 0, text = [];
  for (var i = 0; i < 10000; i++) {
    sum += add(add, "f");
    sum += answer(i);
    if (i % 1000 === 6) text.push(outer(i));
    sum += both(i) | 0;
    var s = stated(i);
    if (typeof s === "string") text.push(s);
    try { sum += ending(i); } catch (e) { sum += 1; }
    sum += quiet(i & 1 ? { inner: { value: 2 } } : {}) === 2 ? 2 : 0;
    sum += kept(i < 9000 ? { x: 1 } : { y: 1, x: 2 });
  }
  log.push(sum, text.join(","));
  log.push(quiet({}), quiet(null));
  try {
    add(42, "listener");
  } catch (error) {
    var frames = error.stack.split("\n").slice(1).map(function (line) { return line.trim().split(" ")[1]; });
    log.push(error.constructor.name, error.message, frames.indexOf("wrapped") === -1, frames.indexOf("add") !== -1);
  }
  return log.join(" | ");
})();
