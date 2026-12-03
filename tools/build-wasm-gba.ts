// Builds wasm-gba/ (the GBA core) and copies the module to src/gba/lockstep_gba.wasm.
//   node tools/build-wasm-gba.ts        (needs rustup with the wasm32-unknown-unknown target)

import { execFileSync } from 'node:child_process';
import { copyFileSync, existsSync, statSync } from 'node:fs';
import { homedir } from 'node:os';
import { join, resolve } from 'node:path';

const root = resolve(import.meta.dirname, '..');
const crate = join(root, 'wasm-gba');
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
const built = join(crate, 'target', 'wasm32-unknown-unknown', 'release', 'lockstep_gba.wasm');
const dest = join(root, 'src', 'gba', 'lockstep_gba.wasm');
copyFileSync(built, dest);
console.log(`${dest} (${(statSync(dest).size / 1024).toFixed(0)} KB)`);
