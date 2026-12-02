// Inherited getters called from compiled code, a class's accessor, a subclass's override, a
// getter replaced on the prototype part-way through, and one that throws.
class Shape { constructor(p) { this._p = p; } get position() { return this._p; } get area() { return 1; } }
class Square extends Shape { constructor(p, s) { super(p); this.s = s; } get area() { return this.s * this.s; } }
function read(shape) { return shape.position + shape.area; }
let t = 0, caught = 0;
for (let i = 0; i < 30000; i++) {
  t += read(new Shape(i)) + read(new Square(i, i & 7));
  if (i === 20000) Object.defineProperty(Shape.prototype, "position", { get() { return -this._p; }, configurable: true });
  if (i === 25000) Object.defineProperty(Square.prototype, "area", { get() { if (this.s === 99) throw new TypeError("no"); return this.s; }, configurable: true });
  if (i >= 25000) { try { read(new Square(1, 99)); } catch (e) { caught++; } }
}
print(t, caught);
