// Buffers that change length by `resize`, `transfer` and growth, keeping their bytes, zeroing new
// room and updating views.
let t = 0;
const mix = (n) => { t = (t * 31 + (n | 0)) | 0; };
const bytes = (view) => { mix(view.length); for (let i = 0; i < view.length; i++) mix(view[i]); };
const attempt = (f) => { try { mix(f()); } catch (e) { for (const ch of e.constructor.name) mix(ch.charCodeAt(0)); } };
const fill = (view, from) => { for (let i = 0; i < view.length; i++) view[i] = (from + i * 7) & 0xff; };

// `resize`, up and down, with a view that tracks the length and one that does not.
for (let round = 0; round < 500; round++) {
  const b = new ArrayBuffer(8, { maxByteLength: 64 });
  const tracking = new Uint8Array(b);
  const fixed = new Uint8Array(b, 0, 4);
  const view = new DataView(b);
  fill(tracking, round);
  mix(b.byteLength); mix(b.maxByteLength); mix(b.resizable ? 1 : 0);
  b.resize(40);
  bytes(tracking); bytes(fixed); mix(view.byteLength); mix(view.getUint8(3)); mix(view.getUint8(39));
  b.resize(6);
  bytes(tracking); bytes(fixed); mix(b.byteLength);
  // Grown again, the bytes past the shrink are gone and their room is zero.
  b.resize(24);
  bytes(tracking);
  b.resize(0);
  bytes(tracking); attempt(() => fixed.length);
  b.resize(64);
  bytes(new Uint8Array(b, 60));
  // Past the cap, and a fraction, a negative, a string and `undefined` of a length.
  attempt(() => b.resize(65));
  attempt(() => b.resize(-1));
  attempt(() => b.resize(1.5));
  attempt(() => b.resize("8"));
  attempt(() => b.resize());
  attempt(() => b.resize({ valueOf() { return 16; } }));
  bytes(new Uint8Array(b));
}

// A buffer that cannot be resized, and one that is detached.
for (let round = 0; round < 500; round++) {
  const plain = new ArrayBuffer(8);
  mix(plain.maxByteLength); mix(plain.resizable ? 1 : 0);
  attempt(() => plain.resize(16));
  attempt(() => ArrayBuffer.prototype.resize.call({}, 8));
  attempt(() => ArrayBuffer.prototype.resize.call(new SharedArrayBuffer(8), 8));
  const gone = new ArrayBuffer(8, { maxByteLength: 16 });
  gone.transfer();
  attempt(() => gone.resize(16));
  attempt(() => gone.byteLength);
  attempt(() => gone.maxByteLength);
  attempt(() => new Uint8Array(gone).length);
}

// `transfer` and `transferToFixedLength`.
for (let round = 0; round < 500; round++) {
  const source = new Uint8Array(12);
  fill(source, round);
  const kept = [...source];
  const longer = new Uint8Array(source.buffer.transfer(20));
  bytes(longer); mix(longer.buffer.resizable ? 1 : 0); mix(longer.buffer.maxByteLength);
  for (let i = 0; i < kept.length; i++) mix(longer[i] === kept[i] ? 1 : 0);
  attempt(() => source.length);

  const shorter = new Uint8Array(longer.buffer.transfer(5));
  bytes(shorter);
  const same = new Uint8Array(shorter.buffer.transfer());
  bytes(same);
  const empty = new Uint8Array(same.buffer.transfer(0));
  bytes(empty);

  // A resizable buffer transferred stays resizable with its own cap, and loses it on the way to a
  // fixed length.
  const growable = new ArrayBuffer(4, { maxByteLength: 16 });
  fill(new Uint8Array(growable), round);
  const moved = growable.transfer(12);
  mix(moved.resizable ? 1 : 0); mix(moved.maxByteLength); bytes(new Uint8Array(moved));
  attempt(() => moved.transfer(17));
  const settled = moved.transferToFixedLength(6);
  mix(settled.resizable ? 1 : 0); mix(settled.maxByteLength); bytes(new Uint8Array(settled));
  const stretched = settled.transferToFixedLength(9);
  bytes(new Uint8Array(stretched));
  attempt(() => settled.byteLength);
  attempt(() => ArrayBuffer.prototype.transfer.call({}));
  attempt(() => ArrayBuffer.prototype.transfer.call(new SharedArrayBuffer(4)));
  attempt(() => new ArrayBuffer(4).transfer(-1));
  attempt(() => new ArrayBuffer(4).transfer(1.5));
  // The length is coerced before the buffer is looked at, a `valueOf` that detaches it decides
  // which error comes out.
  const racing = new ArrayBuffer(8);
  attempt(() => racing.transfer({ valueOf() { racing.transfer(); return 4; } }));
}

// A growable `SharedArrayBuffer`.
for (let round = 0; round < 500; round++) {
  const s = new SharedArrayBuffer(8, { maxByteLength: 32 });
  const view = new Uint8Array(s);
  fill(view, round);
  mix(s.byteLength); mix(s.maxByteLength); mix(s.growable ? 1 : 0);
  s.grow(24);
  bytes(new Uint8Array(s)); mix(view.length);
  attempt(() => s.grow(16));
  attempt(() => s.grow(33));
  attempt(() => s.grow(-1));
  attempt(() => SharedArrayBuffer.prototype.grow.call(new ArrayBuffer(8, { maxByteLength: 16 }), 16));
  attempt(() => new SharedArrayBuffer(8).grow(16));
  const i32 = new Int32Array(s);
  Atomics.store(i32, 0, round);
  mix(Atomics.load(i32, 0)); mix(Atomics.add(i32, 1, 5)); mix(i32.length);
  bytes(new Uint8Array(s.slice(20, 24)));
}

// The lengths themselves.
for (let round = 0; round < 500; round++) {
  attempt(() => new ArrayBuffer(8, { maxByteLength: 4 }).byteLength);
  attempt(() => new ArrayBuffer(-1).byteLength);
  attempt(() => new ArrayBuffer(8, { maxByteLength: -1 }).byteLength);
  attempt(() => new ArrayBuffer(8, { maxByteLength: 2 ** 54 }).byteLength);
  attempt(() => new SharedArrayBuffer(8, { maxByteLength: 4 }).byteLength);
  attempt(() => new ArrayBuffer(8, { maxByteLength: { valueOf() { return 16; } } }).maxByteLength);
  attempt(() => new ArrayBuffer(8, { get maxByteLength() { return 16; } }).maxByteLength);
  attempt(() => new ArrayBuffer(8, 7).maxByteLength);
  attempt(() => new ArrayBuffer(8, null).maxByteLength);
  attempt(() => new ArrayBuffer(8, undefined).maxByteLength);
}

print(t);
