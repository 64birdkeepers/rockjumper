// The Web Worker that holds an engine, for the shell or for test262.
function rockjumperWorker(runner) {
  "use strict";

  const jspi = typeof WebAssembly.Suspending === "function" && typeof WebAssembly.promising === "function";
  const encoder = new TextEncoder();
  const decoder = new TextDecoder();
  // Milliseconds a run goes between turns that let the page's messages in.
  const TURN_EVERY = 25;

  let module = null;
  let instance = null;
  let kind = "";
  let budget = 0;

  const queue = [];
  let wake = null;
  let lastTurn = 0;

  let files = null;
  let brought = new Map();
  let preludes = null;
  let runtime = "";
  let output = null;
  let timeout = 10000;

  // Addresses and lengths arrive as i32, read unsigned, since the module's memory passes 2 GiB.
  const memory = () => new Uint8Array(instance.exports.memory.buffer);
  const textAt = (at, length) => decoder.decode(memory().subarray(at >>> 0, (at >>> 0) + (length >>> 0)));

  function encode(fields) {
    const parts = fields.map((field) => encoder.encode(String(field)));
    const out = new Uint8Array(parts.reduce((size, part) => size + 4 + part.length, 0));
    const view = new DataView(out.buffer);
    let at = 0;
    for (const part of parts) {
      view.setUint32(at, part.length, true);
      out.set(part, at + 4);
      at += 4 + part.length;
    }
    return out;
  }

  // A macrotask, quicker than `setTimeout`, which a worker clamps when nested.
  const channel = new MessageChannel();
  const waiting = [];
  channel.port1.onmessage = () => waiting.shift()();
  const nextTask = () => new Promise((resolve) => {
    waiting.push(resolve);
    channel.port2.postMessage(0);
  });

  function pollNow() {
    return queue.length > 0 ? 1 : 0;
  }

  function pollWithTurns() {
    const now = performance.now();
    if (now - lastTurn < TURN_EVERY) return pollNow();
    return nextTask().then(() => {
      lastTurn = performance.now();
      return pollNow();
    });
  }

  function commandLength(wait) {
    if (queue.length > 0) return queue[0].length;
    if (!wait || !jspi) return -1;
    return new Promise((resolve) => {
      wake = () => {
        wake = null;
        resolve(queue[0].length);
      };
    });
  }

  function suiteFile(path) {
    return brought.get(path) || (files && files.get(path)) || null;
  }

  function imports(suspending) {
    return {
      host: {
        now: () => performance.now(),
        wall: () => Date.now(),
        random(at, length) {
          const start = at >>> 0;
          const end = start + (length >>> 0);
          // `getRandomValues` fills at most 64 KiB at a time.
          for (let from = start; from < end; from += 65536) {
            crypto.getRandomValues(memory().subarray(from, Math.min(end, from + 65536)));
          }
        },
        emit(at, length) {
          const json = textAt(at, length);
          if (kind === "test262") output = JSON.parse(json);
          else postMessage({ type: "event", json });
        },
        poll: suspending ? new WebAssembly.Suspending(pollWithTurns) : pollNow,
        command_length: suspending ? new WebAssembly.Suspending(commandLength) : commandLength,
        command_read(at) {
          memory().set(queue.shift(), at >>> 0);
        },
        file_length(at, length) {
          const bytes = suiteFile(textAt(at, length));
          return bytes ? bytes.length : -1;
        },
        file_read(at, length, to) {
          memory().set(suiteFile(textAt(at, length)), to >>> 0);
        },
      },
    };
  }

  // Each budget is tried in a fresh instance, since a trap spends one.
  async function calibrate(suspending, candidates) {
    for (const candidate of candidates) {
      instance = await WebAssembly.instantiate(module, imports(suspending));
      const probe = suspending ? WebAssembly.promising(instance.exports.probe) : instance.exports.probe;
      try {
        if (await probe(candidate)) return candidate;
      } catch (error) {
      }
    }
    return candidates[candidates.length - 1];
  }


  let shellTurn = null;
  let busy = false;
  let timer = 0;

  async function turn() {
    if (busy) return;
    busy = true;
    clearTimeout(timer);
    let delay = -1;
    try {
      delay = await shellTurn();
    } catch (error) {
      postMessage({ type: "trap", message: String(error && error.message || error) });
      return;
    } finally {
      busy = false;
    }
    if (queue.length > 0) turn();
    else if (delay >= 0) timer = setTimeout(turn, Math.max(0, delay));
  }

  async function startShell(init) {
    budget = init.budget || await calibrate(jspi, init.candidates);
    postMessage({ type: "calibrated", budget });
    instance = await WebAssembly.instantiate(module, imports(jspi));
    const start = jspi ? WebAssembly.promising(instance.exports.shell_start) : instance.exports.shell_start;
    shellTurn = jspi ? WebAssembly.promising(instance.exports.shell_turn) : instance.exports.shell_turn;
    await start(init.debugging ? 1 : 0, budget);
    turn();
  }


  async function startTest262(init) {
    files = init.files;
    preludes = init.preludes;
    runtime = init.runtime;
    timeout = init.timeout;
    budget = init.budget || await calibrate(false, init.candidates);
    postMessage({ type: "calibrated", budget });
    instance = await WebAssembly.instantiate(module, imports(false));
    postMessage({ type: "ready" });
  }

  function runOnce(test, contents) {
    const shell = runner.shellFlags(contents);
    queue.push(encode([
      "test", test.file, contents, runtime,
      test.flags.module ? 1 : 0, shell.canBlock ? 1 : 0, shell.raw ? 1 : 0, budget, timeout,
    ]));
    output = null;
    try {
      const status = instance.exports.test262_run();
      return { error: status !== 0 || !output || output.timedOut, timedOut: !!(output && output.timedOut), text: output ? output.text : "" };
    } catch (error) {
      // A trap spends the instance.
      queue.length = 0;
      instance = new WebAssembly.Instance(module, imports(false));
      return { error: true, timedOut: false, trapped: true, text: `the engine trapped: ${error && error.message || error}` };
    }
  }

  function runTest({ file, source, imports }) {
    const started = performance.now();
    brought = new Map(imports);
    brought.set(`test/${file}`, encoder.encode(source));
    const test = runner.prepare(file, source, preludes, runtime);
    let result = runOnce(test, test.contents);
    let pass = runner.judge(test, result);
    if (pass && test.strictRerun) {
      result = runOnce(test, `"use strict";\n${test.contents}`);
      pass = runner.judge(test, result);
    }
    postMessage({
      type: "result",
      file,
      pass,
      output: pass ? "" : result.text.slice(0, 4000),
      error: !!result.error,
      timedOut: result.timedOut,
      trapped: !!result.trapped,
      negative: test.negative ? (test.negative.type || "an error") + (test.negative.phase ? ` at ${test.negative.phase}` : "") : "",
      async: !!test.flags.async,
      features: runner.features(source),
      ms: performance.now() - started,
    });
  }

  self.onmessage = async ({ data: message }) => {
    switch (message.type) {
      case "init":
        module = message.module;
        kind = message.kind;
        try {
          if (kind === "shell") await startShell(message);
          else await startTest262(message);
        } catch (error) {
          postMessage({ type: "trap", message: String(error && error.message || error) });
        }
        break;
      case "command":
        queue.push(encode(message.fields));
        if (wake) wake();
        else if (shellTurn && !busy) turn();
        break;
      case "test":
        runTest(message);
        break;
    }
  };
}
