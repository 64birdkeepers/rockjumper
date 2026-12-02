// Small instructions answered in the chain, computed keys, template substitutions and names given
// to closures.
var out = [];
var sym = Symbol('s');
var keyed = {};
var keys = [0, -0, -1, 1.5, '01', '1', sym, { toString() { return 'obj'; } }];
for (var r = 0; r < 2000; r++) for (var i = 0; i < keys.length; i++) keyed[keys[i]] = (keyed[keys[i]] | 0) + 1;
out.push(Object.keys(keyed).join(',') + '|' + keyed[sym]);
var texts = [];
for (var r = 0; r < 2000; r++) { var t = `${r}:${-0}:${NaN}:${1.25}:${'s'}:${{ toString() { return 'o'; } }}:${r * 0.5}`; if (r === 1999) texts.push(t); }
out.push(texts.join(''));
var named = [];
for (var r = 0; r < 2000; r++) {
  const arrow = () => r;
  const plain = function () {};
  const klass = class {};
  const holder = { method() {}, ['comp' + (r & 1)]: () => 0, get g() { return 1; } };
  if (r === 1999) named.push(arrow.name, plain.name, klass.name, holder.method.name, holder.comp1.name, Object.getOwnPropertyDescriptor(holder, 'g').get.name);
}
var renamed = function () {}; Object.defineProperty(renamed, 'name', { value: 'fixed' }); const keep = renamed;
out.push(named.join(','), keep.name);
var total = 0;
for (var r = 0; r < 2000; r++) {
  var [a, , b, ...rest] = [r, 1, 2, 3, 4];
  var { x, ...others } = { x: r, y: 1, z: 2 };
  var lit = [a, b, , rest.length, x, Object.keys(others).length, ...rest, r & 1 ? 'odd' : 'even'];
  total += lit.length + lit[0] + (lit[2] === undefined ? 1 : 0);
}
out.push(total);
var smallInstructionsResult = out.join(' ');
