;; Loops that go round by other than `br`, `br_if` and `br_table`, counting to their bound or for
;; ever.
(module
  (tag $t)
  ;; `br_on_null` alone takes it round, while the reference is null
  (func (export "on_null") (param $r anyref) (param $n i32) (result i32) (local $i i32)
    (block $out
      (loop $l
        (local.set $i (i32.and (i32.add (local.get $i) (i32.const 1)) (i32.const 1023)))
        (br_if $out (i32.eq (local.get $i) (local.get $n)))
        (br_on_null $l (local.get $r))
        (drop)))
    (local.get $i))
  ;; `br_on_non_null`, to a loop that takes the reference
  (func (export "on_non_null") (param $r anyref) (param $n i32) (result i32) (local $i i32)
    (block $out
      (local.get $r)
      (ref.as_non_null)
      (loop $l (param (ref any))
        (drop)
        (local.set $i (i32.and (i32.add (local.get $i) (i32.const 1)) (i32.const 1023)))
        (br_if $out (i32.eq (local.get $i) (local.get $n)))
        (br_on_non_null $l (local.get $r))))
    (local.get $i))
  ;; `br_on_cast`, to a loop that takes what the cast made
  (func (export "on_cast") (param $r anyref) (param $n i32) (result i32) (local $i i32)
    (block $out
      (ref.i31 (i32.const 0))
      (loop $l (param (ref i31))
        (drop)
        (local.set $i (i32.and (i32.add (local.get $i) (i32.const 1)) (i32.const 1023)))
        (br_if $out (i32.eq (local.get $i) (local.get $n)))
        (br_on_cast $l anyref (ref i31) (local.get $r))
        (drop)))
    (local.get $i))
  ;; a clause of a `try_table` inside the loop catches to the loop's label
  (func (export "caught") (param $n i32) (result i32) (local $i i32)
    (loop $l
      (local.set $i (i32.and (i32.add (local.get $i) (i32.const 1)) (i32.const 1023)))
      (if (i32.ne (local.get $i) (local.get $n))
        (then (try_table (catch $t $l) (throw $t)))))
    (local.get $i))
)
