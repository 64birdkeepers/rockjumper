class Unused {
  constructor() {
    this.a = 1;
  }
  method() {
    return 1;
  }
}
class NoCtor {
  method() {
    return 2;
  }
}
class Made {
  field = 1;
  static count = 0;
  set value(v) {
    this.v = v;
  }
}
new NoCtor();
const made = new Made();
made.value = 3;
class Child extends Made {
  run() {
    return super.field;
  }
}
new Child().run();
