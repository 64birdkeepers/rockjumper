;; `array.copy` between arrays whose reference elements differ in width, four-byte handles into
;; eight-byte values.
(module
  (type $A (struct (field (mut i32))))
  (type $narrow (array (mut (ref null $A))))   ;; four-byte handle cells
  (type $wide   (array (mut (ref null any))))  ;; eight-byte value cells
  (func (export "check") (result i32)
    (local $na (ref null $narrow))
    (local $wa (ref null $wide))
    (local.set $na (array.new_fixed $narrow 2
      (struct.new $A (i32.const 100))
      (struct.new $A (i32.const 200))))
    (local.set $wa (array.new_default $wide (i32.const 2)))
    (array.copy $wide $narrow (local.get $wa) (i32.const 0) (local.get $na) (i32.const 0) (i32.const 2))
    (i32.add
      (i32.mul (i32.const 1000)
        (struct.get $A 0 (ref.cast (ref $A) (array.get $wide (local.get $wa) (i32.const 0)))))
      (struct.get $A 0 (ref.cast (ref $A) (array.get $wide (local.get $wa) (i32.const 1)))))))
