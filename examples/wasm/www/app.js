// What both views share, the module, its workers and the DOM helpers.
const App = (() => {
  "use strict";

  const runner = test262Runner();
  const jspi = typeof WebAssembly.Suspending === "function" && typeof WebAssembly.promising === "function";

  function decode(base64) {
    if (typeof Uint8Array.fromBase64 === "function") return Uint8Array.fromBase64(base64);
    const binary = atob(base64);
    const bytes = new Uint8Array(binary.length);
    for (let at = 0; at < binary.length; at++) bytes[at] = binary.charCodeAt(at);
    return bytes;
  }

  async function inflate(base64) {
    const stream = new Blob([decode(base64)]).stream().pipeThrough(new DecompressionStream("deflate-raw"));
    return new Uint8Array(await new Response(stream).arrayBuffer());
  }

  const moduleBytes = inflate(ROCKJUMPER.module);
  const compiled = moduleBytes.then((bytes) => WebAssembly.compile(bytes));
  const text = (base64) => new TextDecoder().decode(decode(base64));
  const runtime = runner.runtimeSource(text(ROCKJUMPER.runtime));

  // A page opened from a file may start a worker from a blob, not from a file.
  const workerUrl = URL.createObjectURL(new Blob(
    [`"use strict";\n(${rockjumperWorker})((${test262Runner})());\n`],
    { type: "text/javascript" },
  ));

  // The stack budgets a worker tries, within the module's one-megabyte linear stack.
  const BUDGETS = [1024, 768, 512, 384, 256, 192, 128, 96, 64].map((kib) => kib * 1024);

  const budgetKey = (kind) => `rockjumper.budget.${kind}.${jspi && kind === "shell" ? "jspi" : "plain"}.${ROCKJUMPER.module.length}`;

  function storedBudget(kind) {
    try {
      return Number(localStorage.getItem(budgetKey(kind))) || 0;
    } catch (error) {
      return 0;
    }
  }

  function storeBudget(kind, budget) {
    try {
      localStorage.setItem(budgetKey(kind), String(budget));
    } catch (error) {
      // A page that may not store measures again next time.
    }
  }

  async function startWorker(kind, init, listen) {
    const worker = new Worker(workerUrl);
    worker.onmessage = ({ data: message }) => {
      if (message.type === "calibrated") storeBudget(kind, message.budget);
      listen(message);
    };
    worker.onerror = (event) => {
      event.preventDefault();
      listen({ type: "trap", message: event.message || "the worker failed" });
    };
    worker.postMessage({
      type: "init",
      kind,
      module: await compiled,
      budget: storedBudget(kind),
      candidates: BUDGETS,
      ...init,
    });
    return worker;
  }

  const viewListeners = [];

  function showView(name) {
    for (const link of document.querySelectorAll("#views-tab a")) {
      link.parentElement.classList.toggle("z-active", link.dataset.view === name);
    }
    for (const view of document.querySelectorAll(".view")) view.hidden = view.id !== `view-${name}`;
    for (const listen of viewListeners) listen(name);
  }

  function startPage() {
    // Firefox restores the fields after a reload. They start as written, as in Chrome.
    for (const field of document.querySelectorAll("input, select")) {
      if (field.type === "checkbox") field.checked = field.defaultChecked;
      else if (field.tagName === "SELECT") for (const option of field.options) option.selected = option.defaultSelected;
      else field.value = field.defaultValue;
    }
    document.getElementById("views-tab").addEventListener("click", (event) => {
      const link = event.target.closest("a[data-view]");
      if (!link) return;
      event.preventDefault();
      history.replaceState(null, "", `#${link.dataset.view}`);
      showView(link.dataset.view);
    });
    showView(location.hash === "#test262" ? "test262" : "shell");
    document.getElementById("no-jspi").hidden = jspi;
    document.getElementById("version").textContent = ROCKJUMPER.version;
    document.getElementById("theme").addEventListener("click", () => document.documentElement.classList.toggle("dark"));
  }

  function save(name, contents, type) {
    const url = URL.createObjectURL(new Blob([contents], { type }));
    const link = Object.assign(document.createElement("a"), { href: url, download: name });
    document.body.append(link);
    link.click();
    link.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }

  function element(tag, attributes = {}, ...children) {
    const made = document.createElement(tag);
    for (const [name, value] of Object.entries(attributes)) {
      if (value === undefined || value === null || value === false) continue;
      if (name === "class") made.className = value;
      else if (name.startsWith("on")) made.addEventListener(name.slice(2), value);
      else made.setAttribute(name, value === true ? "" : value);
    }
    made.append(...children.flat().filter((child) => child !== null && child !== undefined));
    return made;
  }

  document.addEventListener("DOMContentLoaded", startPage);

  return {
    runner, jspi, runtime, startWorker, save, element, inflate,
    onView: (listen) => viewListeners.push(listen),
  };
})();
