// `{__proto__: value}` in compiled code, where the literal leaves the layout it was made with, so
// inherited reads, `in`, `super` and later properties must see the new prototype.
var protoLiteralResult = (function () {
    var base = { kind: 'base', m: function () { return 'base m'; } };
    var other = { kind: 'other', extra: 1 };
    function bare(early) {
        if (early) return 1;
        return { __proto__: null };
    }
    function keyed(proto, i) {
        return { __proto__: proto, a: i, get g() { return this.kind + this.a; } };
    }
    function middle(proto, i) {
        return { a: i, __proto__: proto, b: i * 2 };
    }
    function viaSuper(i) {
        return { __proto__: base, m() { return super.m() + ' ' + i; } };
    }
    function ignored(value) {
        return { __proto__: value, z: 1 };
    }
    function describe(o) {
        var proto = Object.getPrototypeOf(o);
        var name = proto === null ? 'null' : proto === Object.prototype ? 'object' : proto.kind;
        return name + ':' + Object.keys(o).join(',') + ':' + ('toString' in o) + ':' +
            ('kind' in o) + ':' + o.kind + ':' + o.extra;
    }
    var acc = 0, seen = {};
    for (var round = 0; round < 3000; round++) {
        if (bare(true) !== 1) return 'early';
        var parts = [
            describe(bare(false)),
            describe(keyed(round % 2 ? base : other, round)),
            keyed(round % 3 ? other : base, round).g,
            describe(middle(round % 2 ? null : other, round)),
            viaSuper(round).m(),
            describe(ignored(round % 4 === 0 ? 5 : round % 4 === 1 ? undefined : round % 4 === 2 ?
                'text' : null)),
            describe({ ['__proto__']: other }),
        ];
        var text = parts.join('|');
        seen[text.replace(/\d+/g, '#')] = true;
        acc = (acc * 31 + text.length + text.charCodeAt(text.length - 1)) % 1000000007;
    }
    var shorthand = (function (__proto__) { return { __proto__ }; })(other);
    return acc + ' ' + Object.keys(seen).length + ' ' + Object.keys(shorthand) + ' ' +
        (Object.getPrototypeOf(shorthand) === Object.prototype);
})();
