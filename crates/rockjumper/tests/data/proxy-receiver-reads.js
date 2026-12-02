// Reads through a trap that forwards with `Reflect.get(target, key, receiver)`, as reactive
// frameworks do, at sites that run hot. A data property is the target's whoever asks, an accessor
// sees the receiver it was given, and a set's `size` refuses a receiver that is no set.
var out = [];
function read(o, k, r) { return Reflect.get(o, k, r); }
var forwarding = { get: function (t, k, r) { return Reflect.get(t, k, r); } };
class Item { constructor() { this.a = 1; } get self() { return this; } get double() { return this.a * 2; } method() { return 3; } }
var list = [10, 20, , 40];
var listProxy = new Proxy(list, forwarding);
var item = new Item();
var itemProxy = new Proxy(item, forwarding);
var set = new Set([1, 2, 3]);
var map = new Map([[1, 2]]);
map.w = 5;
var setProxyByTarget = new Proxy(set, { get: function (t, k, r) { return Reflect.get(t, k, t); } });
var setProxy = new Proxy(set, forwarding);
var total = 0;
for (var round = 0; round < 4000; round++) {
    total += listProxy[0] + listProxy[1] + listProxy[3] + listProxy.length;
    total += listProxy[2] === undefined ? 1 : 1000;
    total += itemProxy.double + itemProxy.method() + (itemProxy.self === itemProxy ? 1 : 1000);
    total += setProxyByTarget.size + read(map, "w", map) + read(map, "size", map);
    total += read([1, 2], "0", [9, 9]) + read([1, 2, 3], "length", [1]) + read({ length: 7 }, "length", list);
    total += read(list, "1", listProxy) + read(list, "length", listProxy) + read(set, "size", set);
    if (round % 500 === 499) {
        try { total += read(set, "size", {}); } catch (e) { total += e instanceof TypeError ? 1 : 1000; }
    }
}
out.push("total " + total);
try { out.push("size through the proxy " + setProxy.size); } catch (e) { out.push("size through the proxy " + e.constructor.name); }
try { out.push("size for another " + read(set, "size", {})); } catch (e) { out.push("size for another " + e.constructor.name); }
Object.defineProperty(Array.prototype, 2, { get: function () { return this === listProxy ? "the receiver" : "another"; }, configurable: true });
out.push("hole " + listProxy[2] + " " + read(list, "2", list));
delete Array.prototype[2];
Object.defineProperty(list, "length", { writable: false });
out.push("frozen length " + listProxy.length);
Object.defineProperty(Item.prototype, "double", { value: 9 });
out.push("getter now data " + itemProxy.double);
var proxyReceiverReadsResult = out.join("|");
