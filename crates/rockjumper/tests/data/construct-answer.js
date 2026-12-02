// What `new` answers where the constructor returns a value, an object staying and anything else
// giving the instance, on every way in.
var constructAnswerResult = (function () {
  function Prim(x) { this.x = x; return 7; }
  function Maybe(x, how) {
    this.x = x;
    if (how === 1) return 5;
    if (how === 2) return { other: x };
    if (how === 3) return 'text';
  }
  function Bare() { return 1; }
  function Target() { this.t = new.target === Target; return 1; }
  class Kept { constructor(x) { this.x = x; return 7; } }
  class Derived extends Prim { constructor(x) { super(x); this.y = this.x + 1; } }
  class Leaf extends Prim {}
  function Other() {}
  var Bound = Prim.bind(null, 9);
  function Evals(n) {
    this.r = eval('var s = 0; for (var k = 0; k < n; k++) s += k; s');
    return 3;
  }
  function Loops(n) {
    var s = 0;
    for (var k = 0; k < n; k++) s += k;
    this.s = s;
    return s;
  }
  function Arrow() { this.f = () => 1; this.v = this.f(); return 2; }
  function Leaves(v) { this.v = v + 1; return 2; }
  function Rec(n) { this.n = n; this.next = n > 0 ? new Rec(n - 1) : null; return n; }
  function make(C, x) { return new C(x); }
  var accessed = {};
  Object.defineProperty(accessed, 'got', { get: function () { return 4; }, set: function (v) { this.kept = v; return 9; } });

  function round(i) {
    var o = {}, s = '';
    var p = new Prim(i);
    s += typeof p === 'object' && p instanceof Prim && p.x === i ? 'a' : 'A';
    s += Prim.call(o, i) === 7 && o.x === i ? 'b' : 'B';
    var none = new Maybe(i, 0), number = new Maybe(i, 1), object = new Maybe(i, 2), text = new Maybe(i, 3);
    s += none instanceof Maybe && none.x === i ? 'c' : 'C';
    s += number instanceof Maybe && number.x === i ? 'd' : 'D';
    s += !(object instanceof Maybe) && object.other === i ? 'e' : 'E';
    s += text instanceof Maybe && text.x === i ? 'f' : 'F';
    s += Maybe.call(o, i, 0) === undefined && Maybe.call(o, i, 1) === 5 && Maybe.call(o, i, 3) === 'text' && Maybe.call(o, i, 2).other === i ? 'g' : 'G';
    s += typeof new Bare() === 'object' && new Bare() instanceof Bare && Bare() === 1 ? 'h' : 'H';
    s += new Target().t === true && Target.call(o) === 1 && o.t === false ? 'i' : 'I';
    var kept = new Kept(i);
    s += kept instanceof Kept && kept.x === i ? 'j' : 'J';
    var derived = new Derived(i);
    s += derived instanceof Derived && derived.x === i && derived.y === i + 1 ? 'k' : 'K';
    var leaf = new Leaf(i);
    s += leaf instanceof Leaf && leaf.x === i ? 'l' : 'L';
    var reflected = Reflect.construct(Prim, [i]), other = Reflect.construct(Prim, [i], Other);
    s += reflected instanceof Prim && reflected.x === i && other instanceof Other && !(other instanceof Prim) && other.x === i ? 'm' : 'M';
    var bound = new Bound();
    s += bound instanceof Prim && bound.x === 9 ? 'n' : 'N';
    var evals = new Evals(400);
    s += evals instanceof Evals && evals.r === 79800 ? 'o' : 'O';
    var loops = new Loops(300);
    s += loops instanceof Loops && loops.s === 44850 && Loops.call(o, 10) === 45 ? 'p' : 'P';
    var arrow = new Arrow();
    s += arrow instanceof Arrow && arrow.v === 1 && arrow.f() === 1 ? 'q' : 'Q';
    // Three times in three hundred a string, where the body bet on a number and leaves.
    var odd = i % 97 === 96, leaves = new Leaves(odd ? 's' : i);
    s += leaves instanceof Leaves && leaves.v === (odd ? 's1' : i + 1) ? 'r' : 'R';
    var rec = new Rec(3);
    s += rec instanceof Rec && rec.n === 3 && rec.next.next.next.n === 0 && rec.next.next.next.next === null ? 's' : 'S';
    var made = [make(Prim, i), make(Maybe, i), make(Kept, i), make(Derived, i), make(Bare, i)];
    s += made[0] instanceof Prim && made[1] instanceof Maybe && made[2] instanceof Kept && made[3] instanceof Derived && made[4] instanceof Bare && made[3].y === i + 1 ? 't' : 'T';
    s += accessed.got === 4 && (accessed.got = i) === i && accessed.kept === i ? 'u' : 'U';
    return s;
  }

  var first = round(0), same = 0;
  for (var i = 0; i < 300; i++) {
    if (round(i) === first) same++;
  }
  return first + ' ' + same;
})();
