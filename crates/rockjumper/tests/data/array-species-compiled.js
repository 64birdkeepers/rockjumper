// `map` of a plain array makes a plain array in compiled code, while subclasses, later species
// getters and replaced constructors are still asked.
function arraySpeciesCompiled() {
    function f(a) { return a.map(x => x + 1); }
    const out = [];
    for (let i = 0; i < 20000; i++) f([1, 2, 3]);
    out.push(JSON.stringify(f([1, 2, 3])), f([1, 2, 3]).constructor === Array);
    class MyArray extends Array {}
    out.push(f(MyArray.from([1, 2])).constructor === MyArray);
    for (let i = 0; i < 20000; i++) f([4, 5]);
    Object.defineProperty(Array, Symbol.species, { get() { return MyArray; }, configurable: true });
    out.push(f([7]).constructor === MyArray, JSON.stringify(f([7])));
    for (let i = 0; i < 20000; i++) f([1]);
    out.push(f([1]).constructor === MyArray);
    Array.prototype.constructor = Object;
    out.push(f([1]).constructor === MyArray);
    return out.join() === "[2,3,4],true,true,true,[8],true,false" ? "array species ok" : out.join();
}
const arraySpeciesResult = arraySpeciesCompiled();
