// The shell view, an editor, a console and a debugger over one engine in a worker.
const Shell = (() => {
  "use strict";
  const { element, jspi } = App;
  const $ = (id) => document.getElementById(id);

  const SOURCE_KEY = "rockjumper.shell.source";
  const HISTORY_KEY = "rockjumper.shell.history";
  const MAIN = "main.js";
  const SAMPLE = [
    "// Ctrl+Enter runs Main, a click beside a line number sets a breakpoint.",
    "// Tick CPU profile to see where the time goes, Coverage to see which lines ran.",
    "",
    "function bubbleSort(input) {",
    "  const a = input.slice();",
    "  for (let end = a.length - 1; end > 0; end--) {",
    "    let swapped = false;",
    "    for (let i = 0; i < end; i++) {",
    "      if (a[i] > a[i + 1]) {",
    "        [a[i], a[i + 1]] = [a[i + 1], a[i]];",
    "        swapped = true;",
    "      }",
    "    }",
    "    if (!swapped) break;",
    "  }",
    "  return a;",
    "}",
    "",
    "function insertionSort(input) {",
    "  const a = input.slice();",
    "  for (let i = 1; i < a.length; i++) {",
    "    const value = a[i];",
    "    let j = i - 1;",
    "    while (j >= 0 && a[j] > value) {",
    "      a[j + 1] = a[j];",
    "      j--;",
    "    }",
    "    a[j + 1] = value;",
    "  }",
    "  return a;",
    "}",
    "",
    "function mergeSort(input) {",
    "  if (input.length < 2) return input;",
    "  const middle = input.length >> 1;",
    "  const left = mergeSort(input.slice(0, middle));",
    "  const right = mergeSort(input.slice(middle));",
    "  const merged = [];",
    "  let i = 0;",
    "  let j = 0;",
    "  while (i < left.length && j < right.length) {",
    "    merged.push(left[i] <= right[j] ? left[i++] : right[j++]);",
    "  }",
    "  return merged.concat(left.slice(i), right.slice(j));",
    "}",
    "",
    "function quickSort(input) {",
    "  if (input.length < 2) return input;",
    "  const [pivot, ...rest] = input;",
    "  const smaller = rest.filter((value) => value < pivot);",
    "  const larger = rest.filter((value) => value >= pivot);",
    "  return [...quickSort(smaller), pivot, ...quickSort(larger)];",
    "}",
    "",
    "function builtInSort(input) {",
    "  return input.slice().sort((a, b) => a - b);",
    "}",
    "",
    "// Not in the list below, so Coverage marks it as never run.",
    "function selectionSort(input) {",
    "  const a = input.slice();",
    "  for (let i = 0; i < a.length - 1; i++) {",
    "    let least = i;",
    "    for (let j = i + 1; j < a.length; j++) {",
    "      if (a[j] < a[least]) least = j;",
    "    }",
    "    [a[i], a[least]] = [a[least], a[i]];",
    "  }",
    "  return a;",
    "}",
    "",
    "function isSorted(a) {",
    "  return a.every((value, i) => i === 0 || a[i - 1] <= value);",
    "}",
    "",
    "// The same numbers on every run, from a fixed seed.",
    "let seed = 2026;",
    "const random = () => (seed = (seed * 16807) % 2147483647) / 2147483647;",
    "const numbers = Array.from({ length: 1500 }, () => Math.floor(random() * 10000));",
    "",
    "const milliseconds = {};",
    "for (const sort of [bubbleSort, insertionSort, mergeSort, quickSort, builtInSort]) {",
    "  const started = performance.now();",
    "  const sorted = sort(numbers);",
    "  milliseconds[sort.name] = Math.round(performance.now() - started);",
    "  console.assert(isSorted(sorted), `${sort.name} did not sort`);",
    "}",
    "console.log(\"milliseconds\", milliseconds);",
    "",
    "debugger; // stops here while the debugger is on, Scope shows what was measured",
    "milliseconds;",
    "",
  ].join("\n");

  let worker = null;
  let nextId = 1;
  const handlers = new Map();
  let running = 0;
  let groupDepth = 0;
  let panicked = "";
  let paused = false;
  // A worker whose engine failed before it was ready is not started again.
  let started = false;
  let editor = null;
  let stopTimer = 0;
  let selectedFrame = 0;
  let pausedFrames = [];
  let lastProfile = null;
  // What the run's coverage counted so far and the line saying so.
  let coverageCounts = null;
  let coverageSaid = null;
  let main = { name: MAIN, runtime: "", files: [] };

  function send(...fields) {
    if (worker) worker.postMessage({ type: "command", fields });
  }

  // Hands each event answering the command to `handle` until it says it is done.
  function request(handle, name, ...args) {
    const id = nextId++;
    handlers.set(id, handle);
    send(name, id, ...args);
    return id;
  }

  function ask(name, ...args) {
    return new Promise((resolve) => request((event) => {
      resolve(event);
      return true;
    }, name, ...args));
  }

  function status(text, paused = false) {
    $("shell-status").textContent = text;
    $("shell-status").title = text;
    $("shell-status").classList.toggle("paused", paused);
  }

  async function startEngine() {
    clearTimeout(stopTimer);
    if (worker) worker.terminate();
    worker = null;
    handlers.clear();
    running = 0;
    started = false;
    showPaused(null);
    setRunning(false);
    status("Starting");
    worker = await App.startWorker("shell", { debugging: $("debugging").checked }, receive);
  }

  function receive(message) {
    if (message.type === "trap") {
      if (!started) {
        line("error", [element("span", {}, `The engine could not start (${message.message}).`)]);
        if (worker) worker.terminate();
        worker = null;
        $("run").disabled = true;
        status("Not started");
        $("loading").hidden = true;
        return;
      }
      line("error", [element("span", {}, `The engine stopped (${panicked || message.message}). A fresh one is starting.`)]);
      panicked = "";
      startEngine();
      return;
    }
    if (message.type !== "event") return;
    const event = JSON.parse(message.json);
    if (event.event === "panic") {
      panicked = event.message;
      return;
    }
    if (event.id !== undefined && handlers.has(event.id)) {
      if (handlers.get(event.id)(event)) handlers.delete(event.id);
      return;
    }
    switch (event.event) {
      case "ready":
        started = true;
        status("Ready");
        $("loading").hidden = true;
        send("breakpoints", main.name, ...(editor ? editor.breakpoints() : []));
        send("exceptions", $("exceptions").value);
        break;
      case "console":
        if (event.level === "groupEnd") {
          groupDepth = Math.max(0, groupDepth - 1);
          break;
        }
        line(event.level, event.values.map((value) => Values.render(value, true)));
        if (event.level === "group") groupDepth += 1;
        break;
      case "print":
        line("log", [element("span", {}, event.text)]);
        break;
      case "uncaught":
        line("error", [element("span", {}, event.promise ? "Uncaught (in promise) " : "Uncaught "), Values.render(event.value, true), place(event)]);
        break;
      case "clear":
        clearConsole();
        break;
      case "paused":
        showPaused(event);
        break;
      case "resumed":
        showPaused(null);
        status(running ? "Running" : "Ready");
        break;
      case "stopped":
        line("warn", [element("span", {}, "The program was stopped.")]);
        break;
      case "scopes":
        renderScopes(event.scopes);
        break;
    }
  }

  function run() {
    if (!worker || running) return;
    const source = editor.text();
    if (editor) editor.setCoverage(null);
    const profile = $("profile").checked;
    const coverage = $("coverage").checked;
    coverageCounts = null;
    coverageSaid = null;
    // The program runs until its timers are done or it is stopped, which `done` says.
    running = request((event) => {
      switch (event.event) {
        case "started":
          setRunning(true);
          return false;
        case "result":
          if (event.value.kind !== "undefined") line("result", [Values.render(event.value)], "‹");
          return false;
        case "exception":
          line("error", [element("span", {}, "Uncaught "), Values.render(event.value, true), place(event)]);
          return false;
        case "stopped":
          line("warn", [element("span", {}, "The program was stopped.")]);
          return false;
        case "profile":
          showProfile(event.profile);
          return false;
        case "coverage":
          showCoverage(event.coverage, source);
          return false;
        case "done":
          if (profile && !lastProfile) $("profile-empty").textContent = "No profile was recorded.";
          setRunning(false);
          return true;
        case "busy":
          line("warn", [element("span", {}, "The engine is paused, resume it first.")]);
          return true;
      }
      return false;
    }, "run", source, $("as-module").checked ? 1 : 0, profile ? 1 : 0, coverage ? 1 : 0, main.name, main.runtime, ...main.files.flat());
    // The fresh engine dropped the last run's values, so the lines go without a release.
    clearLines();
    lastProfile = null;
    $("profile-report").replaceChildren();
    $("profile-empty").textContent = profile ? "Recording until the program ends." : "Tick CPU profile and run the program.";
    $("profile-empty").hidden = false;
    $("preview").textContent = "";
    showPanel(profile ? "profile" : "scope");
  }

  function setRunning(on) {
    if (!on) {
      running = 0;
      clearTimeout(stopTimer);
    }
    setDebugButtons();
    status(on ? "Running" : "Ready");
  }

  function setDebugButtons() {
    const pause = $("pause");
    pause.textContent = paused ? "Resume" : "Pause";
    pause.title = paused ? "Resume (F8)" : "Pause (F8)";
    pause.disabled = !paused && (!running || !jspi || !$("debugging").checked);
    for (const button of document.querySelectorAll("[data-step]")) button.disabled = !paused;
    $("run").disabled = Boolean(running) || paused;
    $("stop").disabled = !running && !paused;
  }

  function pauseOrResume() {
    if (paused) send("resume");
    else if (!$("pause").disabled) send("pause");
  }

  // A program that never polls is stopped by a fresh engine.
  function stop() {
    if (!running && !paused) return;
    send("stop");
    clearTimeout(stopTimer);
    stopTimer = setTimeout(() => {
      if (!running) return;
      line("warn", [element("span", {}, "The program did not stop, so the engine was started afresh.")]);
      startEngine();
    }, jspi ? 3000 : 400);
  }

  function place(event) {
    if (!event.file) return null;
    const where = `${event.file}:${event.line}${event.column ? `:${event.column}` : ""}`;
    if (event.file !== main.name || !editor) return element("span", { class: "place" }, where);
    return element("span", { class: "place link", onclick: () => editor.reveal(event.line) }, where);
  }

  function showPaused(event) {
    paused = !!event;
    setDebugButtons();
    if (!paused) {
      pausedFrames = [];
      if (editor) editor.setPausedLine(null);
      $("stack").replaceChildren();
      $("scope").replaceChildren();
      $("stack-empty").hidden = false;
      $("scope-empty").hidden = false;
      return;
    }
    const reasons = {
      breakpoint: "Paused at a breakpoint",
      debugger: "Paused at debugger",
      step: "Paused",
      exception: "Paused on uncaught exception",
      caught: "Paused on caught exception",
    };
    status(reasons[event.reason] || "Paused", true);
    if (event.value) line("warn", [element("span", {}, "Thrown "), Values.render(event.value, true)]);
    pausedFrames = event.frames;
    selectedFrame = 0;
    renderStack();
    renderScopes(event.scopes);
    showPanel("scope");
  }

  function renderStack() {
    $("stack-empty").hidden = pausedFrames.length > 0;
    $("stack").replaceChildren(...pausedFrames.map((frame, depth) => element("li", {
      class: depth === selectedFrame ? "frame z-active" : "frame",
      onclick: () => {
        selectedFrame = depth;
        renderStack();
        send("scopes", 0, depth);
      },
    }, element("span", {}, frame.name || "(anonymous)"),
    element("span", { class: "where" }, frame.file ? `${frame.file}:${frame.line}:${frame.column}` : ""))));
    const frame = pausedFrames[selectedFrame];
    if (editor) editor.setPausedLine(frame && frame.file === main.name ? frame.line : null);
  }

  function renderScopes(scopes) {
    $("scope-empty").hidden = scopes.length > 0;
    $("scope").replaceChildren(...scopes.map((scope, at) => {
      const details = element("details", { class: "scope" }, element("summary", {}, scope.name), Values.tree(scope.group));
      details.open = at < scopes.length - 1 || scopes.length === 1;
      return details;
    }));
  }

  function step(name) {
    if (paused) send(name);
  }

  function line(level, parts, gutter = "") {
    const output = $("console");
    const atEnd = output.scrollHeight - output.scrollTop - output.clientHeight < 24;
    const made = element("div", { class: `line ${level}` },
      element("span", { class: "gutter" }, gutter),
      element("div", { class: "body" }, parts.flatMap((part, at) => (at > 0 ? [" ", part] : [part]))));
    made.style.paddingInlineStart = `${1 + groupDepth * 1.25}rem`;
    output.append(made);
    if (atEnd) output.scrollTop = output.scrollHeight;
  }

  function clearLines() {
    groupDepth = 0;
    $("console").replaceChildren();
  }

  // Paused, the scope panel still shows values by their handles.
  function clearConsole() {
    clearLines();
    if (!paused) send("release");
  }

  const prompt = $("prompt");
  let history = [];
  try {
    history = JSON.parse(localStorage.getItem(HISTORY_KEY) || "[]");
  } catch (error) {
    history = [];
  }
  let historyAt = history.length;
  let previewTimer = 0;
  let completion = { items: [], selected: 0, from: 0 };

  function evaluate() {
    const source = prompt.value;
    if (!source.trim()) return;
    history = history.filter((each) => each !== source).concat(source).slice(-200);
    historyAt = history.length;
    try {
      localStorage.setItem(HISTORY_KEY, JSON.stringify(history));
    } catch (error) {
      // Where storage is refused, history lasts for the page.
    }
    line("input", [element("span", {}, source)], "›");
    prompt.value = "";
    sizePrompt();
    $("preview").textContent = "";
    hideCompletions();
    request((event) => {
      if (event.event === "result") line("result", [Values.render(event.value)], "‹");
      else if (event.event === "exception") line("error", [element("span", {}, "Uncaught "), Values.render(event.value, true), place(event)]);
      else if (event.event === "stopped") line("warn", [element("span", {}, "Stopped.")]);
      return true;
    }, "eval", source, paused ? selectedFrame : 0);
  }

  function sizePrompt() {
    prompt.rows = Math.min(8, prompt.value.split("\n").length);
  }

  function schedulePreview() {
    clearTimeout(previewTimer);
    previewTimer = setTimeout(async () => {
      const source = prompt.value;
      if (!source.trim() || paused || running) {
        $("preview").textContent = "";
        return;
      }
      const event = await ask("preview", source);
      if (prompt.value === source) $("preview").textContent = event && event.text ? event.text : "";
    }, 120);
  }

  async function complete(force) {
    const before = prompt.value.slice(0, prompt.selectionStart);
    if (!force && !/[\w$.]$/.test(before)) {
      hideCompletions();
      return;
    }
    const event = await ask("complete", before);
    if (!event || prompt.value.slice(0, prompt.selectionStart) !== before) return;
    completion = { items: event.items.slice(0, 60), selected: 0, from: event.from };
    if (completion.items.length === 0) {
      hideCompletions();
      return;
    }
    renderCompletions();
  }

  function renderCompletions() {
    const list = $("completions");
    list.hidden = false;
    list.replaceChildren(...completion.items.map((item, at) => element("li", {
      class: at === completion.selected ? "z-active" : "",
      onmousedown: (event) => {
        event.preventDefault();
        completion.selected = at;
        acceptCompletion();
      },
    }, item)));
    const selected = list.children[completion.selected];
    if (selected) selected.scrollIntoView({ block: "nearest" });
  }

  function hideCompletions() {
    $("completions").hidden = true;
    completion = { items: [], selected: 0, from: 0 };
  }

  function acceptCompletion() {
    const item = completion.items[completion.selected];
    if (item === undefined) return;
    const end = prompt.selectionStart;
    prompt.value = prompt.value.slice(0, completion.from) + item + prompt.value.slice(end);
    prompt.selectionStart = prompt.selectionEnd = completion.from + item.length;
    hideCompletions();
    schedulePreview();
  }

  prompt.addEventListener("keydown", (event) => {
    const listing = !$("completions").hidden;
    if (listing && (event.key === "ArrowDown" || event.key === "ArrowUp")) {
      event.preventDefault();
      const step = event.key === "ArrowDown" ? 1 : -1;
      completion.selected = (completion.selected + step + completion.items.length) % completion.items.length;
      renderCompletions();
      return;
    }
    // Tab takes a completion and Enter always evaluates, so a line typed out is never replaced.
    if (listing && event.key === "Tab") {
      event.preventDefault();
      acceptCompletion();
      return;
    }
    if (event.key === "Escape") {
      hideCompletions();
      return;
    }
    if (event.key === "Tab") {
      event.preventDefault();
      complete(true);
      return;
    }
    if (event.key === "Enter" && !event.shiftKey) {
      event.preventDefault();
      evaluate();
      return;
    }
    const firstLine = !prompt.value.slice(0, prompt.selectionStart).includes("\n");
    const lastLine = !prompt.value.slice(prompt.selectionEnd).includes("\n");
    if (event.key === "ArrowUp" && firstLine && historyAt > 0) {
      event.preventDefault();
      prompt.value = history[--historyAt];
      sizePrompt();
    } else if (event.key === "ArrowDown" && lastLine && historyAt < history.length) {
      event.preventDefault();
      historyAt++;
      prompt.value = historyAt < history.length ? history[historyAt] : "";
      sizePrompt();
    }
  });
  prompt.addEventListener("input", () => {
    sizePrompt();
    schedulePreview();
    complete(false);
  });
  prompt.addEventListener("blur", () => setTimeout(hideCompletions, 150));
  // The prompt's whole line takes a click, the text area itself is one line high.
  document.querySelector(".prompt-line").addEventListener("mousedown", (event) => {
    if (event.target === prompt) return;
    event.preventDefault();
    prompt.focus();
  });

  function showPanel(name) {
    for (const link of document.querySelectorAll("#side-tab a")) {
      link.parentElement.classList.toggle("z-active", link.dataset.panel === name);
    }
    for (const panel of document.querySelectorAll(".workbench .panel")) panel.hidden = panel.dataset.panel !== name;
    if (name === "bytecode") listBytecode();
  }

  let bytecodeTimer = 0;

  function listBytecode() {
    clearTimeout(bytecodeTimer);
    bytecodeTimer = setTimeout(async () => {
      if (!editor || document.querySelector('.panel[data-panel="bytecode"]').hidden) return;
      const source = editor.text();
      const event = await ask("bytecode", source, $("as-module").checked ? 1 : 0);
      if (editor.text() === source) $("bytecode").textContent = event.text;
    }, 200);
  }

  function renderBreakpoints(lines) {
    $("breakpoints-empty").hidden = lines.length > 0;
    $("breakpoints").replaceChildren(...lines.map((at) => element("li", {},
      element("a", { href: "#", onclick: (event) => {
        event.preventDefault();
        editor.reveal(at);
      } }, `${main.name}:${at}`))));
  }

  function showProfile(profile) {
    lastProfile = profile;
    const parents = new Map();
    const byId = new Map(profile.nodes.map((node) => [node.id, node]));
    for (const node of profile.nodes) for (const child of node.children || []) parents.set(child, node.id);
    const key = (node) => `${node.callFrame.functionName || "(anonymous)"}\u0000${node.callFrame.url}\u0000${node.callFrame.lineNumber}`;
    const rows = new Map();
    const row = (node) => {
      const id = key(node);
      if (!rows.has(id)) rows.set(id, { node, self: 0, total: 0 });
      return rows.get(id);
    };
    // A sample lasts until the next, as in DevTools, capped so a debugger pause does not count.
    const stamps = [];
    let stamp = profile.startTime;
    for (const delta of profile.timeDeltas) stamps.push(stamp += delta);
    const lasting = stamps.map((at, i) => Math.max(0, (i + 1 < stamps.length ? stamps[i + 1] : profile.endTime) - at));
    const usual = [...lasting].sort((a, b) => a - b)[lasting.length >> 1] || 0;
    const millis = lasting.map((micros) => Math.min(micros, 4 * usual) / 1000);
    const span = millis.reduce((sum, each) => sum + each, 0);
    profile.samples.forEach((sample, i) => {
      const each = millis[i];
      const node = byId.get(sample);
      if (!node) return;
      row(node).self += each;
      const seen = new Set();
      for (let at = sample; at !== undefined; at = parents.get(at)) {
        const ancestor = byId.get(at);
        const id = key(ancestor);
        if (!seen.has(id)) {
          seen.add(id);
          row(ancestor).total += each;
        }
      }
    });
    const sorted = [...rows.values()].filter((entry) => entry.node.callFrame.functionName !== "(root)").sort((a, b) => b.self - a.self).slice(0, 40);
    const ms = (value) => value.toFixed(2);
    $("profile-empty").hidden = true;
    $("profile-report").replaceChildren(
      element("p", { class: "panel-bar" },
        element("span", { class: "muted" }, `${profile.samples.length} samples over ${ms(span)} ms of running`),
        element("button", { class: "z-button z-button-text", type: "button", onclick: () => App.save("main.cpuprofile", JSON.stringify(lastProfile), "application/json") }, "Save .cpuprofile")),
      element("table", { class: "z-table z-table-divider z-table-small" },
        element("thead", {}, element("tr", {}, element("th", {}, "Function"), element("th", { class: "num" }, "Self ms"), element("th", { class: "num" }, "Total ms"), element("th", {}, "Where"))),
        element("tbody", {}, sorted.map((entry) => {
          const frame = entry.node.callFrame;
          const where = frame.url ? `${frame.url}:${frame.lineNumber + 1}` : "";
          return element("tr", {},
            element("td", { class: "mono" }, frame.functionName || "(anonymous)"),
            element("td", { class: "num" }, ms(entry.self)),
            element("td", { class: "num" }, ms(entry.total)),
            element("td", { class: "mono" }, frame.url === main.name ? element("a", { href: "#", onclick: (event) => {
              event.preventDefault();
              editor.reveal(frame.lineNumber + 1);
            } }, where) : where));
        }))));
  }

  // The innermost range decides a character, and what runs after the program, its timers, adds to
  // what ran before.
  function showCoverage(scripts, source) {
    const script = scripts.find((each) => each.url === main.name);
    if (!script) return;
    const counts = new Int32Array(source.length).fill(-1);
    for (const fn of script.functions) {
      for (const range of fn.ranges) counts.fill(range.count, range.startOffset, Math.min(range.endOffset, source.length));
    }
    if (coverageCounts) {
      for (let at = 0; at < counts.length; at++) {
        if (coverageCounts[at] < 0) continue;
        counts[at] = counts[at] < 0 ? coverageCounts[at] : counts[at] + coverageCounts[at];
      }
    }
    coverageCounts = counts;
    const lines = new Map();
    let offset = 0;
    let ran = 0;
    let total = 0;
    source.split("\n").forEach((text, at) => {
      // A line of nothing but a comment runs as little as a blank one.
      if (/^\s*(\/\/|\/\*|\*)/.test(text)) {
        offset += text.length + 1;
        return;
      }
      let covered = null;
      for (let unit = 0; unit < text.length; unit++) {
        if (/\s/.test(text[unit]) || counts[offset + unit] < 0) continue;
        covered = covered || counts[offset + unit] > 0;
      }
      if (covered !== null) {
        lines.set(at + 1, covered ? "cm-covered-line" : "cm-uncovered-line");
        total++;
        if (covered) ran++;
      }
      offset += text.length + 1;
    });
    editor.setCoverage(lines);
    const said = `Coverage: ${ran} of ${total} lines ran.`;
    if (coverageSaid) {
      coverageSaid.textContent = said;
    } else {
      coverageSaid = element("span", {}, said);
      line("info", [coverageSaid]);
    }
  }


  async function createEditor(parent, doc, hooks) {
    try {
      const [view, state, language, commands, javascript, highlight] = await Promise.all([
        import("@codemirror/view"), import("@codemirror/state"), import("@codemirror/language"),
        import("@codemirror/commands"), import("@codemirror/lang-javascript"), import("@lezer/highlight"),
      ]);
      return codeMirror(parent, doc, hooks, { view, state, language, commands, javascript, highlight });
    } catch (error) {
      line("warn", [element("span", {}, `The editor could not be loaded (${error.message}), a plain one stands in, without breakpoints.`)]);
      return plainEditor(parent, doc, hooks);
    }
  }

  function codeMirror(parent, doc, hooks, { view, state, language, commands, javascript, highlight }) {
    const { EditorView, keymap, lineNumbers, gutter, GutterMarker, Decoration, highlightActiveLine, highlightActiveLineGutter, drawSelection } = view;
    const { EditorState, StateField, StateEffect, RangeSet } = state;
    const { tags } = highlight;

    const marker = new (class extends GutterMarker {
      toDOM() {
        return Object.assign(document.createElement("span"), { className: "cm-breakpoint-marker", textContent: "●" });
      }
    })();
    const toggleEffect = StateEffect.define({ map: (value, mapping) => ({ pos: mapping.mapPos(value.pos), on: value.on }) });
    const clearEffect = StateEffect.define();
    const breakpoints = StateField.define({
      create: () => RangeSet.empty,
      update(set, transaction) {
        set = set.map(transaction.changes);
        for (const effect of transaction.effects) {
          if (effect.is(clearEffect)) set = RangeSet.empty;
          if (effect.is(toggleEffect)) {
            set = effect.value.on
              ? set.update({ add: [marker.range(effect.value.pos)] })
              : set.update({ filter: (from) => from !== effect.value.pos });
          }
        }
        return set;
      },
    });
    const toggle = (editorView, pos) => {
      let has = false;
      editorView.state.field(breakpoints).between(pos, pos, () => {
        has = true;
      });
      editorView.dispatch({ effects: toggleEffect.of({ pos, on: !has }) });
      return true;
    };

    const lineEffect = StateEffect.define();
    const coverageEffect = StateEffect.define();
    const decorated = (effectType) => StateField.define({
      create: () => Decoration.none,
      update(decorations, transaction) {
        decorations = decorations.map(transaction.changes);
        for (const effect of transaction.effects) if (effect.is(effectType)) decorations = effect.value;
        return decorations;
      },
      provide: (field) => EditorView.decorations.from(field),
    });
    const pausedField = decorated(lineEffect);
    const coverageField = decorated(coverageEffect);

    // The editor in 0build's tokens, so it follows the page between light and dark.
    const theme = EditorView.theme({
      "&": { backgroundColor: "transparent", color: "var(--z-card-f)", height: "100%" },
      ".cm-scroller": { fontFamily: "var(--mono)", fontSize: "var(--z-global-font-size-small)" },
      ".cm-gutters": { backgroundColor: "transparent", color: "var(--z-muted-f)", borderRight: "1px solid var(--divider)" },
      ".cm-activeLine, .cm-activeLineGutter": { backgroundColor: "color-mix(in srgb, var(--z-muted) var(--z-muted-o), transparent)" },
      ".cm-cursor, .cm-dropCursor": { borderLeftColor: "var(--z-card-f)" },
      "&.cm-focused .cm-selectionBackground, .cm-selectionBackground, ::selection": { backgroundColor: "color-mix(in srgb, var(--z-focus) 30%, transparent) !important" },
      ".cm-lineNumbers .cm-gutterElement": { cursor: "pointer" },
    });
    const colors = language.HighlightStyle.define([
      { tag: tags.keyword, color: "var(--code-keyword)" },
      { tag: [tags.string, tags.special(tags.string), tags.regexp], color: "var(--code-string)" },
      { tag: [tags.number, tags.bool], color: "var(--code-number)" },
      { tag: [tags.null, tags.atom], color: "var(--z-muted-f)" },
      { tag: [tags.comment, tags.lineComment, tags.blockComment], color: "var(--code-comment)" },
      { tag: [tags.function(tags.variableName), tags.definition(tags.variableName), tags.className], color: "var(--code-name)" },
      { tag: tags.propertyName, color: "var(--code-property)" },
    ]);

    const breakpointLines = (current) => {
      const lines = [];
      current.field(breakpoints).between(0, current.doc.length, (from) => {
        lines.push(current.doc.lineAt(from).number);
      });
      return [...new Set(lines)].sort((a, b) => a - b);
    };

    const editorView = new EditorView({
      parent,
      state: EditorState.create({
        doc,
        extensions: [
          breakpoints,
          gutter({
            class: "cm-breakpoints",
            markers: (current) => current.state.field(breakpoints),
            initialSpacer: () => marker,
            domEventHandlers: { mousedown: (current, block) => toggle(current, block.from) },
          }),
          lineNumbers({ domEventHandlers: { mousedown: (current, block) => toggle(current, block.from) } }),
          highlightActiveLineGutter(),
          highlightActiveLine(),
          drawSelection(),
          commands.history(),
          language.indentOnInput(),
          language.bracketMatching(),
          language.syntaxHighlighting(colors),
          javascript.javascript(),
          pausedField,
          coverageField,
          theme,
          keymap.of([
            { key: "Mod-Enter", run: () => {
              hooks.run();
              return true;
            } },
            commands.indentWithTab,
            ...commands.defaultKeymap,
            ...commands.historyKeymap,
          ]),
          EditorView.updateListener.of((update) => {
            if (update.docChanged) hooks.changed(update.state.doc.toString());
            const before = update.startState.field(breakpoints);
            if (update.docChanged || before !== update.state.field(breakpoints)) {
              hooks.breakpoints(breakpointLines(update.state));
            }
          }),
        ],
      }),
    });

    const lineDecorations = (entries) => Decoration.set(entries
      .filter(([number]) => number >= 1 && number <= editorView.state.doc.lines)
      .sort((a, b) => a[0] - b[0])
      .map(([number, className]) => Decoration.line({ class: className }).range(editorView.state.doc.line(number).from)));

    return {
      text: () => editorView.state.doc.toString(),
      setText(text) {
        editorView.dispatch({ changes: { from: 0, to: editorView.state.doc.length, insert: text }, effects: clearEffect.of(null) });
      },
      breakpoints: () => breakpointLines(editorView.state),
      setPausedLine(number) {
        editorView.dispatch({ effects: lineEffect.of(number ? lineDecorations([[number, "cm-paused-line"]]) : Decoration.none) });
        if (number) this.reveal(number, false);
      },
      setCoverage(lines) {
        editorView.dispatch({ effects: coverageEffect.of(lines ? lineDecorations([...lines]) : Decoration.none) });
      },
      reveal(number, focus = true) {
        if (number < 1 || number > editorView.state.doc.lines) return;
        const at = editorView.state.doc.line(number).from;
        editorView.dispatch({ selection: { anchor: at }, effects: EditorView.scrollIntoView(at, { y: "center" }) });
        if (focus) editorView.focus();
      },
    };
  }

  function plainEditor(parent, doc, hooks) {
    const area = element("textarea", { class: "z-textarea plain-editor", spellcheck: "false" });
    area.value = doc;
    area.addEventListener("input", () => hooks.changed(area.value));
    area.addEventListener("keydown", (event) => {
      if (event.key === "Enter" && (event.ctrlKey || event.metaKey)) {
        event.preventDefault();
        hooks.run();
      }
    });
    parent.append(area);
    return {
      text: () => area.value,
      setText(text) {
        area.value = text;
      },
      breakpoints: () => [],
      setPausedLine() {},
      setCoverage() {},
      reveal() {
        area.focus();
      },
    };
  }

  // Under its path in the suite, so the test's imports resolve as in a run.
  function load(test) {
    if (!editor) return;
    showMain({ name: test.name, runtime: test.runtime, files: test.files }, test.source, test.module);
    clearConsole();
    const first = test.runtime ? "after test262.fyi's runtime, as its shell runs it, " : "";
    line("info", [element("span", {}, `${test.name} as test262.fyi's runner prepared it. Run executes it ${first}as one ${test.module ? "module" : "script"}, without the strict rerun.`)]);
    document.querySelector('#views-tab a[data-view="shell"]').click();
  }

  function showMain(file, source, module) {
    main = file;
    $("main-name").textContent = main.name === MAIN ? "Main" : main.name;
    $("main-name").title = main.name;
    $("back-to-main").hidden = main.name === MAIN;
    $("as-module").checked = module;
    editor.setText(source);
    editor.setCoverage(null);
  }

  function storedSource() {
    try {
      return localStorage.getItem(SOURCE_KEY) || SAMPLE;
    } catch (error) {
      return SAMPLE;
    }
  }

  async function startShell() {
    Values.setMembers(async (handle) => {
      const event = await ask("properties", handle);
      return event && event.members ? event.members : [];
    });
    let saveTimer = 0;
    editor = await createEditor($("editor"), storedSource(), {
      run,
      changed(text) {
        listBytecode();
        // A test opened from test262 is not kept, `main.js` is.
        if (main.name !== MAIN) return;
        clearTimeout(saveTimer);
        saveTimer = setTimeout(() => {
          try {
            localStorage.setItem(SOURCE_KEY, text);
          } catch (error) {
            // Where storage is refused, the program lasts for the page.
          }
        }, 300);
      },
      breakpoints(lines) {
        renderBreakpoints(lines);
        send("breakpoints", main.name, ...lines);
      },
    });
    renderBreakpoints(editor.breakpoints());
    // Without JavaScript Promise Integration nothing can stop a program, so the debugger is off.
    if (!jspi) {
      $("debugging").checked = false;
      $("debugging").disabled = true;
      $("exceptions").disabled = true;
    }

    $("run").addEventListener("click", run);
    $("stop").addEventListener("click", stop);
    $("pause").addEventListener("click", pauseOrResume);
    $("debugging").addEventListener("change", startEngine);
    $("exceptions").addEventListener("change", () => send("exceptions", $("exceptions").value));
    $("clear-console").addEventListener("click", clearConsole);
    $("back-to-main").addEventListener("click", () => showMain({ name: MAIN, runtime: "", files: [] }, storedSource(), false));
    $("as-module").addEventListener("change", listBytecode);
    $("reset-main").addEventListener("click", () => showMain({ name: MAIN, runtime: "", files: [] }, SAMPLE, false));
    for (const button of document.querySelectorAll("[data-step]")) {
      button.addEventListener("click", () => step(button.dataset.step));
    }
    document.getElementById("side-tab").addEventListener("click", (event) => {
      const link = event.target.closest("a[data-panel]");
      if (!link) return;
      event.preventDefault();
      showPanel(link.dataset.panel);
    });
    document.addEventListener("keydown", (event) => {
      if (event.key === "F8" && (running || paused)) {
        event.preventDefault();
        pauseOrResume();
        return;
      }
      if (!paused) return;
      const keys = { F10: "step-over", F11: event.shiftKey ? "step-out" : "step-into" };
      if (keys[event.key]) {
        event.preventDefault();
        step(keys[event.key]);
      }
    });
    await startEngine();
  }

  document.addEventListener("DOMContentLoaded", startShell);

  return { load };
})();
