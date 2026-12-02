// `Reflect.apply`, `f.apply` and `f(...list)` compiled, a dense plain array passed as it is. Holes,
// array-likes, proxies, a changed iterator, a replaced `apply` and huge lists keep their own paths.
var applyListFastResult = (function () {
    var out = [];
    var RA = Reflect.apply;
    function show() {
        var s = arguments.length + ':';
        for (var i = 0; i < arguments.length; i++) s += (i ? ',' : '') + String(arguments[i]);
        return s;
    }
    function who() { 'use strict'; return this === undefined ? 'u' : typeof this === 'object' && this !== null ? 'o' + this.id : String(this); }
    function sloppy() { return this === globalThis ? 'g' : typeof this; }
    // What a call answered, or what it threw, which is the same text wherever it is made.
    function rec(call) {
        try { return String(call()); } catch (e) { return e.constructor.name + ': ' + e.message; }
    }
    // The same where only the kind of error is the same, a callee's name is what the source says.
    function kind(call) {
        try { return String(call()); } catch (e) { return e.constructor.name; }
    }
    function mix(acc, text) { return (acc * 31 + text.length + text.charCodeAt(text.length - 1)) % 1000000007; }

    // A rest parameter forwarded as node's own library forwards it, to every one of the three, with
    // the counts either side of what compiled code passes in place.
    function wrapReflect(fn) { 'use strict'; return function (...args) { return RA(fn, this, args); }; }
    function wrapApply(fn) { 'use strict'; return function (...args) { return fn.apply(this, args); }; }
    function wrapSpread(fn) { return function (...args) { return fn(...args); }; }
    function withRest(fn, context = undefined, thisArg, ...args) { return RA(fn, thisArg, args); }
    function withLeading(a, b, ...rest) { return show.apply(null, rest) + '|' + Reflect.apply(show, null, rest) + '|' + show(...rest); }
    var wr = wrapReflect(show), wa = wrapApply(show), ws = wrapSpread(show);
    var wrThis = wrapReflect(who), waThis = wrapApply(who), wrSloppy = wrapReflect(sloppy);
    var owner = { id: 7 };
    var acc = 0, widths = [0, 1, 2, 3, 15, 16, 17, 40];
    for (var round = 0; round < 2500; round++) {
        var n = widths[round % widths.length], list = [];
        for (var i = 0; i < n; i++) list.push(round % 3 === 0 ? i + 0.5 : round % 3 === 1 ? i : 's' + i);
        var a = wr.apply(null, list), b = wa.apply(null, list), c = ws.apply(null, list);
        if (a !== b || a !== c) return 'forwarded differently: ' + a + ' ' + b + ' ' + c;
        acc = mix(acc, a);
        var d = withRest(show, 'ignored', null, ...list);
        if (d !== a) return 'withRest differs: ' + d + ' against ' + a;
        acc = mix(acc, withLeading(1, 2, ...list));
        if (wrThis.call(owner) !== 'o7' || waThis.call(owner) !== 'o7' || wrThis.call(5) !== '5') return 'this not forwarded';
        if (wrSloppy.call(undefined) !== 'g' || wrSloppy.call(3) !== 'object') return 'sloppy this not coerced';
    }
    out.push('forwarded', acc);

    // A list that is a packed array, then one that has a hole, and one the prototype fills.
    function viaReflect(list) { return RA(show, null, list); }
    function viaApply(list) { return show.apply(null, list); }
    function viaSpread(list) { return show(...list); }
    function allThree(list) { return [viaReflect(list), viaApply(list), viaSpread(list)].join(' '); }
    function holes() {
        var seen = [];
        for (var round = 0; round < 2500; round++) {
            var s = allThree([1, 2, 3]);
            if (round === 0 || round === 2499) seen.push(s);
        }
        seen.push(allThree([1, , 3]), allThree([, 1]), allThree([1, ,]), allThree(new Array(3)), allThree([]));
        seen.push(allThree([1.5, , 2.5]), allThree(['a', , 'c']));
        Array.prototype[1] = 'p';
        seen.push(allThree([1, , 3]), allThree([1, 2, 3]));
        delete Array.prototype[1];
        seen.push(allThree([1, , 3]));
        return seen.join(' / ');
    }
    out.push(holes());

    // An array like object is read by index. A string, a number and `undefined` are refused as
    // `apply` refuses them, and only `apply` takes `null` or `undefined` for no arguments.
    function likes() {
        var seen = [], getterRan = 0;
        var like = { length: 2, 0: 'a', 1: 'b' };
        var getters = { length: 2, get 0() { getterRan++; return 'g'; }, 1: 'b' };
        var longer = { length: '3', 0: 1, 2: 3 };
        for (var round = 0; round < 2500; round++) {
            var r = viaReflect(like), p = viaApply(like);
            if (round === 2499) seen.push(r, p);
        }
        seen.push(viaReflect(getters), viaApply(getters), getterRan);
        seen.push(viaReflect(longer), viaApply(longer), viaReflect(new Int8Array([4, 5])), viaApply(new Uint16Array(3)));
        seen.push(rec(function () { return viaSpread(like); }), rec(function () { return viaSpread(new Int8Array([4, 5])); }));
        function args() { return viaApply(arguments) + ' ' + viaReflect(arguments); }
        seen.push(args(1, 2, 3), args());
        function sloppyArgs(x) { x = 'changed'; return viaApply(arguments) + ' ' + viaReflect(arguments) + ' ' + viaSpread(arguments); }
        seen.push(sloppyArgs('first', 'second'));
        seen.push(rec(function () { return viaReflect('ab'); }), rec(function () { return viaApply('ab'); }), rec(function () { return viaReflect(5); }));
        seen.push(rec(function () { return viaReflect(undefined); }), rec(function () { return viaApply(undefined); }));
        seen.push(rec(function () { return viaReflect(null); }), rec(function () { return viaApply(null); }));
        seen.push(rec(function () { return viaSpread(undefined); }), rec(function () { return viaSpread(5); }));
        seen.push(rec(function () { return viaReflect(); }), rec(function () { return viaApply(); }));
        seen.push(rec(function () { return RA(5, null, []); }), rec(function () { return RA({}, null, [1]); }));
        seen.push(rec(function () { return show.apply.call(5, null, []); }));
        seen.push(kind(function () { var f = 5; return f(...[1]); }));
        class K { constructor() { this.k = 1; } }
        seen.push(rec(function () { return RA(K, null, [1]); }), rec(function () { return K.apply(null, [1]); }), rec(function () { return K(...[1]); }));
        seen.push(RA(String, null, [12]), RA(Math.max, null, [1, 9, 3]), RA(Array, null, [3]).length, RA(Object, null, ['s']) instanceof String);
        seen.push(RA(show.bind(null, 'b'), null, [1, 2]), RA(function () { return arguments.length; }, null, new Array(20).fill(0)));
        return seen.join(' / ');
    }
    out.push(likes());

    // A proxy of an array is read through its traps in the order each of the three reads it, and
    // a proxy that is the callee is called through its own trap.
    function proxies() {
        var seen = [], log = [];
        var traps = { get: function (t, k, r) { log.push(String(k)); return Reflect.get(t, k, r); } };
        var proxy = new Proxy([1, 2, 3], traps);
        for (var round = 0; round < 2500; round++) {
            var plain = allThree([4, 5]);
            if (round === 2499) seen.push(plain);
        }
        log.length = 0;
        seen.push(viaReflect(proxy), log.join(','));
        log.length = 0;
        seen.push(viaApply(proxy), log.join(','));
        log.length = 0;
        seen.push(viaSpread(proxy), log.join(','));
        var callee = new Proxy(show, { apply: function (t, self, args) { return 'trap:' + args.length + ':' + (self === null); } });
        function callProxy(list) { return RA(callee, null, list) + ' ' + callee.apply(null, list) + ' ' + callee(...list); }
        for (var round = 0; round < 2500; round++) callProxy([1, 2]);
        seen.push(callProxy([1, 2, 3]));
        var revoked = Proxy.revocable([1], {});
        revoked.revoke();
        seen.push(rec(function () { return viaReflect(revoked.proxy); }), rec(function () { return viaApply(revoked.proxy); }), rec(function () { return viaSpread(revoked.proxy); }));
        var lengthLie = new Proxy([1, 2], { get: function (t, k, r) { return k === 'length' ? 3 : Reflect.get(t, k, r); } });
        seen.push(viaReflect(lengthLie), viaApply(lengthLie));
        return seen.join(' / ');
    }
    out.push(proxies());

    // A spread uses the array's iterator, whatever it has become, and the other two never do.
    function iterators() {
        var seen = [];
        for (var round = 0; round < 2500; round++) viaSpread([1, 2, 3]);
        var saved = Array.prototype[Symbol.iterator];
        Array.prototype[Symbol.iterator] = function* () { yield 'x'; yield 'y'; };
        seen.push(allThree([1, 2, 3]));
        Array.prototype[Symbol.iterator] = saved;
        seen.push(allThree([1, 2, 3]));
        var proto = Object.getPrototypeOf([][Symbol.iterator]());
        var next = proto.next;
        proto.next = function () { var r = next.call(this); if (!r.done) r.value = r.value * 10; return r; };
        seen.push(allThree([1, 2, 3]));
        proto.next = next;
        seen.push(allThree([1, 2, 3]));
        var own = [1, 2];
        own[Symbol.iterator] = function* () { yield 9; };
        seen.push(allThree(own));
        class Sub extends Array {}
        var sub = Sub.from([1, 2, 3]);
        seen.push(allThree(sub));
        class Odd extends Array { *[Symbol.iterator]() { yield 'odd'; } }
        seen.push(allThree(Odd.from([1, 2, 3])));
        var set = new Set([5, 6]), map = new Map([[1, 2]]);
        seen.push(viaSpread(set), viaSpread(map), viaSpread('héé'), viaSpread(function* () { yield 1; yield 2; }()));
        // A site that has spread arrays and sets both, which compiled code leaves to the engine.
        function viaMixed(x) { return show(...x); }
        for (var round = 0; round < 2500; round++) viaMixed(round % 2 ? [round, 1] : new Set([round, 2]));
        seen.push(viaMixed([1, 2, 3]), viaMixed(new Set([4, 5])), viaMixed('ab'), viaMixed(function* () { yield 7; }()));
        var order = [];
        var iterable = { [Symbol.iterator]() { order.push('iterate'); return [1, 2][Symbol.iterator](); } };
        function callee() { order.push('call'); return arguments.length; }
        function spreadOrder(f, x) { return f(...x); }
        order.push(spreadOrder(callee, iterable));
        seen.push(order.join(','));
        seen.push(kind(function () { return spreadOrder(undefined, iterable); }), order.join(','));
        order.length = 0;
        seen.push(rec(function () { return spreadOrder(undefined, 5); }), order.join(','));
        return seen.join(' / ');
    }
    out.push(iterators());

    // A spread in a body that catches what the spread or the call throws, in one of a method and in
    // one of `arguments`, nested, and the callee throwing out of it.
    function caught() {
        var seen = [];
        function guard(f, x) { try { return f(...x); } catch (e) { return 'caught ' + e.constructor.name; } finally { seen.push('f'); } }
        function all() { return show(...arguments); }
        function sloppyAll(a) { a = 'x'; return show(...arguments); }
        var thing = { id: 3, m: function () { return this.id + ':' + arguments.length; } };
        function method(x) { return thing.m(...x); }
        function nested(x) { return show(...Array.from(...[x])); }
        for (var round = 0; round < 2500; round++) {
            guard(show, [round, 1]);
            all(round, 1, 2);
            method([round, 2]);
            nested([round, 3]);
        }
        seen.length = 0;
        var opening = { [Symbol.iterator]() { throw new RangeError('open'); } };
        var stepping = { [Symbol.iterator]() { return { next() { throw new SyntaxError('step'); } }; } };
        var revoked = Proxy.revocable([1], {});
        revoked.revoke();
        seen.push(guard(show, [1, 2]), guard(show, opening), guard(show, stepping), guard(show, revoked.proxy));
        seen.push(guard(5, [1]), guard(undefined, [1]), guard(show, 5), guard(show, undefined), guard(show, new Set([1, 2])));
        seen.push(guard(function () { throw new EvalError('inside'); }, [1]), seen.length);
        seen.push(all(), all(1, 2, 3), all.apply(null, new Array(20).fill(1)), sloppyAll(1, 2));
        seen.push(method([]), method([1, 2, 3]), rec(function () { return method(5); }), nested([4, 5]));
        return seen.join(' / ');
    }
    out.push(caught());

    // The functions replaced after the sites that call them were compiled, which then call what is
    // there now, and what a site calls when it has called another function.
    function replaced() {
        var seen = [];
        function viaProperty(f, t, l) { return Reflect.apply(f, t, l); }
        function viaMethod(f, t, l) { return f.apply(t, l); }
        function viaAny(call, f, t, l) { return call(f, t, l); }
        for (var round = 0; round < 2500; round++) {
            viaProperty(show, null, [round, 1]);
            viaMethod(show, null, [round, 1]);
            viaAny(RA, show, null, [round]);
        }
        seen.push(viaProperty(show, null, [1, 2]), viaMethod(show, null, [1, 2]), viaAny(RA, show, null, [1]));
        var savedReflect = Reflect.apply;
        Reflect.apply = function (f, t, l) { return 'reflect replaced ' + l.length; };
        seen.push(viaProperty(show, null, [1, 2]), viaAny(RA, show, null, [1]), viaAny(Reflect.apply, show, null, [1]));
        Reflect.apply = savedReflect;
        seen.push(viaProperty(show, null, [1, 2]));
        var savedApply = Function.prototype.apply;
        Function.prototype.apply = function (t, l) { return 'apply replaced ' + l.length; };
        seen.push(viaMethod(show, null, [1, 2]), viaAny(RA, show, null, [1]));
        Function.prototype.apply = savedApply;
        seen.push(viaMethod(show, null, [1, 2]));
        seen.push(viaAny(function (f, t, l) { return 'other ' + l.length; }, show, null, [1, 2, 3]), viaAny(RA, show, null, [1]));
        var own = { apply: function (t, l) { return 'own ' + l.length; } };
        seen.push(viaMethod(own, null, [1, 2]));
        return seen.join(' / ');
    }
    out.push(replaced());

    // A list longer than the stack has room for is a `RangeError` of every one of the three, and
    // the call after it is as it was.
    function stack() {
        var seen = [];
        var huge = new Array(8000000).fill(0);
        for (var round = 0; round < 3; round++) {
            seen.push(rec(function () { return viaReflect(huge).length > 0; }).slice(0, 10));
            seen.push(rec(function () { return viaApply(huge).length > 0; }).slice(0, 10));
            seen.push(rec(function () { return viaSpread(huge).length > 0; }).slice(0, 10));
            seen.push(viaReflect([1, 2]));
        }
        return seen.join(' / ');
    }
    out.push(stack());

    // Where a call is, in the trace the callee takes of its caller, the column of each one.
    function where() { return /(\d+):(\d+)\)?$/.exec(new Error('x').stack.split('\n')[2])[2]; }
    function positions() {
        function r(f, l) { return RA(f, null, l); }
        function a(f, l) { return f.apply(null, l); }
        function s(f, l) { return f(...l); }
        var seen = [];
        for (var round = 0; round < 2500; round++) seen[0] = r(where, [1]) + ' ' + a(where, [1]) + ' ' + s(where, [1]);
        return seen[0];
    }
    out.push(positions());

    var wants = [
        "forwarded",
        "838039488",
        "3:1,2,3 3:1,2,3 3:1,2,3 / 3:1,2,3 3:1,2,3 3:1,2,3 / 3:1,undefined,3 3:1,undefined,3 3:1,undefined,3 / 2:undefined,1 2:undefined,1 2:undefined,1 / 2:1,undefined 2:1,undefined 2:1,undefined / 3:undefined,undefined,undefined 3:undefined,undefined,undefined 3:undefined,undefined,undefined / 0: 0: 0: / 3:1.5,undefined,2.5 3:1.5,undefined,2.5 3:1.5,undefined,2.5 / 3:a,undefined,c 3:a,undefined,c 3:a,undefined,c / 3:1,p,3 3:1,p,3 3:1,p,3 / 3:1,2,3 3:1,2,3 3:1,2,3 / 3:1,undefined,3 3:1,undefined,3 3:1,undefined,3",
        "2:a,b / 2:a,b / 2:g,b / 2:g,b / 2 / 3:1,undefined,3 / 3:1,undefined,3 / 2:4,5 / 3:0,0,0 / TypeError: Spread syntax requires ...iterable[Symbol.iterator] to be a function / 2:4,5 / 3:1,2,3 3:1,2,3 / 0: 0: / 2:changed,second 2:changed,second 2:changed,second / TypeError: CreateListFromArrayLike called on non-object / TypeError: CreateListFromArrayLike called on non-object / TypeError: CreateListFromArrayLike called on non-object / TypeError: CreateListFromArrayLike called on non-object / 0: / TypeError: CreateListFromArrayLike called on non-object / 0: / TypeError: list is not iterable (cannot read property undefined) / TypeError: Spread syntax requires ...iterable[Symbol.iterator] to be a function / TypeError: CreateListFromArrayLike called on non-object / 0: / TypeError: Function.prototype.apply was called on 5, which is a number and not a function / TypeError: Function.prototype.apply was called on #<Object>, which is an object and not a function / TypeError: Function.prototype.apply was called on 5, which is a number and not a function / TypeError / TypeError: Class constructor K cannot be invoked without 'new' / TypeError: Class constructor K cannot be invoked without 'new' / TypeError: Class constructor K cannot be invoked without 'new' / 12 / 9 / 3 / true / 3:b,1,2 / 20",
        "2:4,5 2:4,5 2:4,5 / 3:1,2,3 / length,0,1,2 / 3:1,2,3 / length,0,1,2 / 3:1,2,3 / Symbol(Symbol.iterator),length,0,length,1,length,2,length / trap:3:true trap:3:true trap:3:false / TypeError: Cannot perform 'get' on a proxy that has been revoked / TypeError: Cannot perform 'get' on a proxy that has been revoked / TypeError: Cannot perform 'get' on a proxy that has been revoked / 3:1,2,undefined / 3:1,2,undefined",
        "3:1,2,3 3:1,2,3 2:x,y / 3:1,2,3 3:1,2,3 3:1,2,3 / 3:1,2,3 3:1,2,3 3:10,20,30 / 3:1,2,3 3:1,2,3 3:1,2,3 / 2:1,2 2:1,2 1:9 / 3:1,2,3 3:1,2,3 3:1,2,3 / 3:1,2,3 3:1,2,3 1:odd / 2:5,6 / 1:1,2 / 3:h,é,é / 2:1,2 / 3:1,2,3 / 2:4,5 / 2:a,b / 1:7 / iterate,call,2 / TypeError / iterate,call,2,iterate / TypeError: Spread syntax requires ...iterable[Symbol.iterator] to be a function / ",
        "f / f / f / f / 2:1,2 / caught RangeError / caught SyntaxError / caught TypeError / f / f / f / f / f / caught TypeError / caught TypeError / caught TypeError / caught TypeError / 2:1,2 / f / caught EvalError / 19 / 0: / 3:1,2,3 / 20:1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1 / 2:x,2 / 3:0 / 3:3 / TypeError: Spread syntax requires ...iterable[Symbol.iterator] to be a function / 2:4,5",
        "2:1,2 / 2:1,2 / 1:1 / reflect replaced 2 / 1:1 / reflect replaced 1 / 2:1,2 / apply replaced 2 / 1:1 / 2:1,2 / other 3 / 1:1 / own 2",
        "RangeError / RangeError / RangeError / 2:1,2 / RangeError / RangeError / RangeError / 2:1,2 / RangeError / RangeError / RangeError / 2:1,2",
        "35 37 35",
    ];
    for (var i = 0; i < wants.length; i++) {
        if (String(out[i]) !== wants[i]) return 'apply list wrong at ' + i + ': ' + out[i];
    }
    return out.length === wants.length ? 'apply list ok' : 'apply list wrong, ' + out.length + ' answers';
})();
