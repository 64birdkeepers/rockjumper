// A date's fields read from compiled code, two dates in turn, `setTime` between reads, an invalid
// date and month, year and leap day turns.
var dateFieldsResult = (function () {
  var log = [];
  function fields(d) {
    return [d.getFullYear(), d.getMonth(), d.getDate(), d.getDay(), d.getHours(), d.getMinutes(), d.getSeconds(), d.getMilliseconds()];
  }
  function sum(d) { var f = fields(d), s = 0; for (var i = 0; i < f.length; i++) s = s * 31 + f[i] | 0; return s; }
  var a = new Date(2007, 0, 1, 1, 11, 11, 7), b = new Date(2024, 1, 29, 23, 59, 59, 999);
  var expected = [];
  for (var i = 0; i < 400; i++) expected.push(new Date(a.getTime() + i * 84266956).toString() + new Date(b.getTime() - i * 3600000).toISOString());
  var ok = true, total = 0;
  for (var round = 0; round < 50; round++) {
    var x = new Date(a.getTime()), y = new Date(b.getTime());
    for (var i = 0; i < 400; i++) {
      var fx = fields(x), fy = fields(y);
      var rx = new Date(fx[0], fx[1], fx[2], fx[4], fx[5], fx[6], fx[7]);
      var ry = new Date(fy[0], fy[1], fy[2], fy[4], fy[5], fy[6], fy[7]);
      if (rx.getTime() !== x.getTime() || ry.getTime() !== y.getTime() || fx[3] !== x.getDay()) ok = false;
      total += sum(x) + sum(y);
      x.setTime(x.getTime() + 84266956);
      y.setTime(y.getTime() - 3600000);
    }
  }
  log.push(ok);
  var invalid = new Date(NaN), nans = 0;
  for (var i = 0; i < 2000; i++) if (fields(invalid).every(function (f) { return f !== f; })) nans++;
  log.push(nans === 2000);
  var leap = new Date(2024, 1, 29, 12), seen = 0;
  for (var i = 0; i < 2000; i++) if (leap.getMonth() === 1 && leap.getDate() === 29 && leap.getFullYear() === 2024) seen++;
  log.push(seen === 2000);
  log.push(total === totalOf(a, b));
  function totalOf(a, b) {
    var t = 0;
    for (var round = 0; round < 50; round++) {
      var x = new Date(a.getTime()), y = new Date(b.getTime());
      for (var i = 0; i < 400; i++) {
        t += sumSlow(x) + sumSlow(y);
        x = new Date(x.getTime() + 84266956);
        y = new Date(y.getTime() - 3600000);
      }
    }
    return t;
  }
  function sumSlow(d) {
    var f = [d.getFullYear(), d.getMonth(), d.getDate(), d.getDay(), d.getHours(), d.getMinutes(), d.getSeconds(), d.getMilliseconds()], s = 0;
    for (var i = 0; i < f.length; i++) s = s * 31 + f[i] | 0;
    return s;
  }
  return log.every(Boolean) ? "date fields ok" : "date fields failed " + JSON.stringify(log);
})();
