;; A compact cell's reference read only for its address is its handle (`opt::handles`), field
;; chains, a null in one, casts of a field that may hold null, and the reference that leaves whole.
(module
  (type $n (sub (struct (field i32) (field (mut (ref null $n))))))
  (type $m (sub final $n (struct (field i32) (field (mut (ref null $n))) (field i32))))
  (type $longs (array (mut i64)))
  (type $pair (struct (field i32) (field (ref $n))))
  (func (export "mk") (param i32 (ref null $n)) (result (ref $n))
    (struct.new $n (local.get 0) (local.get 1)))
  (func (export "mkm") (param i32 (ref null $n) i32) (result (ref $n))
    (struct.new $m (local.get 0) (local.get 1) (local.get 2)))
  ;; The value two links on, each link read for its address alone.
  (func (export "third") (param (ref $n)) (result i32)
    (struct.get $n 0 (struct.get $n 1 (struct.get $n 1 (local.get 0)))))
  ;; Whether the next is null, through a cast of the field that lets null by.
  (func (export "next_null") (param (ref $n)) (result i32)
    (ref.is_null (ref.cast (ref null $m) (struct.get $n 1 (local.get 0)))))
  ;; The next's third field, through a cast that does not let null by.
  (func (export "next_extra") (param (ref $n)) (result i32)
    (struct.get $m 2 (ref.cast (ref $m) (struct.get $n 1 (local.get 0)))))
  ;; Whether the next is a `$m`, a test of the field.
  (func (export "next_is_m") (param (ref $n)) (result i32)
    (ref.test (ref $m) (struct.get $n 1 (local.get 0))))
  ;; The next itself, which leaves whole.
  (func (export "next") (param (ref $n)) (result (ref null $n))
    (struct.get $n 1 (local.get 0)))
  ;; The sum along the chain, the link read for its address and kept for the next turn.
  (func (export "sum") (param $at (ref null $n)) (result i32) (local $total i32)
    (block $done
      (loop $next
        (br_if $done (ref.is_null (local.get $at)))
        (local.set $total (i32.add (local.get $total) (struct.get $n 0 (ref.as_non_null (local.get $at)))))
        (local.set $at (struct.get $n 1 (ref.as_non_null (local.get $at))))
        (br $next)))
    (local.get $total))
  ;; An element's low half read right after it, and one read before a store to it and wrapped
  ;; after, the old value's low half, not the new one's.
  (func (export "low_halves") (param $x i64) (result i32) (local $a (ref $longs)) (local $old i64)
    (local.set $a (array.new $longs (local.get $x) (i32.const 4)))
    (local.set $old (array.get $longs (local.get $a) (i32.const 1)))
    (array.set $longs (local.get $a) (i32.const 1) (i64.const 9))
    (i32.add
      (i32.mul (i32.wrap_i64 (local.get $old)) (i32.const 100))
      (i32.wrap_i64 (array.get $longs (local.get $a) (i32.const 1)))))
  (func (export "pair") (param i32 (ref $n)) (result (ref $pair))
    (struct.new $pair (local.get 0) (local.get 1)))
  ;; A pair's link read only on turns the pair is not null, so lifting must not read through null
  ;; (`WasmBody::proven`).
  (func (export "guarded") (param $p (ref null $pair)) (param $turns i32) (result i32) (local $total i32)
    (block $done
      (loop $next
        (br_if $done (i32.eqz (local.get $turns)))
        (local.set $turns (i32.sub (local.get $turns) (i32.const 1)))
        (if (i32.eqz (ref.is_null (local.get $p)))
          (then (local.set $total (i32.add (local.get $total)
            (struct.get $n 0 (struct.get $pair 1 (ref.as_non_null (local.get $p))))))))
        (br $next)))
    (local.get $total))
  ;; The sum along the chain past the first link, every value the loop carries is a field's.
  (func (export "sum_after") (param (ref $n)) (result i32) (local $at (ref null $n)) (local $total i32)
    (local.set $at (struct.get $n 1 (local.get 0)))
    (block $done
      (loop $next
        (br_if $done (ref.is_null (local.get $at)))
        (local.set $total (i32.add (local.get $total) (struct.get $n 0 (ref.as_non_null (local.get $at)))))
        (local.set $at (struct.get $n 1 (ref.as_non_null (local.get $at))))
        (br $next)))
    (local.get $total))
  ;; Whether two cells' nexts are one, and whether the first's is null, their handles compared.
  (func (export "same_next") (param (ref $n) (ref $n)) (result i32)
    (i32.add
      (ref.eq (struct.get $n 1 (local.get 0)) (struct.get $n 1 (local.get 1)))
      (i32.shl (ref.is_null (struct.get $n 1 (local.get 0))) (i32.const 1))))
)
