;; Structs handed to JavaScript, one held by the module alone.
(module
  (type $p (struct (field i32)))
  (global $held (mut anyref) (ref.null any))
  (func (export "point") (param i32) (result anyref) (struct.new $p (local.get 0)))
  (func (export "hold") (param anyref) (global.set $held (local.get 0)))
  (func (export "held") (result anyref) (global.get $held))
  (func (export "x") (param anyref) (result i32) (struct.get $p 0 (ref.cast (ref $p) (local.get 0)))))
