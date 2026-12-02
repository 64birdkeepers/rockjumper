;; The optimizing tier's Wasm GC, structs and arrays, the barrier, casts, `i31`, null traps, globals
;; and `call_ref`.
(module
  (type $node (sub (struct (field $val (mut i32)) (field $next (mut (ref null $node))) (field $tag i64))))
  (type $sub (sub final $node (struct (field $val (mut i32)) (field $next (mut (ref null $node))) (field $tag i64) (field $extra (mut f64)))))
  (type $vec (struct (field $x (mut f32)) (field $y (mut f32))))
  (type $ints (array (mut i32)))
  (type $bytes (array (mut i8)))
  (type $refs (array (mut (ref null $node))))
  (type $longs (array i64))
  (global $g (mut (ref null $node)) (ref.null $node))
  (type $binop (func (param i32 i32) (result i32)))
  (func $add (type $binop) (i32.add (local.get 0) (local.get 1)))
  (func $sub (type $binop) (i32.sub (local.get 0) (local.get 1)))
  (elem declare func $add $sub)

  ;; The constructors, in the baseline.
  (func $new_node (export "new_node") (param $val i32) (param $next (ref null $node)) (result (ref $node))
    (struct.new $node (local.get $val) (local.get $next) (i64.mul (i64.extend_i32_s (local.get $val)) (i64.const 3))))
  (func (export "new_sub") (param $val i32) (param $next (ref null $node)) (param $extra f64) (result (ref $sub))
    (struct.new $sub (local.get $val) (local.get $next) (i64.const -7) (local.get $extra)))
  (func (export "new_vec") (param f32 f32) (result (ref $vec)) (struct.new $vec (local.get 0) (local.get 1)))
  (func (export "new_ints") (param i32) (result (ref $ints)) (array.new_default $ints (local.get 0)))
  (func (export "new_bytes") (param i32) (result (ref $bytes)) (array.new_default $bytes (local.get 0)))
  (func (export "new_refs") (param i32) (result (ref $refs)) (array.new_default $refs (local.get 0)))
  (func (export "new_longs") (param i32) (result (ref $longs)) (array.new $longs (i64.const 0x123456789) (local.get 0)))

  ;; The rest, the optimizing tier's.
  (func (export "sum_list") (param $n (ref null $node)) (result i32)
    (local $sum i32)
    (block $done
      (loop $next
        (local.set $sum (i32.add (local.get $sum) (struct.get $node $val (br_on_null $done (local.get $n)))))
        (local.set $n (struct.get $node $next (local.get $n)))
        (br $next)))
    (local.get $sum))
  (func (export "bump_list") (param $n (ref null $node)) (param $by i32)
    (loop $next
      (if (i32.eqz (ref.is_null (local.get $n)))
        (then
          (struct.set $node $val (local.get $n) (i32.add (struct.get $node $val (local.get $n)) (local.get $by)))
          (local.set $n (struct.get $node $next (local.get $n)))
          (br $next)))))
  ;; Stores a young node into an old one, then makes garbage, the barrier keeps the young one.
  (func (export "relink") (param $a (ref null $node)) (param $b (ref null $node)) (param $junk i32) (result i32)
    (struct.set $node $next (local.get $a) (local.get $b))
    (loop $more
      (if (i32.gt_s (local.get $junk) (i32.const 0))
        (then
          (drop (call $new_node (local.get $junk) (ref.null $node)))
          (local.set $junk (i32.sub (local.get $junk) (i32.const 1)))
          (br $more))))
    (struct.get $node $val (struct.get $node $next (local.get $a))))
  (func (export "count_subs") (param $n (ref null $node)) (result i32)
    (local $subs i32) (local $nodes i32)
    (block $done
      (loop $next
        (drop (br_on_null $done (local.get $n)))
        (local.set $subs (i32.add (local.get $subs) (ref.test (ref $sub) (local.get $n))))
        (local.set $nodes (i32.add (local.get $nodes) (ref.test (ref $node) (local.get $n))))
        (local.set $n (struct.get $node $next (local.get $n)))
        (br $next)))
    (i32.add (i32.mul (local.get $subs) (i32.const 1000)) (local.get $nodes)))
  (func (export "extra_or") (param $n (ref null $node)) (param $d f64) (result f64)
    (block $not (result (ref null $node))
      (br_on_cast_fail $not (ref null $node) (ref $sub) (local.get $n))
      (return (struct.get $sub $extra)))
    (drop)
    (local.get $d))
  (func (export "cast_sub") (param $n (ref null $node)) (result f64)
    (struct.get $sub $extra (ref.cast (ref $sub) (local.get $n))))
  (func (export "any_is_struct") (param $a anyref) (result i32)
    (i32.add (ref.test (ref struct) (local.get $a)) (i32.mul (ref.test (ref i31) (local.get $a)) (i32.const 10))))
  (func (export "tag_of") (param $n (ref $node)) (result i64) (struct.get $node $tag (local.get $n)))
  (func (export "val_of") (param $n (ref null $node)) (result i32) (struct.get $node $val (local.get $n)))
  (func (export "same") (param $a (ref null $node)) (param $b (ref null $node)) (result i32) (ref.eq (local.get $a) (local.get $b)))
  (func (export "nn") (param $n (ref null $node)) (result (ref $node)) (ref.as_non_null (local.get $n)))
  (func (export "pick") (param $a (ref null $node)) (param $b (ref null $node)) (param $c i32) (result (ref null $node))
    (select (result (ref null $node)) (local.get $a) (local.get $b) (local.get $c)))
  (func (export "set_g") (param $n (ref null $node)) (global.set $g (local.get $n)))
  (func (export "get_g") (result (ref null $node)) (global.get $g))
  (func (export "mix") (param $a i32) (param $n (ref null $node)) (param $d f64) (param $m (ref null $node)) (result f64)
    (f64.add (f64.add (f64.convert_i32_s (local.get $a)) (local.get $d))
      (f64.convert_i32_s (i32.add (call $sum_of (local.get $n)) (struct.get $node $val (local.get $m))))))
  (func $sum_of (param $n (ref null $node)) (result i32)
    (if (result i32) (ref.is_null (local.get $n)) (then (i32.const 0)) (else (struct.get $node $val (local.get $n)))))
  (func (export "norm") (param $v (ref $vec)) (result f32)
    (struct.set $vec $x (local.get $v) (f32.mul (struct.get $vec $x (local.get $v)) (f32.const 2)))
    (f32.sqrt (f32.add (f32.mul (struct.get $vec $x (local.get $v)) (struct.get $vec $x (local.get $v)))
                       (f32.mul (struct.get $vec $y (local.get $v)) (struct.get $vec $y (local.get $v))))))
  (func (export "fill_ints") (param $a (ref $ints)) (param $k i32)
    (local $i i32)
    (loop $next
      (if (i32.lt_u (local.get $i) (array.len (local.get $a)))
        (then
          (array.set $ints (local.get $a) (local.get $i) (i32.mul (local.get $i) (local.get $k)))
          (local.set $i (i32.add (local.get $i) (i32.const 1)))
          (br $next)))))
  (func (export "sum_ints") (param $a (ref $ints)) (result i32)
    (local $i i32) (local $sum i32)
    (loop $next
      (if (i32.lt_u (local.get $i) (array.len (local.get $a)))
        (then
          (local.set $sum (i32.add (local.get $sum) (array.get $ints (local.get $a) (local.get $i))))
          (local.set $i (i32.add (local.get $i) (i32.const 1)))
          (br $next))))
    (local.get $sum))
  (func (export "int_at") (param $a (ref null $ints)) (param $i i32) (result i32) (array.get $ints (local.get $a) (local.get $i)))
  (func (export "bytes") (param $b (ref $bytes)) (param $i i32) (param $v i32) (result i32)
    (array.set $bytes (local.get $b) (local.get $i) (local.get $v))
    (i32.add (i32.mul (array.get_s $bytes (local.get $b) (local.get $i)) (i32.const 1000)) (array.get_u $bytes (local.get $b) (local.get $i))))
  (func (export "put") (param $r (ref $refs)) (param $i i32) (param $n (ref null $node)) (array.set $refs (local.get $r) (local.get $i) (local.get $n)))
  (func (export "get") (param $r (ref $refs)) (param $i i32) (result (ref null $node)) (array.get $refs (local.get $r) (local.get $i)))
  (func (export "long_sum") (param $l (ref $longs)) (result i64)
    (local $i i32) (local $sum i64)
    (loop $next
      (if (i32.lt_u (local.get $i) (array.len (local.get $l)))
        (then
          (local.set $sum (i64.add (local.get $sum) (array.get $longs (local.get $l) (local.get $i))))
          (local.set $i (i32.add (local.get $i) (i32.const 1)))
          (br $next))))
    (local.get $sum))
  (func (export "i31") (param $x i32) (result i32)
    (i32.add (i31.get_s (ref.i31 (local.get $x))) (i31.get_u (ref.i31 (local.get $x)))))
  (func (export "i31_null") (result i32) (i31.get_s (ref.null i31)))
  ;; `call_ref` by the site's cache, the same callee, then the other, and on null.
  (func (export "apply") (param $which i32) (param $a i32) (param $b i32) (result i32)
    (call_ref $binop (local.get $a) (local.get $b)
      (select (result (ref $binop)) (ref.func $add) (ref.func $sub) (local.get $which))))
  (func (export "apply_null") (result i32) (call_ref $binop (i32.const 1) (i32.const 2) (ref.null $binop)))

  ;; Loops whose null checks and field reads leave them (`opt::hoist::WasmLifts`), and fields read
  ;; again (`opt::loads`).
  (type $box (struct (field $data (mut (ref null $ints))) (field $limit (mut i32))))
  (func (export "new_box") (param $a (ref null $ints)) (param $limit i32) (result (ref $box))
    (struct.new $box (local.get $a) (local.get $limit)))
  ;; The box's array, its null check and its length in the test of every turn, and read again in
  ;; the body, a null box or a null array traps all the same.
  (func (export "find") (param $b (ref null $box)) (param $key i32) (result i32)
    (local $i i32)
    (block $done
      (loop $next
        (br_if $done (i32.ge_s (local.get $i) (array.len (struct.get $box $data (local.get $b)))))
        (br_if $done (i32.eq (array.get $ints (struct.get $box $data (local.get $b)) (local.get $i)) (local.get $key)))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $next)))
    (local.get $i))
  ;; The box read only on turns below `n`, with `n` 0 a null box is never read.
  (func (export "below") (param $b (ref null $box)) (param $n i32) (result i32)
    (local $i i32) (local $sum i32)
    (block $done
      (loop $next
        (br_if $done (i32.ge_s (local.get $i) (local.get $n)))
        (local.set $sum (i32.add (local.get $sum) (struct.get $box $limit (local.get $b))))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $next)))
    (local.get $sum))
  ;; A field read, written and read again, the second read is the value written.
  (func (export "reread") (param $b (ref $box)) (param $v i32) (result i32)
    (local $first i32)
    (local.set $first (struct.get $box $limit (local.get $b)))
    (struct.set $box $limit (local.get $b) (local.get $v))
    (i32.add (i32.mul (local.get $first) (i32.const 1000)) (struct.get $box $limit (local.get $b))))
  ;; A loop that writes the field its test reads.
  (func (export "count_up") (param $b (ref $box)) (param $to i32) (result i32)
    (loop $next
      (if (i32.lt_s (struct.get $box $limit (local.get $b)) (local.get $to))
        (then
          (struct.set $box $limit (local.get $b) (i32.add (struct.get $box $limit (local.get $b)) (i32.const 1)))
          (br $next))))
    (struct.get $box $limit (local.get $b)))
  ;; Each turn casts its reference before it reads the field only a `$sub` has.
  (func (export "extras") (param $x (ref null $node)) (param $n i32) (result f64)
    (local $i i32) (local $sum f64)
    (block $done
      (loop $next
        (br_if $done (i32.ge_s (local.get $i) (local.get $n)))
        (local.set $sum (f64.add (local.get $sum) (struct.get $sub $extra (ref.cast (ref $sub) (local.get $x)))))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $next)))
    (local.get $sum))
  ;; A chain ten types deep and a branch off it, every depth tested, the two deepest past the rows
  ;; a cast reads its answer from (`layout::WASM_DISPLAY`), and objects deeper than the rows.
  (type $d0 (sub (struct (field i32))))
  (type $d1 (sub $d0 (struct (field i32))))
  (type $d2 (sub $d1 (struct (field i32))))
  (type $d3 (sub $d2 (struct (field i32))))
  (type $d4 (sub $d3 (struct (field i32))))
  (type $d5 (sub $d4 (struct (field i32))))
  (type $d6 (sub $d5 (struct (field i32))))
  (type $d7 (sub $d6 (struct (field i32))))
  (type $d8 (sub $d7 (struct (field i32))))
  (type $d9 (sub $d8 (struct (field i32))))
  (type $e3 (sub $d2 (struct (field i32) (field i32))))
  (func (export "new_deep") (param $n i32) (result anyref)
          (if (i32.eq (local.get $n) (i32.const 0)) (then (return (struct.new $d0 (local.get $n)))))
          (if (i32.eq (local.get $n) (i32.const 1)) (then (return (struct.new $d1 (local.get $n)))))
          (if (i32.eq (local.get $n) (i32.const 2)) (then (return (struct.new $d2 (local.get $n)))))
          (if (i32.eq (local.get $n) (i32.const 3)) (then (return (struct.new $d3 (local.get $n)))))
          (if (i32.eq (local.get $n) (i32.const 4)) (then (return (struct.new $d4 (local.get $n)))))
          (if (i32.eq (local.get $n) (i32.const 5)) (then (return (struct.new $d5 (local.get $n)))))
          (if (i32.eq (local.get $n) (i32.const 6)) (then (return (struct.new $d6 (local.get $n)))))
          (if (i32.eq (local.get $n) (i32.const 7)) (then (return (struct.new $d7 (local.get $n)))))
          (if (i32.eq (local.get $n) (i32.const 8)) (then (return (struct.new $d8 (local.get $n)))))
          (if (i32.eq (local.get $n) (i32.const 9)) (then (return (struct.new $d9 (local.get $n)))))
    (struct.new $e3 (local.get $n) (i32.const 0)))
  ;; Bit k, whether the reference is a `$dk`.
  (func (export "depths") (param $x anyref) (result i32)
    (i32.or (i32.or (i32.or (i32.or (i32.or (i32.or (i32.or (i32.or (i32.or
      (i32.shl (ref.test (ref $d0) (local.get $x)) (i32.const 0))
      (i32.shl (ref.test (ref $d1) (local.get $x)) (i32.const 1))
      (i32.shl (ref.test (ref $d2) (local.get $x)) (i32.const 2))
      (i32.shl (ref.test (ref $d3) (local.get $x)) (i32.const 3))
      (i32.shl (ref.test (ref $d4) (local.get $x)) (i32.const 4))
      (i32.shl (ref.test (ref $d5) (local.get $x)) (i32.const 5))
      (i32.shl (ref.test (ref $d6) (local.get $x)) (i32.const 6))
      (i32.shl (ref.test (ref $d7) (local.get $x)) (i32.const 7))
      (i32.shl (ref.test (ref $d8) (local.get $x)) (i32.const 8))
      (i32.shl (ref.test (ref $d9) (local.get $x)) (i32.const 9))
      ) ) ) ) ) ) ) ) ))
)
