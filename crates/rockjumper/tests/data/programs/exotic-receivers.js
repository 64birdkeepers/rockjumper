// Objects answering for themselves, as a proxy with an ordinary layout, read at a site that also
// reads ordinary objects.
function read(thing) { return thing.tag; }
function write(thing, value) { thing.tag = value; return thing; }
function named(thing) { return thing.shared; }

var proto = { shared: 7 };
var ordinary = [Object.create(proto), { a: 1 }, { b: 2, c: 3 }, Object.create(proto)];

var reads = 0;
var writes = 0;
var traps = 0;
function handler(prefix) {
    return {
        get: function(target, key) { traps++; return prefix + String(key); },
        set: function(target, key, value) { traps++; target[key] = value + 1; return true; },
        has: function(target, key) { traps++; return key in target; }
    };
}

// Sites that see ordinary objects first, so that the engine has something written down.
for (var warm = 0; warm < 3000; warm++) {
    for (var at = 0; at < ordinary.length; at++) {
        write(ordinary[at], warm & 7);
        reads += read(ordinary[at]) | 0;
        reads += named(ordinary[at]) | 0;
    }
}

// And then the same sites, on things that answer for themselves.
var proxies = [new Proxy({}, handler('p')), new Proxy({ d: 4 }, handler('q')), new Proxy(Object.create(proto), handler('r'))];
for (var again = 0; again < 3000; again++) {
    for (var which = 0; which < proxies.length; which++) {
        var thing = proxies[which];
        write(thing, again & 7);
        var got = read(thing);
        writes += typeof got === 'string' ? got.length : (got | 0);
        var name = named(thing);
        writes += typeof name === 'string' ? name.length : (name | 0);
    }
}

// A typed array and an array at the same sites, both have own names an ordinary object does not.
var typed = new Uint8Array(4);
var list = [1, 2, 3];
var others = 0;
for (var more = 0; more < 3000; more++) {
    write(typed, more & 7);
    write(list, more & 7);
    others += read(typed) | 0;
    others += read(list) | 0;
    others += (typed.length | 0) + (list.length | 0);
    others += named(typed) | 0;
    others += named(list) | 0;
}

// A proxy whose target gains the name only through the trap, read straight after every write.
var kept = {};
var through = new Proxy(kept, { set: function(t, k, v) { t[k] = v * 2; return true; } });
var chain = 0;
for (var step = 0; step < 3000; step++) {
    through.tag = step & 15;
    chain = (chain + (through.tag | 0) + (kept.tag | 0)) & 0x3FFFFFFF;
}
print('exotic-receivers ' + reads + ' ' + writes + ' ' + traps + ' ' + others + ' ' + chain);
