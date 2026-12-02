// The engine of this repository, built from its source rather than downloaded.
import fs from 'node:fs';
import { join } from 'node:path';
import { $ } from '../../util.js';

const root = join(import.meta.dirname, '..', '..', '..', '..', '..');
export const binary = join(root, 'target', 'release', process.platform === 'win32' ? 'rockjumper.exe' : 'rockjumper');
// `$262` as a file of its own, run before a test so the includes ahead of the runtime find it.
export const early = join(process.cwd(), 'rockjumper-262.js');

export default async () => {
  $(`cargo build --release --quiet --manifest-path ${join(root, 'Cargo.toml')} -p rockjumper_cli`);
  let runtime = fs.readFileSync(join(import.meta.dirname, 'runtime.js'), 'utf8');
  runtime = runtime.replace('$SOURCE', JSON.stringify(runtime.replace('$SOURCE', '""')));
  fs.writeFileSync(early, runtime);
  const revision = $(`git -C ${root} rev-parse --short HEAD`).trim();
  const version = $(`${binary} --version`).trim().split(' ').pop();
  return { version: `${version} (${revision})` };
};
