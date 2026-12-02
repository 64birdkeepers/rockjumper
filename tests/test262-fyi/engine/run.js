// The shell takes d8's command line, so a test runs as it does there.
import fs from 'node:fs';
import { join } from 'node:path';
import { $$ } from '../../util.js';
import { binary, early } from './setup.js';

// What the shell printed on each run, for the report to say why a test failed. The runner keeps
// only whether it passed. A file for each worker, so no two write to one.
const outputs = join(process.cwd(), 'outputs');
fs.mkdirSync(outputs, { recursive: true });
const log = join(outputs, `${process.pid}.jsonl`);

export default (file, module = false) => {
  const flags = fs.readFileSync(file, 'utf8').match(/^flags: \[(.*)\]$/m)?.[1] ?? '';
  // No global `arguments`, and a rejection left unhandled is no failure, as test262 has it.
  const args = [ '--expose-gc', '--allow-natives-syntax', '--no-arguments', '--ignore-unhandled-promises' ];
  // An agent that may not block, which the runner does not pass on.
  if (/\bCanBlockIsFalse\b/.test(flags)) args.push('--no-allow-atomics-wait');
  // The includes come before the runtime, so `$262` runs first, but not for a test meant bare.
  if (!/\braw\b/.test(flags)) args.push(early);
  if (module) args.push('--module');
  args.push(file);

  const start = performance.now();
  const result = $$(binary, args);
  const output = (result.stdout + '\n' + result.stderr).trim().slice(0, 2000);
  fs.appendFileSync(log, JSON.stringify({ file, output, error: result.error, time: performance.now() - start }) + '\n');
  return result;
};
