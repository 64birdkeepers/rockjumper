// A proxy over arrays and indexed objects keeps the invariants of the target's own properties
// whatever the trap answers, on every path a read or a write of it takes.
var out = [];
function lie(target, value) {
    return new Proxy(target, {
        get: function (t, k, r) { return k === "length" || /^[0-9]+$/.test(k) ? value : Reflect.get(t, k, r); },
        set: function () { return true; },
    });
}
function tries(name, body) {
    try { out.push(name + " " + body()); } catch (e) { out.push(name + " " + e.constructor.name); }
}
for (var round = 0; round < 300; round++) {
    var last = round === 299;
    var plain = [1, 2, 3];
    var frozenLength = [1, 2, 3]; Object.defineProperty(frozenLength, "length", { writable: false });
    var frozen = Object.freeze([1, 2, 3]);
    var sealed = Object.seal([1, 2, 3]);
    var pinned = [1, 2, 3, 4]; Object.defineProperty(pinned, 3, { value: 7, writable: false, configurable: false });
    var object = { a: 1 }; Object.defineProperty(object, 5, { value: 9, writable: false, configurable: false });
    var holes = [1, , 3];
    var results = [];
    function step(name, body) { if (last) tries(name, body); else try { body(); } catch (e) {} }
    step("plain length", function () { return lie(plain, 42).length; });
    step("plain index", function () { return lie(plain, 42)[1]; });
    step("frozen length", function () { return lie(frozenLength, 42).length; });
    step("frozen array index", function () { return lie(frozen, 42)[1]; });
    step("sealed index", function () { return lie(sealed, 42)[1]; });
    step("pinned index", function () { return lie(pinned, 42)[3]; });
    step("pinned other index", function () { return lie(pinned, 42)[1]; });
    step("object index", function () { return lie(object, 42)[5]; });
    step("hole", function () { return lie(holes, 42)[1]; });
    step("set plain", function () { var p = lie(plain, 0); p[1] = 5; return "ok"; });
    step("set frozen", function () { "use strict"; var p = lie(frozen, 0); p[1] = 5; return "ok"; });
    step("set pinned", function () { "use strict"; var p = lie(pinned, 0); p[3] = 5; return "ok"; });
    step("set frozen length", function () { "use strict"; var p = lie(frozenLength, 0); p.length = 9; return "ok"; });
}
var proxyArrayInvariantsResult = out.join("|");
