// `f.call(t, …)` at a site calling many `f`, taken apart by the call's way in, in every shape.
function functionCallGeneric() {
    function Type(check) {
        const self = this;
        this.check = function (value, deep) { return check.call(self, value, deep); };
        this.k = 0;
    }
    const types = [];
    for (let i = 0; i < 24; i++) {
        const k = i;
        types.push(new Type(function (value, deep) { return (value + k + this.k) | (deep ? 0 : 0); }));
    }
    let sum = 0;
    for (let r = 0; r < 3000; r++) for (const type of types) sum += type.check(r, false);
    const fs = [
        function () { return arguments.length + ':' + (this === globalThis ? 'global' : typeof this); },
        function (a) { 'use strict'; return arguments.length + ':' + typeof this + ':' + a; },
        function (a, b, c) { return [a, b, c, arguments.length].join(); },
    ];
    let shapes = '';
    for (let n = 0; n < 3000; n++) {
        const out = [];
        for (const f of fs) out.push([f.call(), f.call(5), f.call(null, 1, 2, 3, 4)].join('|'));
        shapes = out.join(' / ');
    }
    let twice = 0;
    const add = function (x) { return this.base + x; };
    for (let n = 0; n < 3000; n++) twice = Function.prototype.call.call(add, { base: 40 }, 2);
    let thrown = 'none';
    const fake = { call: Function.prototype.call };
    for (let n = 0; n < 3000; n++) {
        try { fake.call(1); } catch (error) { thrown = error.constructor.name; }
    }
    const answer = [sum, shapes, twice, thrown].join(' # ');
    // The expected answer.
    const expected = '108792000 # 0:global|0:object|4:global / 0:undefined:undefined|0:number:undefined|4:object:1 / ,,,0|,,,0|1,2,3,4 # 42 # TypeError';
    return answer === expected ? 'function call ok' : answer;
}
const functionCallGenericResult = functionCallGeneric();
