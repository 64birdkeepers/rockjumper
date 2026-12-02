// The test262 view, the suite this build packed, run as test262.fyi runs it.
const Test262 = (() => {
  "use strict";
  const { element, runner } = App;
  const $ = (id) => document.getElementById(id);

  // How long a worker may take over one test before it is replaced, past the runner's ten seconds.
  const STALLED_MS = 30000;
  const TIMEOUT_MS = 10000;
  // A relative specifier a test imports, statically or by `import()`.
  const IMPORT = /(?:\bfrom\s*|\bimport\s*\(?\s*)(['"])(\.{1,2}\/[^'"\n]+)\1/g;

  const decoder = new TextDecoder();
  let suite = null;
  let unpacking = null;
  let slots = [];
  let queue = [];
  let results = new Map();
  let total = 0;
  let startedAt = 0;
  let finishedAt = 0;
  let renderPending = false;
  let watchdog = 0;

  // The pack is a little-endian length, a JSON index of `[path, offset, length]` and the bytes.
  async function unpack() {
    if (!ROCKJUMPER_SUITE.pack) {
      $("suite-line").textContent = "This build found no test262 checkout to pack. Check one out at ../test262 or set TEST262_ROOT, and build again.";
      return null;
    }
    const bytes = await App.inflate(ROCKJUMPER_SUITE.pack);
    const length = new DataView(bytes.buffer).getUint32(0, true);
    const index = JSON.parse(decoder.decode(bytes.subarray(4, 4 + length)));
    const contents = bytes.subarray(4 + length);
    const files = new Map(index.map(([path, offset, size]) => [path, contents.subarray(offset, offset + size)]));
    const tests = [];
    // Files under test/ that are not tests, which every worker holds.
    const shared = new Map();
    for (const path of files.keys()) {
      if (!path.startsWith("test/")) continue;
      const name = path.slice(path.lastIndexOf("/") + 1);
      if (path.endsWith(".js") && !name.includes("_FIXTURE")) tests.push(path.slice("test/".length));
      else shared.set(path, files.get(path).slice());
    }
    // `read.js` reads every harness file and those one folder down, by their names under harness/.
    const preludes = {};
    for (const [path, file] of files) {
      if (!path.startsWith("harness/") || !path.endsWith(".js")) continue;
      const name = path.slice("harness/".length);
      if (name.split("/").length <= 2) preludes[name] = decoder.decode(file);
    }
    const commit = ROCKJUMPER_SUITE.commit;
    $("suite-line").replaceChildren(
      `test262 ${commit ? commit.slice(0, 7) : "of unknown commit"}, under its `,
      element("a", { class: "z-link", href: `https://github.com/tc39/test262/blob/${commit || "main"}/LICENSE`, target: "_blank", rel: "noopener" }, "BSD license"),
      ".");
    $("t262-start").disabled = false;
    return { files, tests, shared, preludes };
  }

  function source(path) {
    return decoder.decode(suite.files.get(path));
  }

  // What a test imports, transitively, since a worker cannot ask for files during a run. Workers
  // hold the fixtures already, the shell gets them with `shared`.
  function importsOf(file, text, shared = false) {
    const brought = [];
    // A test importing itself gets its original, as the runner's file beside it does.
    const seen = new Set();
    const pending = [[file, text]];
    while (pending.length > 0) {
      const [from, contents] = pending.pop();
      for (const match of contents.matchAll(IMPORT)) {
        const path = resolve(from, match[2]);
        if (seen.has(path) || !suite.files.has(path)) continue;
        seen.add(path);
        const bytes = suite.files.get(path);
        if (shared || !suite.shared.has(path)) brought.push([path, bytes.slice()]);
        if (path.endsWith(".js")) pending.push([path, decoder.decode(bytes)]);
      }
    }
    return brought;
  }

  function resolve(from, specifier) {
    const parts = from.split("/").slice(0, -1);
    for (const part of specifier.split("/")) {
      if (part === "..") parts.pop();
      else if (part !== "." && part !== "") parts.push(part);
    }
    return parts.join("/");
  }

  function start() {
    if (!suite) return;
    stop(false);
    const filter = $("filter").value.trim();
    queue = suite.tests.filter((file) => !filter || file.includes(filter));
    total = queue.length;
    results = new Map();
    startedAt = performance.now();
    finishedAt = 0;
    $("t262-start").disabled = true;
    $("t262-stop").disabled = false;
    $("t262-export").disabled = true;
    $("failing").replaceChildren();
    $("t262-run").hidden = false;
    const count = clampWorkers();
    slots = Array.from({ length: count }, () => ({ worker: null, file: null, since: 0 }));
    for (const slot of slots) spawn(slot);
    watchdog = setInterval(checkStalled, 1000);
    scheduleRender();
  }

  async function spawn(slot) {
    slot.file = null;
    slot.worker = await App.startWorker("test262", {
      files: suite.shared,
      preludes: suite.preludes,
      runtime: App.runtime,
      timeout: TIMEOUT_MS,
    }, (message) => receive(slot, message));
  }

  function receive(slot, message) {
    switch (message.type) {
      case "ready":
        next(slot);
        break;
      case "result":
        record(message);
        next(slot);
        break;
      case "trap":
        if (slot.file) record({ file: slot.file, pass: false, output: message.message, trapped: true, error: true });
        slot.worker.terminate();
        if (queue.length > 0) spawn(slot);
        else {
          slot.worker = null;
          if (slots.every((each) => !each.worker)) finish();
        }
        break;
    }
  }

  function next(slot) {
    if (queue.length === 0) {
      slot.file = null;
      slot.worker.terminate();
      slot.worker = null;
      if (slots.every((each) => !each.worker)) finish();
      return;
    }
    const file = queue.shift();
    const text = source(`test/${file}`);
    slot.file = file;
    slot.since = performance.now();
    slot.worker.postMessage({ type: "test", file, source: text, imports: text.includes("import") ? importsOf(`test/${file}`, text) : [] });
  }

  // A test that never comes back, in a native that does not poll, costs its worker.
  function checkStalled() {
    const now = performance.now();
    for (const slot of slots) {
      if (!slot.worker || !slot.file || now - slot.since < STALLED_MS) continue;
      record({ file: slot.file, pass: false, output: "", timedOut: true, error: true });
      slot.worker.terminate();
      spawn(slot);
    }
  }

  function record(result) {
    results.set(result.file, result);
    scheduleRender();
  }

  function finish() {
    if (finishedAt) return;
    clearInterval(watchdog);
    finishedAt = performance.now();
    $("t262-start").disabled = false;
    $("t262-stop").disabled = true;
    $("t262-export").disabled = false;
    render(true);
  }

  function stop(show = true) {
    clearInterval(watchdog);
    for (const slot of slots) if (slot.worker) slot.worker.terminate();
    slots = [];
    queue = [];
    if (show && startedAt && !finishedAt) finish();
  }

  function scheduleRender() {
    if (renderPending) return;
    renderPending = true;
    setTimeout(() => {
      renderPending = false;
      // A run that finished meanwhile was rendered whole by `finish`.
      if (!finishedAt) render(false);
    }, 250);
  }

  function passedCount() {
    let passed = 0;
    for (const result of results.values()) if (result.pass) passed++;
    return passed;
  }

  const percent = (part, of) => (of ? `${(100 * part / of).toFixed(2)}%` : "");
  const share = (part, of) => (of ? ` (${percent(part, of)})` : "");

  function render(done) {
    const passed = passedCount();
    const ran = results.size;
    const elapsed = ((finishedAt || performance.now()) - startedAt) / 1000;
    const rate = elapsed > 0 ? ran / elapsed : 0;
    $("t262-progress").value = total ? (100 * ran) / total : 0;
    const outcome = `${passed.toLocaleString()} pass${share(passed, ran)}, ${(ran - passed).toLocaleString()} fail`;
    const left = rate > 0 ? `, about ${Math.ceil((total - ran) / rate)} s left` : "";
    let summary;
    if (!done) summary = `${ran.toLocaleString()} of ${total.toLocaleString()} run, ${outcome}${left}.`;
    else if (ran < total) summary = `Stopped after ${ran.toLocaleString()} of ${total.toLocaleString()} files, ${outcome}, in ${elapsed.toFixed(1)} s.`;
    else summary = `${passed.toLocaleString()} of ${total.toLocaleString()} pass${share(passed, ran)}, ${(ran - passed).toLocaleString()} fail, in ${elapsed.toFixed(1)} s.`;
    $("t262-summary").textContent = summary;
    renderSuites();
    renderFeatures();
    if (done) renderFailing();
  }

  function table(id, head, rows) {
    $(id).replaceChildren(
      element("thead", {}, element("tr", {}, head.map((cell, at) => element("th", { class: at > 0 ? "num" : "" }, cell)))),
      element("tbody", {}, rows.map((row) => element("tr", {}, row.map((cell, at) => element("td", { class: at > 0 ? "num" : "" }, cell))))));
  }

  function tally(key) {
    const tallies = new Map();
    for (const result of results.values()) {
      for (const name of key(result)) {
        if (!tallies.has(name)) tallies.set(name, { passed: 0, total: 0 });
        const entry = tallies.get(name);
        entry.total++;
        if (result.pass) entry.passed++;
      }
    }
    return tallies;
  }

  function renderSuites() {
    const suites = tally((result) => [result.file.split("/")[0]]);
    table("suites-table", ["Suite", "Pass", "Files", "Rate", "Fail"], [...suites].sort().map(([name, entry]) =>
      [name, entry.passed.toLocaleString(), entry.total.toLocaleString(), percent(entry.passed, entry.total), (entry.total - entry.passed).toLocaleString()]));
  }

  function renderFeatures() {
    const failing = [...tally((result) => result.features || [])]
      .filter(([, entry]) => entry.passed < entry.total)
      .sort(([a, x], [b, y]) => (y.total - y.passed) - (x.total - x.passed) || a.localeCompare(b))
      .slice(0, 25);
    table("features-table", ["Feature", "Pass", "Files", "Rate", "Fail"], failing.map(([name, entry]) =>
      [name, entry.passed.toLocaleString(), entry.total.toLocaleString(), percent(entry.passed, entry.total), (entry.total - entry.passed).toLocaleString()]));
    $("features-table").hidden = failing.length === 0;
    $("features-none").hidden = failing.length > 0;
  }

  function renderFailing() {
    const filter = $("failing-filter").value.trim().toLowerCase();
    const failing = [...results.values()]
      .filter((result) => !result.pass)
      .map((result) => ({ result, why: runner.why(result) }))
      .filter(({ result, why }) => !filter || result.file.toLowerCase().includes(filter) || why.toLowerCase().includes(filter))
      .sort((a, b) => a.result.file.localeCompare(b.result.file));
    const groups = Map.groupBy(failing, ({ result }) => result.file.split("/").slice(0, 2).join("/"));
    const shown = [...groups].map(([group, tests]) => {
      const details = element("details", {}, element("summary", {}, `${group} (${tests.length})`));
      details.addEventListener("toggle", () => {
        if (!details.open || details.dataset.filled) return;
        details.dataset.filled = "1";
        details.append(...tests.map(testEntry));
      });
      return details;
    });
    $("failing").replaceChildren(failing.length === 0
      ? element("p", { class: "muted" }, "None.")
      : element("p", { class: "muted" }, `${failing.length.toLocaleString()} failing.`), ...shown);
  }

  function testEntry({ result, why }) {
    const output = element("pre", { class: "why", hidden: true }, result.output || "(nothing printed)");
    return element("div", { class: "test" },
      element("div", { class: "path" }, result.file),
      element("div", { class: "why" }, why),
      element("div", { class: "actions" },
        element("button", { class: "z-button z-button-text", type: "button", onclick: () => openInShell(result.file) }, "Open in shell"),
        element("button", { class: "z-button z-button-text", type: "button", onclick: () => {
          output.hidden = !output.hidden;
        } }, "Output")),
      output);
  }

  function openInShell(file) {
    const text = source(`test/${file}`);
    const test = runner.prepare(file, text, suite.preludes, App.runtime);
    Shell.load({
      // The name the runner writes the prepared test under, beside the original.
      name: `test/${file}.rockjumper`,
      source: test.contents,
      runtime: test.flags.raw ? "" : App.runtime,
      module: !!test.flags.module,
      files: importsOf(`test/${file}`, text, true).map(([path, bytes]) => [path, decoder.decode(bytes)]),
    });
  }

  function save() {
    const passed = passedCount();
    const failing = {};
    for (const result of results.values()) if (!result.pass) failing[result.file] = runner.why(result);
    App.save("test262-wasm.json", JSON.stringify({
      engine: `rockjumper ${ROCKJUMPER.version} wasm32 (${ROCKJUMPER.profile})`,
      test262: ROCKJUMPER_SUITE.commit,
      browser: navigator.userAgent,
      passed,
      total: results.size,
      seconds: ((finishedAt || performance.now()) - startedAt) / 1000,
      passes: Object.fromEntries([...results].map(([file, result]) => [file, result.pass])),
      failing,
    }, null, 2), "application/json");
  }

  const CORES = navigator.hardwareConcurrency || 4;

  function clampWorkers() {
    const count = Math.max(1, Math.min(CORES, Math.round(Number($("workers").value)) || 1));
    $("workers").value = count;
    return count;
  }

  function startView() {
    $("workers").max = CORES;
    $("workers").value = Math.max(1, Math.min(8, CORES - 1));
    $("workers").addEventListener("change", clampWorkers);
    $("t262-start").addEventListener("click", start);
    $("t262-stop").addEventListener("click", () => stop(true));
    $("t262-export").addEventListener("click", save);
    $("failing-filter").addEventListener("input", renderFailing);
    App.onView((name) => {
      if (name === "test262") ensureUnpacked();
    });
    if (!$("view-test262").hidden) ensureUnpacked();
  }

  // The suite is unpacked when the view is first shown.
  function ensureUnpacked() {
    if (unpacking) return;
    $("suite-line").textContent = "Unpacking test262.";
    unpacking = unpack().then((unpacked) => {
      suite = unpacked;
    });
  }

  document.addEventListener("DOMContentLoaded", startView);

  return {
    // For the page's own checks, the unpacked suite once there is one.
    ready: () => (unpacking ? unpacking.then(() => suite !== null) : Promise.resolve(false)),
  };
})();
