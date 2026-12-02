// `f + ""` of a function as its source until something overrides how a function becomes a
// primitive.
var functionPrimitiveResult = (function () {
  var log = [];
  function plain(a, b) { return a + b; }
  function text(f) { return f + ""; }
  var out = "";
  for (var i = 0; i < 20000; i++) out = text(plain);
  log.push(out === "function plain(a, b) { return a + b; }");
  log.push(`${plain}` === out && String(plain) === out && [plain].join() === out);
  var own = function () {};
  own.toString = function () { return "own"; };
  log.push(text(own) === "own");
  var valued = function () {};
  valued.valueOf = function () { return 7; };
  log.push(text(valued) === "7" && `${valued}` === "function () {}");
  var saved = Function.prototype.toString;
  Function.prototype.toString = function () { return "replaced"; };
  log.push(text(plain) === "replaced");
  Function.prototype.toString = saved;
  log.push(text(plain) === out);
  Function.prototype[Symbol.toPrimitive] = function (hint) { return "prim:" + hint; };
  log.push(text(plain) === "prim:default");
  delete Function.prototype[Symbol.toPrimitive];
  Object.prototype[Symbol.toPrimitive] = function () { return "object prim"; };
  log.push(text(plain) === "object prim");
  delete Object.prototype[Symbol.toPrimitive];
  var valueOf = Object.prototype.valueOf;
  Object.prototype.valueOf = function () { return 42; };
  log.push(text(plain) === "42");
  Object.prototype.valueOf = valueOf;
  Function.prototype.valueOf = function () { return "fp valueOf"; };
  log.push(text(plain) === "fp valueOf");
  delete Function.prototype.valueOf;
  log.push(text(plain) === out && text(Math.max) === "function max() { [native code] }");
  var bound = plain.bind(null);
  log.push(text(bound) === "function () { [native code] }");
  return log.every(Boolean) ? "function primitive ok" : "function primitive failed " + JSON.stringify(log);
})();
