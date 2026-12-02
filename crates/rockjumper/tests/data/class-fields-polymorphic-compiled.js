// A base class's fields defined on several subclasses' instances in compiled code, each store
// fitted to the object's own layout.
function classFieldsPolymorphicCompiled() {
    "use strict";
    class Solid { constructor(v) { this.v = v; } }
    class Chess { constructor(v) { this.v = v; this.w = v * 2; } }
    class Shape {
        position = null;
        material = null;
        weight = 0;
        constructor(position, material, weight) {
            this.position = position;
            this.material = material;
            this.weight = weight;
        }
        cost() { return this.material.v + this.weight; }
    }
    class Sphere extends Shape { radius = 1; constructor(p, m, w, r) { super(p, m, w); this.radius = r; } }
    class Plane extends Shape { offset = 0; constructor(p, m, w, o) { super(p, m, w); this.offset = o; } }
    class Cube extends Shape { }
    function scene(i) {
        return [
            new Sphere(i, new Solid(i & 7), 1.5, 2),
            new Plane(i, new Chess(i & 3), i, 0.25),
            new Cube(i, new Solid(1), "heavy".length),
        ];
    }
    let total = 0;
    for (let i = 0; i < 30000; i++) {
        for (const shape of scene(i)) total += shape.cost() + (shape.radius || 0) + (shape.offset || 0);
    }
    const out = [total];
    // A field the subclasses fill with values of other kinds after all that, each widens its own.
    const odd = [new Sphere(0, new Solid(1), "w", 3), new Plane(0, null, 2, "o"), new Cube({}, new Chess(5), -1)];
    out.push(odd.map((shape) => [typeof shape.weight, typeof shape.offset, shape.material && shape.material.v].join("/")).join("|"));
    // An instance the base's constructor never saw, a subclass whose `super()` returns a frozen
    // object.
    class Base { constructor() { return Object.freeze({ frozen: true }); } }
    class Fields extends Base { x = 1; }
    try { new Fields(); out.push("no error"); } catch (e) { out.push(e.constructor.name); }
    for (let i = 0; i < 3000; i++) total += scene(i)[i % 3].cost();
    out.push(total);
    const expected = "450427500,string/undefined/1|number/string/|number/undefined/5,TypeError,451939500";
    return out.join() === expected ? "class fields polymorphic ok" : out.join();
}
const classFieldsPolymorphicResult = classFieldsPolymorphicCompiled();
