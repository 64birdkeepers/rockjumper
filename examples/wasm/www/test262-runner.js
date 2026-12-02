// test262.fyi's runner, ported from `runner/read.js` and `runner/index.js` of
// https://github.com/test262-fyi/data, MIT License, Copyright (c) 2025 test262.fyi, in
// `LICENSE-TEST262-FYI`. A function, so its text goes to the workers.
function test262Runner() {
  "use strict";

  // `$SOURCE` replaced, as `runner/index.js` and `engines/rockjumper/setup.js` do.
  function runtimeSource(raw) {
    return raw.replace("$SOURCE", JSON.stringify(raw.replace("$SOURCE", '""')));
  }

  // `read.js`'s `read`.
  function prepare(file, contents, preludes, runtime) {
    const alwaysPrelude = runtime + preludes["assert.js"] + preludes["sta.js"];

    const flags = {};
    let flagsRaw = contents.match(/^flags: \[(.*)\]$/m)?.[1];
    if (!flagsRaw && contents.includes("flags:")) {
      // check for md style list as fallback
      flagsRaw = contents.match(/^flags:\n(  - .*\s*\n)+/m);
      if (flagsRaw) flagsRaw = flagsRaw[0].replaceAll("\n  - ", ",").slice(7, -1);
    }
    if (flagsRaw) {
      for (const x of flagsRaw.split(",")) {
        flags[x.trim()] = true;
      }
    }

    const includes = (contents.match(/^includes: \[(.*)\]$/m)?.[1] ?? "").split(",");

    if (!flags.raw) {
      contents = (flags.onlyStrict ? '"use strict";\n' : "") +
        (flags.async ? preludes["doneprintHandle.js"] : "") +
        (includes.reduce((acc, x) => acc + (preludes[x.trim()] ?? ""), "")) +
        alwaysPrelude + contents;
    }

    let negative = contents.match(/^negative:\s*\n\s*phase:\s*(.*)\s*\n\s*type:\s*(.*)\s*$/m);
    if (negative) negative = {
      phase: negative[1],
      type: negative[2],
    };
    if (flags.negative && !negative) negative = true;

    return {
      file,
      contents,
      flags,
      negative,
      strictRerun: !flags.module && !flags.onlyStrict && !flags.noStrict && !flags.raw,
    };
  }

  // `engines/rockjumper/run.js`.
  function shellFlags(contents) {
    const flags = contents.match(/^flags: \[(.*)\]$/m)?.[1] ?? "";
    return { canBlock: !/\bCanBlockIsFalse\b/.test(flags), raw: /\braw\b/.test(flags) };
  }

  // `runner/index.js`'s `run`.
  function judge({ flags, negative }, result) {
    const combined = result.text;
    const lowered = combined.toLowerCase();
    const hasError = result.error || lowered.includes("error") || lowered.includes("exception") || lowered.includes("panic");

    if (negative) {
      if (!hasError) return false;
      if (negative.type && !combined.includes(negative.type)) return false;
      return true;
    }

    if (hasError) return false;
    if (flags.async && !combined.includes("Test262:AsyncTestComplete")) return false;
    return true;
  }

  // `local.js`'s `why`.
  function why(result) {
    const lines = result.output.split("\n").map((line) => line.trim().replace(/^\S+:\d+: /, "").replaceAll("test262/test/", "")).filter(Boolean);
    const thrown = lines.find((line) => /error|exception|panic/i.test(line));
    const abnormal = `${result.timedOut ? "timed out" : "exited abnormally"}${lines[0] ? `: ${lines[0]}` : ""}`;
    const got = thrown ?? (result.error ? abnormal : null);
    if (result.negative) {
      return got ? `expected ${result.negative}, got ${got}` : `no error, expected ${result.negative}`;
    }
    return got ?? (result.async ? "never printed Test262:AsyncTestComplete" : "exited abnormally");
  }

  function features(contents) {
    const inline = contents.match(/^features: \[(.*)\]$/m)?.[1];
    if (inline !== undefined) return inline.split(",").map((feature) => feature.trim()).filter(Boolean);
    const listed = contents.match(/^features:\n((?:\s+- .*\n)+)/m)?.[1];
    return listed ? listed.split("\n").map((line) => line.trim().replace(/^- /, "")).filter(Boolean) : [];
  }

  return { runtimeSource, prepare, shellFlags, judge, why, features };
}
