// A prototype's first element after compiled code bet that no prototype has one
// (`Dependency::NoElements`), every body answering as interpreted.
var prototypeElementsResult = (function () {
  function hole(a) { return a[1]; }
  function pushPop(a, v) { a.push(v); return a.pop(); }
  function shifts(a) { return a.shift(); }
  function appends(a, v) { a[a.length] = v; return a.length; }
  function popsHole(a) { a.length = 3; return a.pop(); }
  const holed = [1, , 3];
  const list = [];
  let before = true;
  for (let i = 0; i < 20000 && before; i++) {
    before = hole(holed) === undefined && pushPop(list, i) === i && shifts([i, 2]) === i && appends([], i) === 1 && popsHole([1]) === undefined;
  }
  Array.prototype[1] = "array";
  Object.prototype[2] = "object";
  let set = 0;
  Object.defineProperty(Array.prototype, 4, { set(v) { set += v; }, get() { return "got"; }, configurable: true });
  const sparse = [0, 1, 2, 3];
  const after = [hole(holed), hole([5, , 7]), pushPop(list, 9), shifts([, 2]), appends(sparse, 5), sparse.length, set, popsHole([1])].join();
  delete Array.prototype[1];
  delete Object.prototype[2];
  delete Array.prototype[4];
  // And compiled again, with the question asked at each.
  let again = true;
  for (let i = 0; i < 20000 && again; i++) again = hole(holed) === undefined && pushPop(list, i) === i && popsHole([1]) === undefined;
  return before && again && after === "array,array,9,,4,4,5,object" ? "prototype elements ok" : "prototype elements failed " + before + " " + again + " " + after;
})();
