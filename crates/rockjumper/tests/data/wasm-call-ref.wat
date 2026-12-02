(module
  (type $t (func (param i32) (result i32)))
  (import "env" "other" (global $other (ref null $t)))
  (func $a (type $t) (i32.add (local.get 0) (i32.const 1)))
  (func $b (type $t) (i32.mul (local.get 0) (i32.const 2)))
  (elem declare func $a $b)
  (func (export "a") (type $t) (call $a (local.get 0)))
  ;; one call_ref site, its callee $a, $b or the other instance's function in turn
  (func (export "run") (param $n i32) (result i32)
    (local $i i32) (local $sum i32) (local $f (ref null $t))
    (loop $l
      (local.set $f (ref.func $a))
      (if (i32.eq (i32.rem_u (local.get $i) (i32.const 3)) (i32.const 1)) (then (local.set $f (ref.func $b))))
      (if (i32.eq (i32.rem_u (local.get $i) (i32.const 3)) (i32.const 2)) (then (local.set $f (global.get $other))))
      (local.set $sum (i32.add (local.get $sum) (call_ref $t (local.get $i) (local.get $f))))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $l (i32.lt_u (local.get $i) (local.get $n))))
    (local.get $sum)))
