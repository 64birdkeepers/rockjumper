'use strict';

// Classes made inside bodies compiled code runs, each step of making one taken the engine's way:
// methods and accessors, fields and computed keys, statics and static blocks, private names, a
// heritage of a class, of null and of no constructor, and a key or a block that throws.

const key = 'dyn';

function plain() {
  class A {}
  return A;
}

function members(n) {
  class A {
    constructor(x) {
      this.x = x;
    }
    m() {
      return this.x + n;
    }
    get g() {
      return this.x * 2;
    }
    set g(value) {
      this.x = value;
    }
    static s() {
      return n + 1;
    }
    [key]() {
      return key.length + n;
    }
    static [`${key}s`]() {
      return 3;
    }
  }
  return A;
}

function fields(n) {
  class A {
    a = n;
    [key] = n + 1;
    static b = n * 2;
    static [`${key}b`] = n * 3;
    // A branch between the list's making and its use, past which the list must stay live.
    static [n % 2 ? 'odd' : 'even'] = n;
    static {
      this.c = this.b + 1;
    }
  }
  return A;
}

function privates(n) {
  class A {
    #p = n;
    static #sp = n * 10;
    #m() {
      return this.#p + 1;
    }
    get #g() {
      return this.#p * 3;
    }
    read() {
      return this.#p + this.#m() + this.#g + A.#sp + (#p in this ? 1 : 0);
    }
  }
  return A;
}

function derived(n) {
  class B {
    constructor(v) {
      this.v = v;
    }
    who() {
      return this.v;
    }
  }
  class C extends B {
    constructor() {
      super(n);
    }
    who() {
      return super.who() * 2;
    }
  }
  class D extends C {}
  return D;
}

function heritageNull() {
  class N extends null {
    static k = 1;
  }
  return Object.getPrototypeOf(N.prototype) === null && N.k === 1;
}

function badHeritage() {
  try {
    class X extends 5 {}
    return X.name;
  } catch (error) {
    return error.constructor.name;
  }
}

function badKey() {
  const named = {
    toString() {
      throw new Error('key');
    },
  };
  try {
    class X {
      [named]() {}
    }
    return X.name;
  } catch (error) {
    return error.message;
  }
}

function staticThrows() {
  try {
    class X {
      static {
        throw new Error('static');
      }
    }
    return X.name;
  } catch (error) {
    return error.message;
  }
}

function expression(n) {
  return class Named {
    static n = n;
  };
}

let sum = 0;
let names = '';
for (let i = 0; i < 300; i++) {
  const A = members(i);
  const a = new A(i);
  a.g = i + 1;
  sum += a.m() + a.g + a[key]() + A.s() + A[`${key}s`]();
  const F = fields(i);
  const f = new F();
  sum += f.a + f[key] + F.b + F[`${key}b`] + F.c + (F.odd ?? 0) - (F.even ?? 0);
  const P = privates(i);
  sum += new P().read();
  const D = derived(i);
  sum += new D().who();
  const E = expression(i);
  sum += E.n;
  if (i === 299) {
    names = [
      plain().name, A.name, E.name, D.name, Object.keys(f).join(','),
      Object.getOwnPropertyNames(A.prototype).join(','), heritageNull(), badHeritage(),
      badKey(), staticThrows(), typeof Object.getOwnPropertyDescriptor(A.prototype, 'g').get,
      Object.getOwnPropertyDescriptor(A.prototype, 'm').enumerable,
    ].join(' ');
  }
}
var classMadeCompiledResult = `${sum} ${names}`;
