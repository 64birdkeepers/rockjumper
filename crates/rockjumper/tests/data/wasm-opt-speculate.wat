;; Table calls the optimizing tier inlines for counted targets, changed, empty and out of range
;; slots still calling right.
(module
  (type $t (func (param i32) (result i32)))
  (table $tab 4 funcref)
  (elem (i32.const 0) $double $square $neg)
  (func $double (type $t) (i32.mul (local.get 0) (i32.const 2)))
  (func $square (type $t) (i32.mul (local.get 0) (local.get 0)))
  (func $neg (type $t) (i32.sub (i32.const 0) (local.get 0)))
  (func $add1 (param i32) (result i32) (i32.add (local.get 0) (i32.const 1)))
  (func (export "one") (param $slot i32) (param $x i32) (result i32)
    (i32.add (call_indirect (type $t) (local.get $x) (local.get $slot)) (call $add1 (local.get $x))))
  (func (export "two") (param $slot i32) (param $x i32) (result i32)
    (i32.add (call_indirect (type $t) (local.get $x) (local.get $slot)) (call $add1 (local.get $x))))
  (func (export "set") (param $slot i32) (param $to i32)
    (table.set $tab (local.get $slot) (table.get $tab (local.get $to)))))
