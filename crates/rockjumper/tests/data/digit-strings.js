function plus(s) { return +s; }
function parse(s) { return parseInt(s, 10); }
function parseOne(s) { return parseInt(s); }
function parseHex(s) { return parseInt(s, 16); }
function num(s) { return Number(s); }
const flat = (s) => JSON.parse(JSON.stringify(s));
let warm = 0;
for (let i = 0; i < 3000; i++) { const s = flat(String(i * 7919 % 100000)); warm += plus(s) + parse(s) + parseOne(s) + parseHex(s) + num(s); }
const wide = String.fromCharCode(0x31, 0x32) + 'Ā'.slice(1);
const rope = ['1', '2', '3'].join('').concat('');
const inputs = ['', ' 12', '12 ', '007', '123456789', '1234567890', '99999999999', '12px', '-1', '+1', '0x10', '1e3', '1.5', '٣', wide, rope,
  'a' + 1, String(12) + String(34), 'NaN', 'Infinity', '\n42\n', '0', '00000000', undefined, null, true, false, 5, -0, 1.5, 2 ** 31, { valueOf() { return 7; } }, [8], [], { toString() { return '9'; } }];
const out = [];
for (let round = 0; round < 3; round++) {
  for (const x of inputs) {
    let r;
    try { r = [plus(x), parse(x), parseOne(x), parseHex(x), num(x)].map((v) => Object.is(v, -0) ? '-0' : String(v)).join('/'); } catch (e) { r = e.name; }
    if (round === 2) out.push(r);
  }
  for (let i = 0; i < 2000; i++) { const s = flat(String(i)); warm += plus(s) + parse(s); }
}
// A site warmed on digit strings whose first other value is an oddball, a double or an object.
const fresh = (body) => new Function('s', body);
for (const [body, value] of [['return parseInt(s, 10)', null], ['return parseInt(s, 10)', true], ['return parseInt(s)', undefined],
  ['return parseInt(s, 10)', 1.5], ['return +s', null], ['return +s', true], ['return Number(s)', null], ['return Number(s)', false],
  ['return Number(s)', [7]], ['return parseInt(s, 10)', [7]]]) {
  const site = fresh(body);
  for (let i = 0; i < 300; i++) warm += site(flat(String(i)));
  out.push(String(site(value)));
}
try { plus(1n); } catch (e) { out.push(e.name); }
try { plus(Symbol()); } catch (e) { out.push(e.name); }
out.push(num(1n), num(-0) === 0 && 1 / num(-0), String(num(NaN)));
try { num(Symbol()); } catch (e) { out.push(e.name); }
warm + ' ' + out.join(' ')
