// Each evaluation of an `eval` is a template site of its own, even when the eval cache hands the
// program out again.
let t = 0;
const mix = (v) => {
  let n;
  if (typeof v === "number") n = Math.round(v * 64) | 0;
  else if (v === undefined) n = 7;
  else if (v === null) n = 11;
  else if (typeof v === "boolean") n = v ? 13 : 17;
  else if (typeof v === "symbol") n = 19;
  else if (typeof v === "function") n = 23;
  else if (typeof v === "object") n = 29;
  else n = String(v).length * 7 + 3;
  t = (t * 31 + n) | 0;
};
const text = (v) => { for (const ch of String(v)) t = (t * 31 + ch.charCodeAt(0)) | 0; };
const same = (list) => { for (let i = 1; i < list.length; i++) mix(list[i - 1] === list[i]); };
const id = (strings) => strings;

// A template in the text, evalled again and again from one place, a new object for each evaluation.
{
  const objs = [];
  for (let a = 0; a < 40; a++) eval("objs.push(id`x${a}`)");
  same(objs);
  mix(objs[0].raw[0]); mix(objs[39].length); mix(Object.isFrozen(objs[3]));
}
// In a function the text makes, called once, and in one that is called twice.
{
  const once = [], twice = [];
  for (let a = 0; a < 40; a++) eval("once.push((function () { return id`y${a}`; })())");
  same(once);
  for (let a = 0; a < 40; a++) { const f = eval("(function () { return id`w`; })"); twice.push(f(), f()); }
  for (let i = 0; i < twice.length; i += 2) mix(twice[i] === twice[i + 1]);
  for (let i = 2; i < twice.length; i += 2) mix(twice[i] === twice[i - 2]);
}
// A loop inside one evaluation is one site, the same object each turn, and another in the next
// evaluation.
{
  const objs = [];
  for (let a = 0; a < 6; a++) eval("for (let b = 0; b < 2; b++) objs.push(id`z${a}${b}`)");
  same(objs);
}
{
  // The test262 case, the loop inside a function of the text.
  const objs = [];
  for (let a = 0; a < 2; a++) {
    eval("(function () { for (let b = 0; b < 2; b++) { objs.push(id`${a}${b}`); } })();");
  }
  same(objs);
}
// Arrows, classes and methods of the text, and a closure kept past its evaluation.
{
  const arrows = [], classes = [], kept = [];
  for (let a = 0; a < 30; a++) {
    eval("arrows.push([1].map((x) => id`t${x}`)[0])");
    eval("classes.push((class { static m() { return id`k`; } }).m())");
    kept.push(eval("(() => id`q`)"));
  }
  same(arrows); same(classes);
  for (let i = 1; i < kept.length; i++) { mix(kept[i]() === kept[i - 1]()); mix(kept[i]() === kept[i]()); }
}
// Indirect eval, and the text of `new Function`, which is not cached and never was.
{
  const indirect = [], made = [];
  for (let a = 0; a < 30; a++) {
    indirect.push((0, eval)("(function (tag) { return tag`v`; })")(id));
    made.push(new Function("tag", "return tag`u`")(id));
  }
  same(indirect); same(made);
  const f = (0, eval)("(tag) => tag`s`");
  mix(f(id) === f(id));
}
// One site is one object, from any number of closures of it and any number of calls.
{
  const make = (tag) => () => tag`p`;
  const a = make(id), b = make(id);
  mix(a() === a()); mix(a() === b());
  const objs = [];
  function site(x) { return id`n${x}`; }
  for (let i = 0; i < 4000; i++) objs.push(site(i));
  for (let i = 1; i < objs.length; i++) if (objs[i] !== objs[0]) { mix(false); break; }
  mix(objs[0].raw.length);
}
// Text with no template in it is still answered from the cache, the answers are what they were, and
// a backtick in a string, a comment or a regular expression is not a template.
{
  let sum = 0;
  for (let i = 0; i < 3000; i++) sum += eval("i & 7") + eval("'`' + i").length + eval("/* ` */ i * 2");
  mix(sum);
  const fs = [];
  for (let i = 0; i < 40; i++) fs.push(eval("(function () { return '`'; })"));
  for (let i = 1; i < fs.length; i++) mix(fs[i]() === fs[i - 1]());
}
// Evalled in a function that is called many times, every call is a site of its own for a template
// in the text.
{
  function run(n) { return eval("id`r${n}`"); }
  const objs = [];
  for (let i = 0; i < 2000; i++) objs.push(run(i));
  same(objs.slice(0, 40));
  mix(objs[1999].raw[1]); mix(objs[1999][1]);
}
// A text of its own each time with a template, a dead body's id given to the next, whose template
// objects must not go with it.
{
  let wrong = 0;
  for (let i = 0; i < 3000; i++) {
    const s = eval("id`t" + i + "${i}`");
    if (s.raw[0] !== "t" + i || s.length !== 2) wrong++;
    const g = new Function("tag", "return tag`n" + i + "`")(id);
    if (g.raw[0] !== "n" + i || g.length !== 1) wrong++;
    if (i % 300 === 0) { const junk = []; for (let k = 0; k < 3000; k++) junk.push({ k }); }
  }
  mix(wrong);
}

print(t);
