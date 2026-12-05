#!/usr/bin/env node
// What the app ships beside the shell (docs/plans/m2-shell.md, Part 1), built from the pinned submodules with their own
// scripts, never rewritten here:
// - src-tauri/resources/server: lexcraft-core's local server, `npm run build:local` (main.cjs, sql/, the driver);
// - src-tauri/resources/web: lexcraft-web's app, its production build.
//   node scripts/build-resources.mjs [--only=server|web]
// The web's build is the same files on every system, so CI builds it once (on Linux: lexcraft-web's vite config does
// not build on Windows today) and hands it to the macOS and Windows jobs.
import { cpSync, existsSync, rmSync } from 'node:fs';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const resources = path.join(root, 'src-tauri/resources');

function run(cwd, ...args) {
  // npm is a .cmd on Windows, which only a shell starts; the arguments are fixed here.
  const result = spawnSync('npm', args, { cwd, stdio: 'inherit', shell: process.platform === 'win32' });
  if (result.status !== 0) throw new Error(`[build-resources] npm ${args.join(' ')} failed in ${path.relative(root, cwd)}`);
}

const only = process.argv.find((arg) => arg.startsWith('--only='))?.slice('--only='.length);
if (only && only !== 'server' && only !== 'web') throw new Error(`[build-resources] --only=${only}: server or web`);
const parts = only ? [only] : ['server', 'web'];
const server = path.join(root, 'core/apps/server');
const web = path.join(root, 'web/app');

const fresh = (name) => rmSync(path.join(resources, name), { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
if (parts.includes('server')) {
  if (!existsSync(path.join(server, 'package.json'))) throw new Error('[build-resources] core/ is missing: git submodule update --init');
  run(server, 'ci');
  run(server, 'exec', '--', 'prisma', 'generate');
  run(server, 'run', 'local:generate');
  run(server, 'run', 'build:local');
  fresh('server');
  cpSync(path.join(server, 'dist-local'), path.join(resources, 'server'), { recursive: true, filter: (from) => path.basename(from) !== 'meta.json' });
  if (!existsSync(path.join(resources, 'server/node_modules/better-sqlite3/package.json'))) throw new Error('[build-resources] the server was built without its driver');
}
if (parts.includes('web')) {
  if (!existsSync(path.join(web, 'package.json'))) throw new Error('[build-resources] web/ is missing: git submodule update --init');
  run(web, 'ci');
  run(web, 'run', 'build');
  fresh('web');
  cpSync(path.join(web, 'dist'), path.join(resources, 'web'), { recursive: true });
}
console.log(`[build-resources] src-tauri/resources/{${parts.join(',')}} built from the pinned ${parts.map((p) => (p === 'server' ? 'core' : 'web')).join(' and ')}`);
