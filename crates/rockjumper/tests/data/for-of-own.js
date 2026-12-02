// `for…of` over the program's own iterators in compiled code, fresh and reused results, getter
// fields and answers that change.
var forOfOwnResult = (function () {
  var log = [];
  function Tok(n) { this.n = n; this.pos = 0; }
  Tok.prototype.getToken = function () { this.pos++; return this.pos > this.n ? { type: 0, start: -1 } : { type: 1, start: this.pos }; };
  Tok.prototype[Symbol.iterator] = function () {
    var self = this;
    return { next: function () { var token = self.getToken(); return { done: token.type === 0, value: token }; } };
  };
  function fresh(n) { var s = 0; for (var t of new Tok(n)) s += t.start; return s; }
  function reused(n) {
    var i = 0, held = { value: 0, done: false };
    var it = { [Symbol.iterator]() { return this; }, next() { held.value = i; held.done = i++ >= n; return held; } };
    var s = 0; for (var v of it) s += v; return s;
  }
  function getters(n) {
    var i = 0, order = "";
    var it = { [Symbol.iterator]() { return this; }, next() { i++; return { get done() { order += "d"; return i > n; }, get value() { order += "v"; return i; } }; } };
    var s = 0; for (var v of it) s += v; return s + order;
  }
  function turning(n, at) {
    var i = 0;
    var it = { [Symbol.iterator]() { return this; }, next() { i++; return { done: i > n, value: i < at ? i : "s" + i }; } };
    var s = ""; for (var v of it) s = typeof v === "string" ? s + v : s; return s;
  }
  function closes(mode) {
    var calls = 0;
    var it = { [Symbol.iterator]() { return this; }, next() { calls++; return { done: false, value: calls }; }, return() { log.push("closed " + mode); return {}; } };
    try {
      for (var v of it) {
        if (v === 3) {
          if (mode === "break") break;
          throw new Error("body");
        }
      }
    } catch (e) { log.push("caught " + e.message); }
    return calls;
  }
  function failing(kind) {
    var it = { [Symbol.iterator]() { return this; }, next() { if (kind === "throw") throw new Error("next"); return 7; }, return() { log.push("wrongly closed"); return {}; } };
    try { for (var v of it) {} } catch (e) { return e.constructor.name + ":" + (e.message === "next" ? "next" : "result"); }
    return "none";
  }
  function replaced() {
    var i = 0;
    var it = { [Symbol.iterator]() { return this; }, next() { i++; return { done: i > 3, value: i }; } };
    var s = 0; for (var v of it) { s += v; it.next = function () { return { done: true, value: 0 }; }; } return s;
  }
  function nested(n) { var s = 0; for (var a of new Tok(n)) for (var b of new Tok(a.start)) { if (b.start === 2) continue; s += b.start; } return s; }
  var seen;
  for (var round = 0; round < 3000; round++) {
    log.length = 0;
    seen = [fresh(5), reused(4), getters(2), turning(6, round > 2000 ? 3 : 100), closes("break"), closes("throw"), failing("throw"), failing("value"), replaced(), nested(4), log.join("|")];
  }
  var wanted = JSON.stringify([15, 6, "3dvdvd", "s3s4s5s6", 3, 3, "Error:next", "TypeError:result", 6, 14, "closed break|closed throw|caught body"]);
  return JSON.stringify(seen) === wanted ? "for of own ok" : "for of own failed " + JSON.stringify(seen);
})();
