const k = "m";
const K = class {
  [k]() { return 1; }
  static [k + "s"]() { return 2; }
  get [k + "g"]() { return 3; }
  [k + "f"] = function () { return 4; };
  [k + "a"] = () => 5;
  plain() { return 6; }
};
class D {
  [k]() { return 7; }
}
const Named = class Inner {
  [k]() { return 8; }
};
let assigned;
assigned = class {
  [k]() { return 9; }
};
const holder = {
  prop: class {
    [k]() { return 10; }
  },
};
holder.member = class {
  [k]() { return 11; }
};
const outer = {
  inner: {
    deep: class {
      [k]() { return 12; }
    },
  },
};
function make() {
  return class {
    [k]() { return 13; }
  };
}
make();
const viaCall = Object.freeze(class {
  [k]() { return 14; }
});
const [arr = class { [k]() { return 15; } }] = [];
