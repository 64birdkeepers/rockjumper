// Names a program adds to maps and sets, as a framework tags its dependency sets, at sites that also
// meet plain objects and proxies. The fields stay apart from the entries, a table that may not grow
// refuses, one that is a prototype tells its heirs, and a proxy's traps run at every site.
var out = [];
var log = [];
function tag(t) { t.w = 0; t.n = 0; return t; }
function tagSet(t) { t.w = 0; t.n = 0; return t; }
function tagTwo(t) { t.w = 0; t.n = 0; return t; }
function bump(t, bit) { t.n |= bit; t.w |= bit; return t.w & bit; }
function read(o) { return o.w; }
function put(o) { o.extra = 7; return o; }
function strictTag(t) { "use strict"; t.w = 1; return t.w; }
function trapped(target) {
    return new Proxy(target, {
        get: function (t, k, r) { log.push("get " + String(k)); return k === "w" ? "trap" : Reflect.get(t, k, r); },
        set: function (t, k, v, r) { log.push("set " + String(k)); return Reflect.set(t, k, v, r); },
    });
}
var shapes = [
    function () { return {}; },
    function () { return { a: 1 }; },
    function () { return { b: 1, w: 3 }; },
    function () { return { c: 1, d: 2 }; },
    function () { return { e: 1, f: 2, g: 3 }; },
    function () { return []; },
];
class Tagged extends Map { constructor() { super(); this.w = 1; this.n = 2; } }
var total = 0;
for (var round = 0; round < 3000; round++) {
    var kind = round % 4;
    var table = kind === 0 ? new Set([round]) : kind === 1 ? new Map([[round, 1]]) : kind === 2 ? new WeakMap() : new WeakSet();
    tag(table);
    total += bump(table, 1 << (round & 7)) ? 1 : 0;
    var plain = tag({});
    total += bump(plain, 2) ? 1 : 0;
    total += read(shapes[round % shapes.length]()) === 3 ? 1 : 0;
    total += read(table) | 0;
    put(shapes[round % shapes.length]());
    put(table);
    total += table.extra === 7 ? 1 : 0;
    total += new Tagged().n;
    total += tagSet(new Set()).n + tagTwo(round & 1 ? new Set() : new Map()).w;
    if (round % 100 === 99) {
        var locked = Object.preventExtensions(kind & 1 ? new Set() : new Map());
        tag(locked);
        put(locked);
        total += locked.w === undefined && locked.extra === undefined ? 1 : 1000;
        var lockedSet = tagSet(Object.preventExtensions(new Set()));
        var lockedTwo = tagTwo(Object.preventExtensions(round & 1 ? new Set() : new Map()));
        total += lockedSet.w === undefined && lockedTwo.n === undefined ? 1 : 1000;
    }
}
out.push("total " + total);
var m = tag(new Map());
m.set("w", 5);
m.w = 9;
out.push("map " + m.get("w") + " " + m.w + " " + m.size + " " + Object.keys(m).join(","));
var s = tag(new Set(["n"]));
s.n = 4;
out.push("set " + s.has("n") + " " + s.has(4) + " " + s.n + " " + s.size);
var frozen = Object.freeze(new Set());
tag(frozen);
out.push("frozen " + frozen.w + " " + Object.isExtensible(frozen));
try { strictTag(Object.preventExtensions(new Map())); out.push("strict no error"); } catch (e) { out.push("strict " + e.constructor.name); }
out.push("strict ok " + strictTag(new Map()));
var base = new Set();
var child = Object.create(base);
var before = child.w;
tag(base);
out.push("prototype " + before + " " + child.w + " " + Object.getPrototypeOf(child).n);
log = [];
var p = trapped({});
tag(p);
bump(p, 1);
out.push("proxy of {} " + log.join(","));
log = [];
var q = trapped(new Set());
out.push("proxy read " + read(q) + " " + log.join(","));
log = [];
put(q);
out.push("proxy put " + log.join(","));
var tableNamedAdditionsResult = out.join("|");
