;; Indices wrapping round thirty-two bits, each 16 as a low word, which x86-64 must not widen as
;; sixty-four bits.
(module
  (memory (export "memory") 1)
  (func (export "fill")
    (i32.store (i32.const 16) (i32.const 1234567))
    (f64.store (i32.const 24) (f64.const 2.5)))
  (func (export "add") (param i32 i32) (result i32) (i32.load (i32.add (local.get 0) (local.get 1))))
  (func (export "sub") (param i32 i32) (result i32) (i32.load (i32.sub (local.get 0) (local.get 1))))
  (func (export "mul") (param i32 i32) (result i32) (i32.load (i32.mul (local.get 0) (local.get 1))))
  (func (export "shl") (param i32 i32) (result i32) (i32.load (i32.shl (local.get 0) (local.get 1))))
  (func (export "shlk") (param i32) (result i32) (i32.load (i32.shl (local.get 0) (i32.const 2))))
  (func (export "addk") (param i32) (result i32) (i32.load (i32.add (local.get 0) (i32.const 24))))
  (func (export "subk") (param i32) (result i32) (i32.load (i32.sub (local.get 0) (i32.const -24))))
  (func (export "big") (param i32) (result i32) (i32.load (i32.add (local.get 0) (i32.const 0x7ffffff0))))
  (func (export "mulk") (param i32) (result i32) (i32.load (i32.mul (local.get 0) (i32.const 6))))
  ;; A counter round a loop, a quarter of the space a turn, back at 16 after four.
  (func (export "round") (param i32 i32) (result i32)
    (loop $again
      (local.set 0 (i32.add (local.get 0) (i32.const 0x40000000)))
      (local.set 1 (i32.sub (local.get 1) (i32.const 1)))
      (br_if $again (local.get 1)))
    (i32.load (local.get 0)))
  ;; One of two wrapped words selected, a store through one, a float read through one, and one
  ;; past an offset.
  (func (export "pick") (param i32 i32 i32) (result i32)
    (i32.load (select (i32.add (local.get 0) (local.get 1)) (i32.sub (local.get 0) (local.get 1)) (local.get 2))))
  (func (export "store") (param i32 i32 i32) (result i32)
    (i32.store (i32.add (local.get 0) (local.get 1)) (local.get 2))
    (i32.load (i32.const 16)))
  (func (export "float") (param i32 i32) (result f64) (f64.load (i32.add (local.get 0) (local.get 1))))
  (func (export "offset") (param i32 i32) (result i32) (i32.load offset=8 (i32.add (local.get 0) (local.get 1))))
  ;; A callee's answer as the index, its top half is the callee's to leave as it likes.
  (func $wide (param i64) (result i32) (i32.wrap_i64 (i64.add (local.get 0) (i64.const 0x100000000))))
  (func (export "called") (param i32) (result i32) (i32.load (call $wide (i64.extend_i32_u (local.get 0))))))
