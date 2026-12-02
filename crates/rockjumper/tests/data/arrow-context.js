var arrowChecks = (function(a) {
    return [() => this.value, () => arguments[0], () => new.target, () => () => this.value];
}).call({value: 17}, 19);
var evalArrow = (function(a) { return () => eval('this.value + arguments[0]'); }).call({value: 23}, 7);
function ArrowConstructor() {
    this.value = 29;
    this.read = () => this.value;
    this.target = () => new.target;
}
var arrowConstructed = new ArrowConstructor();
class ArrowBase { method() { return 31; } }
class ArrowDerived extends ArrowBase {
    constructor() {
        var independent = () => 37;
        var deferredThis = () => this;
        super();
        this.independent = independent;
        this.deferredThis = deferredThis;
    }
    make() { return () => () => super.method(); }
}
var arrowDerived = new ArrowDerived();
var superArrow = arrowDerived.make();
class ArrowPrivate {
    #secret = 41;
    make() { return () => this.#secret; }
}
var privateArrow = new ArrowPrivate().make();
var arrowGenerator = (function*(value) { yield () => value; })(43).next().value;
var awaitedArrow;
(async function(value) { await 0; return () => value; })(47).then(value => { awaitedArrow = value; });
function checkArrowContexts() {
    var actual = [arrowChecks[0](), arrowChecks[1](), arrowChecks[2]() === undefined,
        arrowChecks[3]()(), evalArrow(), arrowConstructed.read(),
        arrowConstructed.target() === ArrowConstructor, arrowDerived.independent(),
        arrowDerived.deferredThis() === arrowDerived, superArrow()(), privateArrow(),
        arrowGenerator(), awaitedArrow()].join(',');
    if (actual !== '17,19,true,17,30,29,true,37,true,31,41,43,47') throw new Error(actual);
    return 'arrow contexts ok';
}
