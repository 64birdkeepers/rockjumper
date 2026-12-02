// `arguments[i]` past and within the mapped parameters of sloppy functions in compiled code,
// assignments seen and short calls reading nothing.
var argumentsPastMappedResult = (function () {
  var log = [];
  function rest(t) { var e = arguments.length - 1, out = Array(e); for (var r = 0; r < e; r++) out[r] = arguments[r + 1]; return t + ":" + out.join(","); }
  var ok = true;
  for (var i = 0; i < 20000; i++) ok = ok && rest("x", i, i + 1, "z") === "x:" + i + "," + (i + 1) + ",z";
  log.push(ok, rest("only") === "only:");
  // The parameter assigned, the mapped element follows it, the ones past it do not move.
  function assigned(a, b) { a = "A"; var s = ""; for (var i = 0; i < arguments.length; i++) s += arguments[i]; return s; }
  var ok2 = true;
  for (var i = 0; i < 20000; i++) ok2 = ok2 && assigned(1, 2, 3) === "A23";
  log.push(ok2, assigned(1) === "A");
  // A step past a parameter that is the whole of the call, nothing past the count is read.
  function second(t) { var r = 0; return arguments[r + 1]; }
  var ok3 = true;
  for (var i = 0; i < 20000; i++) ok3 = ok3 && second(1, i) === i && second(1) === undefined;
  log.push(ok3);
  // The index stops being an integer partway, the object answers.
  function at(t, k) { var r = k; return arguments[r + 1]; }
  var ok4 = true;
  for (var i = 0; i < 20000; i++) ok4 = ok4 && at(0, i % 2 ? 0 : 0, "v") === (i % 2 ? 0 : 0);
  log.push(ok4, at(0, 0.5, "v") === undefined, at(0, 1, "v") === "v");
  // Fewer arguments than parameters, no word past the count is read, whatever the index.
  function short(a, b) { return arguments[2]; }
  var ok5 = true;
  for (var i = 0; i < 20000; i++) ok5 = ok5 && short() === undefined && short(1) === undefined;
  log.push(ok5, short(1, 2, 3) === 3);
  var held = { at: 2 };
  function shortAt(a, b) { var i = held.at; return arguments[i]; }
  function shortSet(a, b) { a = 7; var i = held.at; return arguments[i]; }
  var ok6 = true;
  for (var i = 0; i < 20000; i++) ok6 = ok6 && shortAt() === undefined && shortSet() === undefined;
  for (var at = 0; at < 48; at++) {
    held.at = at;
    ok6 = ok6 && shortAt() === undefined && shortAt(5) === (at === 0 ? 5 : undefined);
    ok6 = ok6 && shortSet(5) === (at === 0 ? 7 : undefined);
  }
  log.push(ok6);
  return log.every(Boolean) ? "arguments past mapped ok" : "arguments past mapped failed " + JSON.stringify(log);
})();
