// `test` and `exec` on untouched expressions promised by dependencies, then touched while the body
// runs.
function regexpUntouched(last) {
  var out = [];
  var words = [];
  for (var i = 0; i < 400; i++) words.push(i % 3 ? 'gamma' + i : 'xg' + i);

  function count(re, list) {
    var n = 0;
    for (var i = 0; i < list.length; i++) if (re.test(list[i])) n++;
    return n;
  }
  out.push(count(/^ga/, words), count(/^GA/i, words), count(/9$/, words));

  // `exec`'s result made by the same path, the groups, the index, the input, the statics.
  function groups(re, list) {
    var sum = 0, last = null;
    for (var i = 0; i < list.length; i++) {
      var m = re.exec(list[i]);
      if (m !== null) {
        sum += m.index + m[1].length + (m[2] === undefined ? 100 : m[2].length);
        last = m;
      }
    }
    return sum + ':' + last[0] + ':' + last.input + ':' + RegExp.$1 + ':' + RegExp.lastMatch;
  }
  out.push(groups(/(m+)(a\d)?/, words));

  // A global expression swept along one subject, its `lastIndex` made a string at turn 250.
  function sweep(re, text) {
    var sum = 0, tail = [];
    for (var i = 0; i < 400; i++) {
      if (i === 250) re.lastIndex = '3';
      var hit = re.test(text);
      sum += hit ? re.lastIndex : 1000;
      if (i >= 380) tail.push(hit ? re.lastIndex : '-');
    }
    return sum + ':' + tail.join(' ');
  }
  out.push(sweep(/a/g, 'banana bandana'));

  // A subject that is no string, and one whose conversion runs a program.
  function subjects(re) {
    var n = 0, converted = 0;
    var odd = { toString: function () { converted++; return 'gaze'; } };
    for (var i = 0; i < 300; i++) {
      if (re.test(i % 5 === 0 ? odd : i % 7 === 0 ? 12 : 'gap')) n++;
    }
    return n + '/' + converted;
  }
  out.push(subjects(/^ga/));

  // Seven callees no call site writes out in place, the last of which runs `change` at its turn
  // `at`, from inside a compiled loop, which learns of it only by its dependencies.
  var turn = 0, at = -1, change = null;
  var callees = [
    function () { turn += 1; }, function () { turn += 2; turn -= 1; }, function () { turn += 3; turn -= 2; },
    function () { turn += 4; turn -= 3; }, function () { turn += 5; turn -= 4; }, function () { turn += 6; turn -= 5; },
    function () { turn += 1; if (turn === at) change(); },
  ];

  // An own `exec` given to the expression, a new layout for it.
  function ownInside(re, list) {
    var n = 0;
    for (var i = 0; i < list.length; i++) {
      callees[i % 7]();
      if (re.test(list[i])) n++;
    }
    return n;
  }
  var own = /^ga/;
  turn = 0; at = 252; change = function () { own.exec = function () { return {}; }; };
  out.push(ownInside(own, words));

  // The prototype grown, a new layout for it, `test` the same.
  function grownInside(re, list) {
    var n = 0;
    for (var i = 0; i < list.length; i++) {
      callees[i % 7]();
      if (re.test(list[i])) n++;
    }
    return n;
  }
  // `exec` replaced, `test` calls the new one from then on, and so does a body compiled before.
  var original = RegExp.prototype.exec;
  var calls = 0;
  function replacedInside(re, list) {
    var n = 0;
    for (var i = 0; i < list.length; i++) {
      callees[i % 7]();
      if (re.test(list[i])) n++;
    }
    return n;
  }
  // Long enough a loop to be compiled well before the change.
  var many = [];
  for (var i = 0; i < 1200; i++) many.push(words[i % 400]);
  turn = 0;
  at = 1050;
  if (last === 'grown') {
    change = function () { RegExp.prototype.extra = turn; };
    out.push(grownInside(/^ga/, many), RegExp.prototype.extra, count(/^ga/, words));
    delete RegExp.prototype.extra;
  } else {
    change = function () { RegExp.prototype.exec = function (s) { calls++; return s.length > 6 ? {} : null; }; };
    out.push(replacedInside(/^ga/, many) + '/' + calls, count(/^ga/, words) + '/' + calls);
    RegExp.prototype.exec = original;
  }
  out.push(count(/^ga/, words), groups(/(m+)(a\d)?/, words));
  return out.join(' | ');
}
