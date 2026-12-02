// One read site that meets a getter a layout inherits, a layout without the name, and a layout
// with a field of it. A stream's `writable` is read so, off a duplex, a request and a response.
var getterAmongFieldsResult = (function () {
  function Duplex() { this.w = true; }
  Object.defineProperty(Duplex.prototype, "writable", {
    get() { return this.w; }, configurable: true,
  });
  function Socket() { Duplex.call(this); this.fd = 3; }
  Socket.prototype = Object.create(Duplex.prototype);
  function Request() { this.url = "/"; }
  function Response() { this.writable = "own"; }
  function ended(stream) { return stream.writable ? 1 : 0; }
  function value(stream) { return stream.writable; }
  var sock = new Socket(), req = new Request(), res = new Response();
  var log = [];
  // The site learns the getter first, then meets the request every time.
  ended(sock); value(sock);
  var n = 0;
  for (var i = 0; i < 20000; i++) n += ended(req);
  log.push(n);
  // Both, then the own field too.
  for (var i = 0; i < 20000; i++) n += ended(i & 3 ? req : sock);
  log.push(n);
  for (var i = 0; i < 20000; i++) n += ended(i % 3 === 0 ? res : i % 3 === 1 ? req : sock);
  log.push(n, String(value(req)), value(sock), value(res));
  // The getter's answer changes, then the getter.
  sock.w = 0; log.push(ended(sock), value(sock));
  Object.defineProperty(Duplex.prototype, "writable", {
    get() { return "new"; }, configurable: true,
  });
  log.push(value(sock), String(value(req)));
  for (var i = 0; i < 5000; i++) n += ended(i & 1 ? req : sock);
  log.push(n);
  // The name appears on the chain it was absent from.
  Request.prototype.writable = "late";
  log.push(value(req), ended(req));
  for (var i = 0; i < 5000; i++) n += ended(i & 1 ? req : sock);
  log.push(n);
  // A receiver that is no object, one with no prototype, and none at all.
  log.push(String(value("text")), String(value(Object.create(null))));
  var threw = ""; try { value(null); } catch (e) { threw = e.constructor.name; }
  log.push(threw);
  return log.join(" | ") === "0 | 5000 | 18333 | undefined | true | own | 0 | 0 | new | undefined"
    + " | 20833 | late | 1 | 25833 | undefined | undefined | TypeError"
    ? "getter among fields ok" : log.join(" | ");
})();
