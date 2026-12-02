// Runs this engine alone through upstream's test262.fyi harness, copied to `work/`, on test262's
// main, with each suite, edition, feature and failing test in `results/<version>/report.md`.
import child_process from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import { basename, join } from 'node:path';

const engine = 'rockjumper';
const here = import.meta.dirname;
const work = join(here, 'work');
const outsideGit = source => basename(source) !== '.git';

fs.rmSync(work, { recursive: true, force: true });
fs.cpSync(join(here, 'data'), work, { recursive: true, filter: outsideGit });
fs.cpSync(join(here, 'engine'), join(work, 'engines', engine), { recursive: true });
const { $ } = await import(join(work, 'util.js'));
const { default: generate } = await import(join(work, 'controller', 'generate.js'));

const workingDir = join(work, '.test262-fyi');
fs.mkdirSync(workingDir, { recursive: true });
process.chdir(workingDir);

// All of test262 as it is now, as test262.fyi runs it.
console.log('fetching test262...');
$('git init --quiet test262');
$('git -C test262 fetch --quiet --depth=1 https://github.com/tc39/test262.git main');
$('git -C test262 checkout --quiet FETCH_HEAD');

console.log(`running ${engine}...`);
child_process.execFileSync('node', [ join(work, 'runner', 'index.js'), engine ], { stdio: 'inherit' });

// The harness sums the passes up by folder, edition and feature.
await generate();

const read = file => JSON.parse(fs.readFileSync(file, 'utf8'));
const { version, passes } = read(join('results', `${engine}.json`));
const meta = read(join('deploy', 'meta.json'));
const index = read(join('deploy', 'index.json'));

// What the shell printed, by test. The last run of a test is the one that failed, as the strict
// rerun follows only a pass.
const runs = {};
for (const log of fs.readdirSync('outputs')) {
  for (const line of fs.readFileSync(join('outputs', log), 'utf8').split('\n')) {
    if (!line) continue;
    const run = JSON.parse(line);
    runs[run.file.slice('test262/test/'.length, -`.${engine}`.length)] = run;
  }
}

// Why a test failed by the runner's rules, an error the shell printed, a negative test that did not
// throw its type, or an async one that never said it completed.
const tests = join(workingDir, 'test262', 'test') + '/';
const why = file => {
  const run = runs[file];
  if (!run) return 'not run';
  // Each line without the place the shell names first, its paths taken from the test folder.
  const lines = run.output.split('\n').map(line => line.trim().replace(/^\S+:\d+: /, '').replaceAll(tests, '')).filter(Boolean);
  const thrown = lines.find(line => /error|exception|panic/i.test(line));
  const abnormal = `${run.time >= 10000 ? 'timed out after 10 s' : 'exited abnormally'}${lines[0] ? `: ${lines[0]}` : ''}`;
  const got = thrown ?? (run.error ? abnormal : null);
  const negative = fs.readFileSync(join('test262', 'test', file), 'utf8')
    .match(/^negative:\s*\n\s*phase:\s*(.*)\s*\n\s*type:\s*(.*)\s*$/m);
  if (negative) {
    const expected = `${negative[2].trim()} at ${negative[1].trim()}`;
    return got ? `expected ${expected}, got ${got}` : `no error, expected ${expected}`;
  }
  return got ?? 'never printed Test262:AsyncTestComplete';
};

const percent = (passed, total) => `${(100 * passed / total).toFixed(2)}%`;
const code = text => `\`${text.replaceAll('`', "'")}\``;
const table = (head, rows) => [
  `| ${head} | passed | of | | failing |`,
  '| --- | ---: | ---: | ---: | ---: |',
  ...rows.map(([ label, { total, engines } ]) =>
    `| ${label} | ${engines[engine]} | ${total} | ${percent(engines[engine], total)} | ${total - engines[engine]} |`)
];
const failingCount = ({ total, engines }) => total - engines[engine];

const seconds = Math.round(meta.times.timeTaken[engine] / 1000);
const took = seconds >= 60 ? `${Math.floor(seconds / 60)} min ${seconds % 60} s` : `${seconds} s`;
// The processor named in full, as the benchmark reports name it.
const system = process.platform === 'darwin'
  ? `macOS ${$('sw_vers -productVersion').trim()} with ${os.cpus()[0].model}`
  : meta.times.system;
const out = [
  `# ${engine} ${version.split(' ')[0]} on test262 ${meta.test262.revision}`,
  '',
  `${engine} passes ${index.engines[engine]} of ${index.total} tests, ` +
    `${percent(index.engines[engine], index.total)}. The run took ${took}.` +
    `${system ? ` Measured on ${system}.` : ''}`,
  '',
  ...table('suite', Object.entries(index.files))
];

// What each edition added, named as test262.fyi names it.
const editions = Object.entries(meta.editions)
  .map(([ edition, entry ]) => [ edition === 'undefined' ? 'ESNext' : edition > 6 ? `ES${2009 + Number(edition)}` : `ES${edition}`, entry ]);
out.push('', '## Editions', '', ...table('edition', editions));

// The ones that fail first.
const features = Object.entries(meta.features)
  .sort(([ a, x ], [ b, y ]) => failingCount(y) - failingCount(x) || a.localeCompare(b))
  .map(([ feature, entry ]) => [ entry.proposal?.stage != null ? `${feature} (stage ${entry.proposal.stage})` : feature, entry ]);
out.push('', '## Features', '', ...table('feature', features));

// Grouped by the first two folders, as `built-ins/RegExp` or `language/expressions`.
const failing = Object.keys(passes).filter(file => !passes[file]).sort();
const groups = Map.groupBy(failing, file => file.split('/').slice(0, 2).join('/'));
out.push('', `## Failing tests (${failing.length})`);
for (const [ group, files ] of groups) {
  out.push('', `### ${group} (${files.length})`, '', ...files.map(file => `- ${code(file)}: ${code(why(file).slice(0, 300))}`));
}

const report = join(here, 'results', version.split(' ')[0]);
fs.mkdirSync(report, { recursive: true });
fs.writeFileSync(join(report, 'report.md'), out.join('\n') + '\n');
console.log(`report: ${join(report, 'report.md')}`);

// The report holds what the run found, so its copy of the harness and test262 can go.
process.chdir(here);
fs.rmSync(work, { recursive: true, force: true });
