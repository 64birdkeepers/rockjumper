;; Array loops whose bounds checks the optimizing tier drops (`opt::range`), beside the ones it must
;; keep.
(module
  (type $ints (array (mut i32)))
  (func (export "make") (param $n i32) (result (ref $ints))
    (local $a (ref $ints)) (local $i i32)
    (local.set $a (array.new_default $ints (local.get $n)))
    (loop $l
      (if (i32.lt_s (local.get $i) (local.get $n))
        (then
          (array.set $ints (local.get $a) (local.get $i) (i32.add (i32.mul (local.get $i) (i32.const 3)) (i32.const 1)))
          (local.set $i (i32.add (local.get $i) (i32.const 1)))
          (br $l))))
    (local.get $a))
  (func (export "below") (param $a (ref null $ints)) (result i32)
    (local $i i32) (local $s i32)
    (loop $l
      (if (i32.lt_s (local.get $i) (array.len (local.get $a)))
        (then
          (local.set $s (i32.add (local.get $s) (array.get $ints (local.get $a) (local.get $i))))
          (local.set $i (i32.add (local.get $i) (i32.const 1)))
          (br $l))))
    (local.get $s))
  (func (export "upto") (param $a (ref null $ints)) (result i32)
    (local $i i32) (local $s i32)
    (loop $l
      (if (i32.le_s (local.get $i) (array.len (local.get $a)))
        (then
          (local.set $s (i32.add (local.get $s) (array.get $ints (local.get $a) (local.get $i))))
          (local.set $i (i32.add (local.get $i) (i32.const 1)))
          (br $l))))
    (local.get $s))
  (func (export "from") (param $a (ref null $ints)) (param $start i32) (result i32)
    (local $i i32) (local $s i32)
    (local.set $i (local.get $start))
    (loop $l
      (if (i32.lt_s (local.get $i) (array.len (local.get $a)))
        (then
          (local.set $s (i32.add (local.get $s) (array.get $ints (local.get $a) (local.get $i))))
          (local.set $i (i32.add (local.get $i) (i32.const 1)))
          (br $l))))
    (local.get $s))
  (func (export "other") (param $a (ref null $ints)) (param $b (ref null $ints)) (result i32)
    (local $i i32) (local $s i32)
    (loop $l
      (if (i32.lt_s (local.get $i) (array.len (local.get $a)))
        (then
          (local.set $s (i32.add (local.get $s) (array.get $ints (local.get $b) (local.get $i))))
          (local.set $i (i32.add (local.get $i) (i32.const 1)))
          (br $l))))
    (local.get $s))
  (func (export "upton") (param $a (ref null $ints)) (param $n i32) (result i32)
    (local $i i32) (local $s i32)
    (loop $l
      (if (i32.lt_s (local.get $i) (local.get $n))
        (then
          (local.set $s (i32.add (local.get $s) (array.get $ints (local.get $a) (local.get $i))))
          (local.set $i (i32.add (local.get $i) (i32.const 1)))
          (br $l))))
    (local.get $s))
)
