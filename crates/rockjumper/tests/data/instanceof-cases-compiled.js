// `x instanceof C` answered by layout from the engine's table, and prototypes replaced, chains
// moved and `Symbol.hasInstance` defined.
function instanceofCases() {
    function Pair(a, b) { this.a = a; this.b = b; }
    function Other() { this.x = 1; }
    function isPair(p) { return p instanceof Pair; }
    const out = [];
    let count = 0;
    const values = [new Pair(1, 2), new Other(), 3, "s", null, undefined, {}, [1]];
    for (let i = 0; i < 200000; i++) if (isPair(values[i & 7])) count++;
    out.push(count);
    // A subclass-like object made later, its own layout, not among the cases.
    const sub = Object.create(Pair.prototype); out.push(isPair(sub));
    // A Pair whose chain moves, its prototype's prototype changed.
    const p = new Pair(3, 4); out.push(isPair(p));
    Object.setPrototypeOf(p, Other.prototype); out.push(isPair(p));
    // The constructor's prototype replaced, old instances are no longer instances.
    const old = new Pair(5, 6); for (let i = 0; i < 20000; i++) isPair(old);
    const saved = Pair.prototype; Pair.prototype = {}; out.push(isPair(old), isPair(new Pair(7, 8)));
    Pair.prototype = saved; out.push(isPair(old));
    for (let i = 0; i < 20000; i++) isPair(values[i & 7]);
    // Symbol.hasInstance defined on the constructor itself.
    Object.defineProperty(Pair, Symbol.hasInstance, { value: (v) => v === 3 }); out.push(isPair(3), isPair(old));
    // A prototype in the middle of the chain changes.
    function A() {} function B() {} B.prototype = Object.create(A.prototype);
    function isA(v) { return v instanceof A; }
    const b = new B(); for (let i = 0; i < 50000; i++) isA(i & 1 ? b : 1);
    out.push(isA(b)); Object.setPrototypeOf(B.prototype, Object.prototype); out.push(isA(b), isA(new B()));
    return out.join() === "25000,true,true,false,false,true,true,true,false,true,false,false" ? "instanceof cases ok" : out.join();
}
const instanceofCasesResult = instanceofCases();
