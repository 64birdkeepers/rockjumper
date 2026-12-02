const key = "dyn";
const obj = {
  plain: function () { return 1; },
  arrow: () => 2,
  [key]() { return 3; },
  [key + "f"]: function () { return 4; },
  get [key + "g"]() { return 5; },
  "quoted key": function () { return 6; },
  7: function () { return 7; },
  nested: { inner: function () { return 8; } },
  klass: class {},
};
class C {
  [key]() { return 9; }
  field = function () { return 10; };
  static sfield = () => 11;
}
let assigned;
assigned = function () { return 12; };
obj.member = function () { return 13; };
const { d = function () { return 14; } } = {};
function withDefault(cb = function () { return 15; }) { return cb; }
withDefault();
const ex = (function () { return 16; });
const viaCall = Array.of(function () { return 17; });
const o2 = { get g() { return 19; }, set g(v) {}, m() { return 20; } };
