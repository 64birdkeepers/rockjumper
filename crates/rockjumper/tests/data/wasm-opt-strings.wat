;; The js-string builtins from compiled code, `charCodeAt` past the end or of no string, and `test`.
(module
  (import "wasm:js-string" "length" (func $length (param externref) (result i32)))
  (import "wasm:js-string" "charCodeAt" (func $charCodeAt (param externref i32) (result i32)))
  (import "wasm:js-string" "test" (func $test (param externref) (result i32)))
  (func (export "sum") (param $s externref) (result i32) (local $k i32) (local $len i32) (local $a i32)
    (local.set $len (call $length (local.get $s)))
    (block $done
      (loop $u
        (br_if $done (i32.ge_u (local.get $k) (local.get $len)))
        (local.set $a (i32.add (i32.mul (local.get $a) (i32.const 31)) (call $charCodeAt (local.get $s) (local.get $k))))
        (local.set $k (i32.add (local.get $k) (i32.const 1)))
        (br $u)))
    (local.get $a))
  (func (export "at") (param externref i32) (result i32) (call $charCodeAt (local.get 0) (local.get 1)))
  (func (export "is") (param externref) (result i32) (call $test (local.get 0))))
