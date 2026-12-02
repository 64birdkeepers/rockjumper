// `key in object` with a variable key from compiled code, the shared table probed and the engine's
// `in` for everything else.
var inKeyedResult = (function () {
  var out = [];
  function has(key, object) { return key in object; }
  function b(x) { return x ? 1 : 0; }
  var sym = Symbol('s'), tag = Symbol.toStringTag;
  var proto = { inherited: 1, get getter() { return 1; } };
  proto[sym] = 1;
  var plain = Object.create(proto);
  plain.a = 1;
  Object.defineProperty(plain, 'own', { get: function () { return 2; }, enumerable: true });
  var bare = Object.create(null);
  bare.a = 1;
  var array = [1, , 3];
  var cases = [
    ['a', plain], ['inherited', plain], ['getter', plain], ['own', plain], ['missing', plain], [sym, plain], [tag, plain],
    ['a', bare], ['b', bare], ['toString', bare],
    [0, array], [1, array], ['2', array], ['length', array], ['push', array], ['1.5', array],
    [tag, new Map()], [tag, Promise.resolve()], ['size', new Map()], ['prototype', function () {}], ['x', Object(5)],
  ];
  var seen = '';
  for (var round = 0; round < 300; round++) {
    var row = '';
    for (var i = 0; i < cases.length; i++) row += b(has(cases[i][0], cases[i][1]));
    if (round === 0 || round === 299) seen += row + ' ';
  }
  out.push(seen);

  // The prototype gains, then loses, a name the loop asks of an object without it.
  var parent = {};
  var child = Object.create(parent);
  child.mine = 1;
  var names = ['mine', 'theirs'];
  var trail = '';
  for (var round = 0; round < 400; round++) {
    if (round === 100) parent.theirs = 1;
    if (round === 200) delete parent.theirs;
    if (round === 300) Object.setPrototypeOf(parent, { theirs: 2 });
    var r = '' + b(has(names[0], child)) + b(has(names[1], child));
    if (round % 50 === 0 || round % 100 === 99) trail += r + ',';
  }
  out.push(trail);

  // A proxy answers for itself, its trap called each time.
  var traps = 0;
  var proxy = new Proxy({ a: 1 }, { has: function (target, key) { traps++; return key in target; } });
  var proxied = '';
  for (var round = 0; round < 300; round++) {
    var r = has(round % 2 ? 'a' : 'zz', round % 3 ? plain : proxy);
    if (round >= 294) proxied += b(r);
  }
  out.push(proxied + ':' + traps);

  // A primitive on the right is a `TypeError`, and a key that is an object is converted first.
  var log = [];
  var key = { toString: function () { log.push('key'); return 'a'; } };
  var thrown = 0;
  for (var round = 0; round < 300; round++) {
    try {
      var r = has(round % 10 === 9 ? key : 'a', round % 100 === 99 ? 'text' : plain);
      if (round >= 297) log.push(b(r));
    } catch (error) {
      thrown++;
      log.push(error.constructor.name);
    }
  }
  out.push(thrown + ' ' + log.length + ' ' + log.slice(-6).join(','));

  // Strings that spell a name without being the one the layout holds.
  var pa = 'a';
  var spelled = { ab: 1 };
  var keys = ['ab', pa + 'b', 'xab'.slice(1), String.fromCharCode(97, 98), 'a' + pa, 'b' + pa];
  var forwarded = '';
  for (var round = 0; round < 300; round++) {
    var r = has(keys[round % keys.length], spelled);
    if (round >= 294) forwarded += b(r);
  }
  out.push(forwarded);

  // A utility library's `baseIsMatch` and `baseGetTag`.
  function baseIsMatch(object, source) {
    var props = Object.keys(source);
    var n = Object(object);
    for (var i = props.length; i--;) if (!(props[i] in n)) return false;
    return true;
  }
  function baseGetTag(value) { return value == null ? 'nil' : tag in Object(value) ? 'tagged' : 'plain'; }
  var nodes = [{ type: 'Identifier', name: 'x' }, { type: 'Literal', value: 1 }, { type: 'Identifier', name: 'y', extra: 1 }, new Map(), 'text', 7];
  var matches = 0, tags = '';
  for (var round = 0; round < 600; round++) {
    var node = nodes[round % nodes.length];
    if (baseIsMatch(node, { type: 'Identifier', name: 'q' })) matches++;
    var t = baseGetTag(node);
    if (round >= 594) tags += t + ',';
  }
  out.push(matches + ' ' + tags);
  return out.join(' | ');
})();
