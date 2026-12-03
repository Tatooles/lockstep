// Builds wasm-nds/ (the DS core) and copies the module to src/nds/lockstep_nds.wasm.
//   node tools/build-wasm-nds.ts        (needs rustup with the wasm32-unknown-unknown target)

import { execFileSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, statSync } from 'node:fs';
import { homedir } from 'node:os';
import { join, resolve } from 'node:path';

const root = resolve(import.meta.dirname, '..');
const crate = join(root, 'wasm-nds');
const local = join(homedir(), '.cargo', 'bin', 'cargo');
const cargo = existsSync(local) ? local : 'cargo';
// Panic locations in path dependencies (arm-jit) are absolute: make them
// relative to the repo, so the module doesn't depend on where it was built.
// (Cargo joins this array with the crate's .cargo/config.toml rustflags.)
const remap = `target.wasm32-unknown-unknown.rustflags=["--remap-path-prefix=${root}=."]`;
execFileSync(cargo, ['build', '--release', '--lib', '--target', 'wasm32-unknown-unknown', '--config', remap], {
  cwd: crate,
  stdio: 'inherit',
});
const built = join(crate, 'target', 'wasm32-unknown-unknown', 'release', 'lockstep_nds.wasm');
mkdirSync(join(root, 'src', 'nds'), { recursive: true });
const dest = join(root, 'src', 'nds', 'lockstep_nds.wasm');
copyFileSync(built, dest);
console.log(`${dest} (${(statSync(dest).size / 1024).toFixed(0)} KB)`);
