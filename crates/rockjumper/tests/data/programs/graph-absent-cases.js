// A read site whose name is absent from some layouts, and a prototype gaining it part way.
function Hub() { this.hub = 7; this.x = 1; }
function Plain() { this.y = 2; }
function read(o) { const h = o.hub; return h === undefined ? 1 : h; }
const things = [new Hub(), new Plain(), new Hub(), new Plain(), { z: 3 }];
let t = 0;
for (let i = 0; i < 60000; i++) {
  t += read(things[i % 5]);
  if (i === 40000) Plain.prototype.hub = 100;
}
print(t);
