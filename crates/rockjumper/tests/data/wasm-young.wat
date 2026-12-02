;; What only an old table or global holds, written later, survives a minor collection
;; (`wasm_store.rs`, `tests/wasm_opt/cases.rs`), an object, an aggregate and a slot.
(module
  (type $box (struct (field i32)))
  (global $held (mut externref) (ref.null extern))
  (global $made (mut (ref null $box)) (ref.null $box))
  (table $slots 4 externref)
  (func (export "hold") (param externref) (global.set $held (local.get 0)))
  (func (export "held") (result externref) (global.get $held))
  (func (export "make") (param i32) (global.set $made (struct.new $box (local.get 0))))
  (func (export "made") (result i32) (struct.get $box 0 (global.get $made)))
  (func (export "put") (param i32 externref) (table.set $slots (local.get 0) (local.get 1)))
  (func (export "take") (param i32) (result externref) (table.get $slots (local.get 0))))
