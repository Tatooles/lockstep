// Builds wasm-nds/ (the DS core) and copies the module to src/nds/lockstep_nds.wasm.
//   node tools/build-wasm-nds.ts        (needs rustup with the wasm32-unknown-unknown target)

import { execFileSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, statSync } from 'node:fs';
import { homedir } from 'node:os';
import { join } from 'node:path';

const root = join(import.meta.dirname, '..');
const crate = join(root, 'wasm-nds');
const local = join(homedir(), '.cargo', 'bin', 'cargo');
const cargo = existsSync(local) ? local : 'cargo';
execFileSync(cargo, ['build', '--release', '--lib', '--target', 'wasm32-unknown-unknown'], { cwd: crate, stdio: 'inherit' });
const built = join(crate, 'target', 'wasm32-unknown-unknown', 'release', 'lockstep_nds.wasm');
mkdirSync(join(root, 'src', 'nds'), { recursive: true });
const dest = join(root, 'src', 'nds', 'lockstep_nds.wasm');
copyFileSync(built, dest);
console.log(`${dest} (${(statSync(dest).size / 1024).toFixed(0)} KB)`);
