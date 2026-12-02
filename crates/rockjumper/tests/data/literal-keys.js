// Polymorphic keyed sites whose key is `undefined`, `null`, `true` or `false`, each read as the
// name its text spells.
function literalGet(o, k) { return o[k]; }
function literalPut(o, k, v) { o[k] = v; }
function literalIn(o, k) { return k in o; }
function literalOwn(o, k) { return Object.prototype.hasOwnProperty.call(o, k); }
var literalKeysResult = (function () {
    var keys = [undefined, null, true, false];
    var names = ['undefined', 'null', 'true', 'false'];
    var heir = Object.create({ undefined: 'u', null: 'n', true: 't', false: 'f' });
    var objects = [{}, { a: 1 }, { b: 2 }, { c: 3 }, { d: 4 }, { e: 5 }, heir];
    var absent = 0, read = 0, present = 0, inherited = '', named = 0;
    for (var round = 0; round < 400; round++) {
        for (var i = 0; i < objects.length; i++) {
            var o = objects[i];
            for (var j = 0; j < 4; j++) {
                var k = keys[j];
                if (round === 0) {
                    if (o === heir) inherited += literalGet(o, k) + (literalIn(o, k) ? '+' : '-') + (literalOwn(o, k) ? '+' : '-');
                    else if (literalGet(o, k) === undefined && !literalIn(o, k) && !literalOwn(o, k)) absent++;
                }
                literalPut(o, k, round * 10 + j);
                read += literalGet(o, k);
                if (literalIn(o, k) && literalOwn(o, k)) present++;
                // The name written out reads the same slot, and the other way about.
                if (literalGet(o, names[j]) === round * 10 + j) named++;
                literalPut(o, names[j], -1);
                if (literalGet(o, k) === -1) named++;
            }
            // Neither a string, a symbol nor a number is taken for one of the four.
            if (literalGet(o, 'x') !== undefined || literalGet(o, 3) !== undefined || literalGet(o, Symbol.iterator) !== undefined || literalGet(o, 0.5) !== undefined) throw new Error('others');
        }
    }
    return [absent, read, present, inherited, named].join(' ');
})();
