// Getters and setters the interpreter calls in its dispatch chain, per instance, inherited, with
// `new.target` inside, and their answers kept or dropped.
var accessorCallsResult = (function () {
    'use strict';
    var out = [];
    var log = function (x) { out.push(String(x)); };
    function observable(target, key, box) {
        Object.defineProperty(target, key, {
            get() { box.reads++; return box.value; },
            set(v) { box.writes++; box.value = v; return 'ignored'; },
            configurable: true, enumerable: true,
        });
    }
    var boxes = [], objs = [];
    for (var i = 0; i < 40; i++) { var o = {}; var b = { value: i, reads: 0, writes: 0 }; if (i % 3) o['p' + i] = i; observable(o, 'x', b); boxes.push(b); objs.push(o); }
    var total = 0, exprs = 0;
    for (var r = 0; r < 50; r++) {
        for (var j = 0; j < objs.length; j++) {
            var ob = objs[j];
            var e = (ob.x = ob.x + 1);
            exprs += e;
            ob.x = ob.x * 1;
            total += ob.x;
        }
    }
    log(total); log(exprs); log(boxes.reduce(function (s, b) { return s + b.reads + b.writes; }, 0));
    class P { constructor() { this._v = 1; } get v() { return this._v; } set v(x) { this._v = x * 2; return 99; } }
    class Q extends P {}
    var acc = 0;
    for (var k = 0; k < 200; k++) { var p = k & 1 ? new P() : new Q(); var rv = (p.v = k); acc += rv + p.v; }
    log(acc);
    var nt = {};
    Object.defineProperty(nt, 't', {
        set(v) { log('set ' + (new.target === undefined) + ' ' + eval('new.target === undefined') + ' ' + (() => new.target === undefined)()); },
        get() { return 'get ' + (new.target === undefined); },
    });
    for (var m = 0; m < 3; m++) { nt.t = m; log(nt.t); }
    var thrower = { set bad(v) { throw new Error('no ' + v); } };
    for (var n = 0; n < 3; n++) { try { thrower.bad = n; log('not thrown'); } catch (err) { log(err.message); } }
    log((function () { try { return (thrower.bad = 7); } catch (err) { return 'caught ' + err.message; } })());
    var kinds = {};
    Object.defineProperty(kinds, 'b', { set: function (v) { log('bound ' + v + ' ' + this.tag); return 5; }.bind({ tag: 'T' }) });
    Object.defineProperty(kinds, 'n', { set: Math.max });
    Object.defineProperty(kinds, 'a', { set: async function (v) { await null; } });
    Object.defineProperty(kinds, 'g', { set: function* (v) { log('never ' + v); } });
    Object.defineProperty(kinds, 'c', { set: class C {} });
    for (var q = 0; q < 3; q++) {
        log((kinds.b = q)); log((kinds.n = q)); log((kinds.a = q)); log((kinds.g = q));
        try { kinds.c = q; } catch (err) { log(err.constructor.name); }
    }
    var hot = { set s(count) { var t = 0; for (var i = 0; i < count; i++) t += i; this.last = t; return -1; } };
    var hs = 0;
    for (var h = 0; h < 5; h++) { hs += (hot.s = 20000 + h); hs += hot.last; }
    log(hs);
    var ro = { get only() { return 1; } };
    try { ro.only = 2; log('no error'); } catch (err) { log(err.constructor.name); }
    var target = {};
    var proxied = Object.create(new Proxy(target, { set(t, key, v) { log('trap ' + key + ' ' + v); return true; } }));
    proxied.z = 3; log(Object.keys(target).length);
    var gs = 0;
    for (var g = 0; g < 20; g++) for (var s = 0; s < objs.length; s++) { gs += objs[s].x; var f = objs[s].x; gs += f; }
    log(gs);
    var chain = { set a(v) { this.b = v + 1; }, set b(v) { this._b = v * 10; }, get c() { return this.d + 1; }, get d() { return this._b; } };
    for (var c = 0; c < 3; c++) { chain.a = c; log(chain.c); }
    var got = out.join(' ');
    var want = '90000 90000 10000 59700 set true true true get true set true true true get true set true true true get true no 0 no 1 no 2 caught no 7 bound 0 T 0 0 0 0 TypeError bound 1 T 1 1 1 1 TypeError bound 2 T 2 2 2 2 TypeError 1000250020 TypeError trap z 3 0 111200 11 21 31';
    return got === want ? 'accessor calls ok' : 'accessor calls wrong: ' + got;
})();
