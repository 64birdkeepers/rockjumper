// A local holding typed arrays of changing kinds, compiled for both and asking the engine when
// neither run answers.
function readFirst(input) {
    var view = input;
    return view[0];
}
function sumOf(input) {
    var view = input;
    var sum = 0;
    for (var i = 0; i < view.length; i++) sum += view[i];
    return sum;
}

// Each pair gets functions of its own, so that a site settles on one kind before it meets the
// other rather than going megamorphic at once.
function pair(name, warm, then) {
    var first = 0, second = 0;
    for (var i = 0; i < 1200; i++) { first += readFirst(warm); second += sumOf(warm); }
    var out = name + ':';
    for (var j = 0; j < 4; j++) out += ' ' + readFirst(then) + '/' + sumOf(then);
    return out;
}

var lines = [];
lines.push(pair('u32->f64', new Uint32Array([111, 222, 333]), new Float64Array([0.5, 1.5, -2.75])));
lines.push(pair('i32->f64', new Int32Array([-7, 8, -9]), new Float64Array([100.25, 200.5, 300.75])));
lines.push(pair('u8->f32', new Uint8Array([1, 2, 3]), new Float32Array([0.5, -1.25, 2.5])));
lines.push(pair('f64->f64', new Float64Array([1, 2, 3]), new Float64Array([7.5, 8.5, 9.5])));
lines.push(pair('i16->plain', new Int16Array([-300, 400, -500]), [0.25, 1.75, -2.5]));
lines.push(pair('plain->f64', [1, 2, 3], new Float64Array([0.125, 4.5, 9.75])));
// And the edges the round trip has to get right whatever register it uses.
lines.push(pair('edges', new Uint32Array([1, 2, 3]), new Float64Array([1e30, -0, 0.1])));
lines.push(pair('through-subarray', new Uint32Array([4, 5, 6]), new Float64Array([3.25, 6.5, 12.75]).subarray(0)));
print('typed-array-kinds ' + lines.join(' | '));
