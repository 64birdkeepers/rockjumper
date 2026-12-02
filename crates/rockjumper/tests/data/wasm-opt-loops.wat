;; A loop whose way round is a conditional branch, the phi it carries read after it
;; (`tests/wasm_opt/cases.rs`), what the allocator got wrong when the branch went straight back.
(module
  (memory (export "mem") 1)
  ;; a linked list walk, mem[p] is next, returns last node
  (func (export "walk") (param $p i32) (result i32) (local $a i32) (local $b i32)
    (local.set $b (local.get $p))
    (loop $l
      (local.get $b) (local.tee $a) (i32.load) (local.tee $b) (br_if $l))
    (local.get $a))
  (func (export "sel") (param $c i32) (result i32)
    (select (i32.const 1132) (i32.const 1136) (i32.eq (local.get $c) (i32.const 1001))))
  (func (export "rmw") (param $p i32) (result i32)
    (i32.store (i32.const 1108) (i32.add (i32.load (i32.const 1108)) (i32.const 1)))
    (i32.store offset=16 (local.get $p) (i32.or (i32.load offset=16 (local.get $p)) (i32.const 2)))
    (i32.add (i32.load (i32.const 1108)) (i32.load offset=16 (local.get $p))))
  (func (export "sel2") (param $p i32) (result i32) (local $x i32)
    (local.get $p)
    (i32.const 1124) (i32.load) (local.tee $x)
    (i32.load offset=8 (local.get $p))
    (i32.load offset=8 (local.get $x))
    (i32.gt_s)
    (select))
  (func (export "brret") (param $a i32) (result i32) (local $r i32)
    (block $b1
      (block $b2
        (br_if $b2 (i32.eqz (local.get $a)))
        (local.set $r (i32.const 7))
        (br_if $b1 (i32.gt_s (local.get $a) (i32.const 5)))
        (return (i32.const 99)))
      (local.set $r (i32.const 3)))
    (local.get $r))
  ;; loops that never end, for a host to stop, one whose way round is a plain branch after a test
  ;; at its head, one whose way round is the conditional branch itself
  (func (export "spin") (param $n i32) (result i32) (local $i i32)
    (block $out
      (loop $l
        (br_if $out (i32.eq (local.get $i) (local.get $n)))
        (local.set $i (i32.and (i32.add (local.get $i) (i32.const 1)) (i32.const 1023)))
        (br $l)))
    (local.get $i))
  (func (export "spin2") (param $n i32) (result i32) (local $i i32)
    (loop $l
      (local.set $i (i32.and (i32.add (local.get $i) (i32.const 1)) (i32.const 1023)))
      (br_if $l (i32.ne (local.get $i) (local.get $n))))
    (local.get $i))
)
