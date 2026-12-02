// Names added by `o[k] = v` and learned by the shared table, prototype-less records, symbols,
// setters gained later, read-only and frozen objects.
'use strict';
var out = [];
var keys = ['object', 'ssfi', 'lockSsfi', 'message', 'negate', 'deep'], sym = Symbol('s'), total = 0;
for (var round = 0; round < 200; round++) {
  var flags = Object.create(null);
  for (var k = 0; k < keys.length; k++) flags[keys[(k + round) % keys.length]] = k;
  flags[sym] = round;
  total += Object.keys(flags).length + flags[keys[round % keys.length]] + flags[sym];
}
out.push(total);
var proto = {}, made = [];
for (var round = 0; round < 60; round++) {
  if (round === 30) Object.defineProperty(proto, 'late', { set: function (v) { made.push('setter ' + v); }, configurable: true });
  var o = Object.create(proto);
  o['late'] = round;
  made.push(Object.prototype.hasOwnProperty.call(o, 'late'));
}
out.push(made.slice(28, 33).join(','));
var fixedProto = Object.create(null);
Object.defineProperty(fixedProto, 'ro', { value: 1, writable: false });
var refused = 0;
for (var round = 0; round < 20; round++) { var r = Object.create(fixedProto); try { r['ro'] = 2; } catch (e) { refused++; } }
out.push(refused);
var frozen = Object.freeze({ a: 1 }), sealed = Object.preventExtensions({ b: 1 }), errors = 0;
for (var round = 0; round < 20; round++) { try { frozen['c' + (round % 2)] = 1; } catch (e) { errors++; } try { sealed['d'] = 1; } catch (e) { errors++; } }
out.push(errors, Object.keys(frozen).length, Object.keys(sealed).length);
var keyedAdditionsResult = out.join(' ');
