// A method reaching through `this`, which is what object-oriented code is made of.
// The reader and writer exercise prototype dispatch and access to the receiver's own fields.
function Vec(x, y) {
  this.x = x;
  this.y = y;
}

Vec.prototype.lengthSquared = function () {
  return this.x * this.x + this.y * this.y;
};

Vec.prototype.scale = function (k) {
  this.x = this.x * k;
  this.y = this.y * k;
  return this.x + this.y;
};

var v = new Vec(3, 4);
var sum = 0;
for (var i = 0; i < 2000000; i++) sum += v.lengthSquared();

var w = new Vec(1, 1);
var scaled = 0;
for (var i = 0; i < 1000000; i++) scaled += w.scale(1);

print("methods " + sum + " " + scaled + " " + w.x);
