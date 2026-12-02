;; Arrays made in line by the optimizing tier, every element width, `array.new` forms, known and
;; unknown lengths.
(module
  (type $node (struct (field $val i32)))
  (type $bytes (array (mut i8)))
  (type $halves (array (mut i16)))
  (type $ints (array (mut i32)))
  (type $longs (array (mut i64)))
  (type $singles (array (mut f32)))
  (type $doubles (array (mut f64)))
  (type $refs (array (mut (ref null $node))))
  ;; The sum of an array's elements, read back as the engine reads them.
  (func $sum_bytes (param $a (ref $bytes)) (result i64)
    (local $i i32) (local $s i64)
    (loop $l (if (i32.lt_u (local.get $i) (array.len (local.get $a))) (then
      (local.set $s (i64.add (local.get $s) (i64.extend_i32_s (array.get_s $bytes (local.get $a) (local.get $i)))))
      (local.set $i (i32.add (local.get $i) (i32.const 1))) (br $l))))
    (i64.add (local.get $s) (i64.extend_i32_u (array.len (local.get $a)))))
  (func $sum_halves (param $a (ref $halves)) (result i64)
    (local $i i32) (local $s i64)
    (loop $l (if (i32.lt_u (local.get $i) (array.len (local.get $a))) (then
      (local.set $s (i64.add (local.get $s) (i64.extend_i32_u (array.get_u $halves (local.get $a) (local.get $i)))))
      (local.set $i (i32.add (local.get $i) (i32.const 1))) (br $l))))
    (i64.add (local.get $s) (i64.extend_i32_u (array.len (local.get $a)))))
  (func $sum_ints (param $a (ref $ints)) (result i64)
    (local $i i32) (local $s i64)
    (loop $l (if (i32.lt_u (local.get $i) (array.len (local.get $a))) (then
      (local.set $s (i64.add (local.get $s) (i64.extend_i32_s (array.get $ints (local.get $a) (local.get $i)))))
      (local.set $i (i32.add (local.get $i) (i32.const 1))) (br $l))))
    (i64.add (local.get $s) (i64.extend_i32_u (array.len (local.get $a)))))
  (func $sum_longs (param $a (ref $longs)) (result i64)
    (local $i i32) (local $s i64)
    (loop $l (if (i32.lt_u (local.get $i) (array.len (local.get $a))) (then
      (local.set $s (i64.add (local.get $s) (array.get $longs (local.get $a) (local.get $i))))
      (local.set $i (i32.add (local.get $i) (i32.const 1))) (br $l))))
    (i64.add (local.get $s) (i64.extend_i32_u (array.len (local.get $a)))))
  (func $sum_singles (param $a (ref $singles)) (result f64)
    (local $i i32) (local $s f64)
    (loop $l (if (i32.lt_u (local.get $i) (array.len (local.get $a))) (then
      (local.set $s (f64.add (local.get $s) (f64.promote_f32 (array.get $singles (local.get $a) (local.get $i)))))
      (local.set $i (i32.add (local.get $i) (i32.const 1))) (br $l))))
    (f64.add (local.get $s) (f64.convert_i32_u (array.len (local.get $a)))))
  (func $sum_doubles (param $a (ref $doubles)) (result f64)
    (local $i i32) (local $s f64)
    (loop $l (if (i32.lt_u (local.get $i) (array.len (local.get $a))) (then
      (local.set $s (f64.add (local.get $s) (array.get $doubles (local.get $a) (local.get $i))))
      (local.set $i (i32.add (local.get $i) (i32.const 1))) (br $l))))
    (f64.add (local.get $s) (f64.convert_i32_u (array.len (local.get $a)))))
  (func $sum_refs (param $a (ref $refs)) (result i64)
    (local $i i32) (local $s i64) (local $n (ref null $node))
    (loop $l (if (i32.lt_u (local.get $i) (array.len (local.get $a))) (then
      (local.set $n (array.get $refs (local.get $a) (local.get $i)))
      (if (ref.is_null (local.get $n))
        (then (local.set $s (i64.add (local.get $s) (i64.const 1000))))
        (else (local.set $s (i64.add (local.get $s) (i64.extend_i32_s (struct.get $node $val (local.get $n)))))))
      (local.set $i (i32.add (local.get $i) (i32.const 1))) (br $l))))
    (i64.add (local.get $s) (i64.extend_i32_u (array.len (local.get $a)))))
  ;; Each kind made each way, of length $n (known or not), filled with $v, summed back.
  (func (export "made") (param $n i32) (param $v i32) (result f64)
    (local $s i64) (local $f f64)
    (local.set $s (call $sum_bytes (array.new $bytes (local.get $v) (local.get $n))))
    (local.set $s (i64.add (local.get $s) (call $sum_bytes (array.new_default $bytes (local.get $n)))))
    (local.set $s (i64.add (local.get $s) (call $sum_halves (array.new $halves (local.get $v) (local.get $n)))))
    (local.set $s (i64.add (local.get $s) (call $sum_ints (array.new $ints (local.get $v) (local.get $n)))))
    (local.set $s (i64.add (local.get $s) (call $sum_ints (array.new_default $ints (local.get $n)))))
    (local.set $s (i64.add (local.get $s) (call $sum_longs (array.new $longs (i64.mul (i64.extend_i32_s (local.get $v)) (i64.const 0x100000001)) (local.get $n)))))
    (local.set $s (i64.add (local.get $s) (call $sum_refs (array.new $refs (struct.new $node (local.get $v)) (local.get $n)))))
    (local.set $s (i64.add (local.get $s) (call $sum_refs (array.new_default $refs (local.get $n)))))
    (local.set $f (call $sum_singles (array.new $singles (f32.convert_i32_s (local.get $v)) (local.get $n))))
    (local.set $f (f64.add (local.get $f) (call $sum_doubles (array.new $doubles (f64.div (f64.convert_i32_s (local.get $v)) (f64.const 4)) (local.get $n)))))
    (local.set $f (f64.add (local.get $f) (call $sum_doubles (array.new_default $doubles (local.get $n)))))
    (f64.add (f64.convert_i64_s (local.get $s)) (local.get $f)))
  ;; Lengths the code knows, nought, three, the most in line, and one past it.
  (func (export "known") (param $v i32) (result i64)
    (i64.add (i64.add
      (call $sum_ints (array.new $ints (local.get $v) (i32.const 0)))
      (call $sum_ints (array.new $ints (local.get $v) (i32.const 3))))
      (i64.add
        (call $sum_bytes (array.new $bytes (local.get $v) (i32.const 1000)))
        (call $sum_refs (array.new_default $refs (i32.const 1001))))))
  (func (export "fixed") (param $v i32) (result f64)
    (f64.add
      (f64.convert_i64_s (i64.add (i64.add (i64.add
        (call $sum_bytes (array.new_fixed $bytes 5 (local.get $v) (i32.const -1) (i32.const 200) (i32.const 3) (local.get $v)))
        (call $sum_halves (array.new_fixed $halves 3 (local.get $v) (i32.const 70000) (i32.const 7))))
        (i64.add (call $sum_ints (array.new_fixed $ints 0)) (call $sum_ints (array.new_fixed $ints 3 (local.get $v) (i32.const 2) (i32.const -3)))))
        (i64.add (call $sum_longs (array.new_fixed $longs 2 (i64.const -1) (i64.extend_i32_s (local.get $v))))
                 (call $sum_refs (array.new_fixed $refs 3 (struct.new $node (local.get $v)) (ref.null $node) (struct.new $node (i32.const 9)))))))
      (f64.add (call $sum_singles (array.new_fixed $singles 2 (f32.const 1.5) (f32.convert_i32_s (local.get $v))))
               (call $sum_doubles (array.new_fixed $doubles 3 (f64.const 0.25) (f64.convert_i32_s (local.get $v)) (f64.const -2))))))
  ;; `array.copy`, `count` halves of an array counting up from one, copied from `from` to `to` of
  ;; itself, overlapping either way, or of one twice as long, read back weighted by place.
  (func $counting (param $n i32) (result (ref $halves)) (local $a (ref $halves)) (local $i i32)
    (local.set $a (array.new_default $halves (local.get $n)))
    (loop $l (if (i32.lt_u (local.get $i) (local.get $n)) (then
      (array.set $halves (local.get $a) (local.get $i) (i32.add (local.get $i) (i32.const 1)))
      (local.set $i (i32.add (local.get $i) (i32.const 1))) (br $l))))
    (local.get $a))
  (func $weighed (param $a (ref $halves)) (result i64) (local $i i32) (local $s i64)
    (loop $l (if (i32.lt_u (local.get $i) (array.len (local.get $a))) (then
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (local.set $s (i64.add (local.get $s)
        (i64.mul (i64.extend_i32_u (array.get_u $halves (local.get $a) (i32.sub (local.get $i) (i32.const 1)))) (i64.extend_i32_u (local.get $i)))))
      (br $l))))
    (local.get $s))
  (func (export "copied") (param $n i32) (param $to i32) (param $from i32) (param $count i32) (param $other i32) (result i64)
    (local $a (ref $halves))
    (local.set $a (call $counting (local.get $n)))
    (array.copy $halves $halves (local.get $a) (local.get $to)
      (if (result (ref $halves)) (local.get $other) (then (call $counting (i32.shl (local.get $n) (i32.const 1)))) (else (local.get $a)))
      (local.get $from) (local.get $count))
    (call $weighed (local.get $a)))
  ;; `array.copy` of nothing, which checks the destination's null and range before the source's,
  ;; each array of ten present where `nulls` leaves it, bit one the destination's, bit two the
  ;; source's. One where nothing traps.
  (func (export "nothing") (param $nulls i32) (param $to i32) (param $from i32) (result i32)
    (array.copy $halves $halves
      (if (result (ref null $halves)) (i32.and (local.get $nulls) (i32.const 1))
        (then (ref.null $halves)) (else (array.new_default $halves (i32.const 10))))
      (local.get $to)
      (if (result (ref null $halves)) (i32.and (local.get $nulls) (i32.const 2))
        (then (ref.null $halves)) (else (array.new_default $halves (i32.const 10))))
      (local.get $from) (i32.const 0))
    (i32.const 1))
)
