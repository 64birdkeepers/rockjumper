// `#x in object` compiled over instances, subclasses, others, proxies that must not trap and
// primitives, which throw. The loop is apart from the class's definer, which is not compiled.
var privateInResult = (function () {
    var trapped = 0;
    class Branded {
        #x = 1;
        static has(o) { return #x in o; }
        static guarded(o) {
            if (o === null || typeof o !== 'object' || !(#x in o)) return 'refused';
            return 'kept ' + o.#x;
        }
    }
    class Derived extends Branded {}
    var handler = {
        has: function () { trapped++; return true; },
        getOwnPropertyDescriptor: function () { trapped++; return undefined; },
    };
    var proxy = new Proxy(new Branded(), handler);
    var objects = [new Branded(), new Derived(), {}, proxy, Object.create(new Branded())];
    var primitives = [1, 'text', undefined, null, true];
    function check() {
        var acc = 0, errors = {};
        for (var round = 0; round < 3000; round++) {
            var o = objects[round % objects.length];
            acc = (acc * 7 + (Branded.has(o) ? 1 : 2) + Branded.guarded(o).length) % 1000000007;
            if (round % 50 === 0) {
                var value = primitives[(round / 50) % primitives.length];
                try {
                    Branded.has(value);
                    errors.none = true;
                } catch (error) {
                    errors[error.constructor.name + ': ' + error.message] = true;
                }
            }
        }
        return acc + ' ' + trapped + ' ' + Object.keys(errors).sort().join(' / ');
    }
    return check();
})();
