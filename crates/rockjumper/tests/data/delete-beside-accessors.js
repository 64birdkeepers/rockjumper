// Each field of an object deleted and defined again as an accessor, the pair shared per key, as
// observable objects are made: every delete after the first is from a layout holding accessors.
var deleteBesideAccessorsResult = (function () {
  const pairs = {};
  function pair(key) {
    return pairs[key] || (pairs[key] = {
      get() { return this.$v[key]; },
      set(value) { this.$v[key] = value * 2; },
    });
  }
  class Item {
    constructor(i) {
      this.a = i;
      this.b = "t" + i;
      this.c = i * 3;
      this.d = i & 1;
    }
  }
  const KEYS = ["a", "b", "c", "d"];
  function observe(object) {
    Object.defineProperty(object, "$v", { value: {}, writable: true, configurable: true });
    for (let k = 0; k < KEYS.length; k++) {
      const key = KEYS[k];
      object.$v[key] = object[key];
      delete object[key];
      const held = pair(key);
      Object.defineProperty(object, key, {
        configurable: true,
        enumerable: true,
        get: held.get,
        set: held.set,
      });
    }
    return object;
  }
  let sum = 0;
  const kept = [];
  for (let i = 0; i < 3000; i++) {
    const object = observe(new Item(i));
    object.c = object.c + 1;
    sum += object.a + object.c + object.d;
    if (i % 1000 === 7) kept.push(object);
  }
  const last = kept[2];
  const each = KEYS.map((key) => {
    const described = Object.getOwnPropertyDescriptor(last, key);
    return (described.get === pair(key).get) + "/" + (described.set === pair(key).set);
  });
  // A data property deleted from among the accessors, the accessors after it moved down.
  const mixed = [];
  for (let i = 0; i < 50; i++) {
    const object = new Item(i);
    const held = pair("a");
    Object.defineProperty(object, "$v", { value: { a: i + 1 }, writable: true, configurable: true });
    delete object.a;
    Object.defineProperty(object, "a", { configurable: true, enumerable: true, get: held.get, set: held.set });
    delete object.b;
    object.a = 5;
    mixed.push(object.a + object.c + object.d);
  }
  return [
    sum,
    Object.keys(last).join(","),
    each.join(" "),
    last.b,
    last.c,
    mixed.slice(-3).join(","),
    Object.keys(new Item(0)).join(","),
  ].join(" | ");
})();
