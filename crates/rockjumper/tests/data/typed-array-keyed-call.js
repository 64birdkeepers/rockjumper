// `ta[name](…)` and `ta[name]` at sites hot enough to compile, where a typed array answers its
// canonical numeric names itself and every other name by its layout and chain.
function typedArrayKeyedCall() {
    const out = [];
    const keyed = (object, key) => object[key];
    const called = (object, key, at) => object[key](at);

    // A string and a symbol naming a method of the prototype, an interned key and a built one.
    const symbol = Symbol('read');
    Uint8Array.prototype.readUInt8 = function (at) { return this[at]; };
    Uint8Array.prototype[symbol] = function (at) { return this[at] + 100; };
    const bytes = new Uint8Array([7, 8, 9, 10]);
    const built = ['read', 'UInt', '8'].join('');
    let sum = 0;
    for (let i = 0; i < 3000; i++) {
        sum += called(bytes, 'readUInt8', i & 3) + called(bytes, built, 1) + called(bytes, symbol, 2);
    }
    out.push(sum);

    // The same sites asked for a canonical numeric name, which never reaches the prototype, and for
    // names that only look like one, which do.
    for (const name of ['1.5', '-0', 'NaN', 'Infinity', '-Infinity', '1e21', '01', '1.50', '+1', ' 1']) {
        Object.defineProperty(Uint8Array.prototype, name, { value: 'proto' + name, configurable: true });
    }
    const names = ['readUInt8', '1.5', '-0', 'NaN', 'Infinity', '-Infinity', '1e21', '01', '1.50', '+1', ' 1', '2', '-1', '4'];
    let seen = '';
    for (let round = 0; round < 400; round++) {
        seen = names.map((name) => String(keyed(bytes, name) === Uint8Array.prototype.readUInt8
            ? 'method' : keyed(bytes, name))).join();
    }
    out.push(seen);

    // An ordinary object with the same prototype teaches the sites first.
    const ordinary = Object.create(Uint8Array.prototype);
    for (let round = 0; round < 400; round++) {
        for (const name of names) keyed(ordinary, name);
    }
    out.push(names.map((name) => String(keyed(ordinary, name) === Uint8Array.prototype.readUInt8
        ? 'method' : keyed(ordinary, name))).join());
    for (let round = 0; round < 400; round++) {
        seen = names.map((name) => String(keyed(bytes, name) === Uint8Array.prototype.readUInt8
            ? 'method' : keyed(bytes, name))).join();
    }
    out.push(seen);
    for (const name of ['1.5', '-0', 'NaN', 'Infinity', '-Infinity', '1e21', '01', '1.50', '+1', ' 1']) {
        delete Uint8Array.prototype[name];
    }

    // A prototype's method replaced, removed and put back between calls of one site.
    const answers = [];
    for (let i = 0; i < 1200; i++) {
        if (i === 300) Uint8Array.prototype.readUInt8 = function (at) { return -this[at]; };
        if (i === 600) delete Uint8Array.prototype.readUInt8;
        if (i === 900) Uint8Array.prototype.readUInt8 = function (at) { return this[at] * 2; };
        let got;
        try { got = called(bytes, 'readUInt8', 3); } catch (error) { got = error.constructor.name; }
        if (i % 300 === 299) answers.push(got);
    }
    out.push(answers.join());

    // A subclass, a method of its own prototype over the base's, and a property of the instance.
    class Sub extends Uint8Array {}
    const sub = new Sub([1, 2, 3, 4]);
    const sums = [];
    let total = 0;
    for (let i = 0; i < 1500; i++) {
        if (i === 300) Sub.prototype.readUInt8 = function (at) { return this[at] + 1000; };
        if (i === 600) Object.defineProperty(sub, 'readUInt8', { value: () => 'own', configurable: true });
        if (i === 900) delete sub.readUInt8;
        if (i === 1200) delete Sub.prototype.readUInt8;
        const got = called(sub, 'readUInt8', 2);
        if (i % 300 === 299) sums.push(got);
        total += typeof got === 'number' ? got : 0;
    }
    out.push(sums.join() + ' ' + total);

    // An ordinary object with a subclass's prototype teaches the sites first. Typed arrays of a
    // subclass, of its subclass and over part of a buffer still answer for themselves.
    class Grand extends Sub {}
    for (const name of ['NaN', '1.5', 'tag']) {
        Object.defineProperty(Sub.prototype, name, { value: 'sub ' + name, configurable: true });
    }
    const named = (object) => object.NaN;
    const asked = ['tag', 'NaN', '1.5', '-0'];
    const members = [Object.create(Sub.prototype), sub, new Grand(2), new Sub(new ArrayBuffer(8), 4, 2)];
    let described = '';
    for (let round = 0; round < 400; round++) {
        for (const member of members) {
            described = asked.map((name) => keyed(member, name)).join() + '/' + named(member);
        }
    }
    out.push(members.map((member) => asked.map((name) => keyed(member, name)).join() + '/' + named(member)).join(' '));
    for (const name of ['NaN', '1.5', 'tag']) delete Sub.prototype[name];

    // A prototype swapped under a site that has met it.
    const other = { readUInt8() { return 'other'; } };
    const swapped = [];
    const moving = new Uint8Array([5, 6]);
    for (let i = 0; i < 900; i++) {
        if (i === 300) Object.setPrototypeOf(moving, other);
        if (i === 600) Object.setPrototypeOf(moving, Uint8Array.prototype);
        const got = called(moving, 'readUInt8', 1);
        if (i % 300 === 299) swapped.push(got);
    }
    out.push(swapped.join());

    // A getter, a name only a typed array's chain has, and the indices a string spells.
    Object.defineProperty(Uint8Array.prototype, 'twice', { get() { return this.length * 2; }, configurable: true });
    let reads = '';
    for (let round = 0; round < 400; round++) {
        reads = ['twice', 'length', 'byteLength', '0', '3', '4', '-1', 'at'].map((name) => {
            const value = keyed(bytes, name);
            return typeof value === 'function' ? 'function' : String(value);
        }).join();
    }
    out.push(reads);
    delete Uint8Array.prototype.twice;

    // A symbol of the instance's own, and a typed array that is another kind.
    const mine = Symbol('mine');
    const floats = new Float64Array([0.5, 1.5]);
    floats[mine] = 'mine';
    Float64Array.prototype.readUInt8 = function (at) { return this[at] * 4; };
    let kinds = '';
    for (let round = 0; round < 400; round++) {
        kinds = [keyed(floats, mine), called(floats, 'readUInt8', 1), called(bytes, 'readUInt8', 0), keyed(floats, 'NaN')].join();
    }
    out.push(kinds);
    delete Float64Array.prototype.readUInt8;

    // A `DataView` answers every name as an ordinary object does.
    const view = new DataView(new ArrayBuffer(8));
    view.setUint8(0, 5);
    let dv = 0;
    for (let i = 0; i < 3000; i++) dv += called(view, 'getUint8', 0);
    out.push(dv);

    delete Uint8Array.prototype.readUInt8;
    delete Uint8Array.prototype[symbol];
    const answer = out.join(' | ');
    // The expected answer, as the reference engines give it.
    const expected = [
        '376500',
        'method,undefined,undefined,undefined,undefined,undefined,proto1e21,proto01,proto1.50,proto+1,proto 1,9,undefined,undefined',
        'method,proto1.5,proto-0,protoNaN,protoInfinity,proto-Infinity,proto1e21,proto01,proto1.50,proto+1,proto 1,undefined,undefined,undefined',
        'method,undefined,undefined,undefined,undefined,undefined,proto1e21,proto01,proto1.50,proto+1,proto 1,9,undefined,undefined',
        '10,-10,TypeError,20',
        '6,1003,own,1003,6 605400',
        'sub tag,sub NaN,sub 1.5,/sub NaN sub tag,,,/undefined sub tag,,,/undefined sub tag,,,/undefined',
        '12,other,12',
        '8,4,4,7,10,undefined,undefined,function',
        'mine,6,14,',
        '15000',
    ].join(' | ');
    return answer === expected ? 'typed array keyed call ok' : answer;
}
const typedArrayKeyedCallResult = typedArrayKeyedCall();
