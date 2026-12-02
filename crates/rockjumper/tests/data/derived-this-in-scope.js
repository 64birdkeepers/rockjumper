// A derived constructor whose arrows capture `this` keeps it in a scope, and `super()` binds it
// there, refusing a second. Hot enough to be compiled, with the second `super()` met only late,
// so that the compiled body hands back for it.
class Emitter {
  constructor() { this.handlers = []; }
  on(handler) { this.handlers.push(handler); return this; }
}
class Stream extends Emitter {
  constructor(id) {
    super();
    this.id = id;
    this.reading = true;
    this.on(() => { this.reading = false; });
  }
}
class Twice extends Emitter {
  constructor(again) {
    super();
    const self = () => this;
    if (again) super();
    this.self = self;
  }
}
class Early extends Emitter {
  constructor() {
    const read = () => this;
    let caught = 'none';
    try { read(); } catch (error) { caught = error.constructor.name; }
    super();
    this.caught = caught;
  }
}
class Never extends Emitter {
  constructor(bind) {
    const read = () => this;
    if (bind) super();
    this_read = read;
  }
}
class Inner extends Emitter {
  constructor(n) {
    {
      let k = n * 2;
      const twice = () => k + this.base;
      super();
      this.base = 1;
      if (n % 2 === 0) {
        let j = k;
        this.twice = () => j + twice();
        return;
      }
      this.twice = twice;
    }
  }
}
var this_read;
let paused = 0;
let ids = 0;
for (let i = 0; i < 20000; i++) {
  const stream = new Stream(i);
  ids += stream.id;
  if (i % 3 === 0) stream.handlers[0]();
  if (!stream.reading) paused++;
}
let twice = 0;
let thrown = '';
for (let i = 0; i < 6000; i++) {
  try {
    const made = new Twice(i >= 5990);
    if (made.self() === made) twice++;
  } catch (error) {
    thrown = `${error.constructor.name}: ${error.message}`;
  }
}
let early = '';
for (let i = 0; i < 3000; i++) early = new Early().caught;
let never = '';
let made = 0;
for (let i = 0; i < 4000; i++) {
  try {
    if (new Never(i < 3995) instanceof Never) made++;
  } catch (error) {
    never = error.constructor.name;
  }
}
let inner = 0;
for (let i = 0; i < 5000; i++) inner += new Inner(i).twice();
var derivedThisInScopeResult = [ids, paused, twice, thrown, early, made, never, inner].join(' ');
