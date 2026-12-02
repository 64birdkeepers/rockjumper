// A `super(…)` ending at `Object` through a constructor-less class, for many `new.target`s.
(function () {
  function abstract(sup) {
    return class Mid extends sup {
      get size() { return this.rows * this.columns; }
    };
  }
  class BaseView extends abstract(Object) {
    constructor(value, rows, columns) {
      super(value);
      this.rows = rows;
      this.columns = columns;
    }
  }
  class Transpose extends BaseView {
    constructor(m) { super(m, m.columns, m.rows); }
    tag() { return 1; }
  }
  class Column extends BaseView {
    constructor(m, c) { super(m, m.rows, 1); this.c = c; }
    tag() { return 2; }
  }
  function Plain() {}
  Plain.prototype = 5;
  const Bound = Transpose.bind(null);
  let reads = 0;
  class Other { tag() { return 7; } }
  function Grid() {}
  Grid.prototype.tag = function () { return 3; };
  const Swapped = new Proxy(Grid, {
    get(target, key, receiver) {
      if (key === "prototype") {
        reads++;
        if (reads % 997 === 0) throw new RangeError("no prototype " + reads);
        return reads % 3 ? Other.prototype : target.prototype;
      }
      return Reflect.get(target, key, receiver);
    },
  });
  const m = { rows: 3, columns: 4 };
  const targets = [Transpose, Column, Object, Bound, Plain, Swapped, Transpose, Column];
  let sum = 0, thrown = 0, same = 0, wrapped = 0;
  for (let i = 0; i < 300000; i++) {
    const which = i & 7;
    let o;
    if (which === 0) o = new Transpose(m);
    else if (which === 1) o = new Column(m, i);
    else {
      const value = which === 2 ? (i & 8 ? m : i) : m;
      try { o = Reflect.construct(BaseView, [value, i & 15, 2], targets[which]); }
      catch (e) { thrown++; if (!(e instanceof RangeError)) throw e; continue; }
    }
    if (o === m) same++;
    if (typeof o.valueOf() === "number") wrapped++;
    const proto = Object.getPrototypeOf(o);
    sum += (o.rows | 0) + (o.columns | 0) + (o.size | 0);
    sum += proto === Object.prototype ? 100 : proto === Number.prototype ? 200 : typeof o.tag === "function" ? o.tag() : 300;
  }
  m.rows = 3; m.columns = 4;
  print("sum", sum, "thrown", thrown, "same", same, "wrapped", wrapped, "reads", reads);
})();
