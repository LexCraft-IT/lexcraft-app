#!/usr/bin/env node
// What the app ships beside the shell (docs/plans/m2-shell.md, Part 1), built from the pinned submodules with their own
// scripts, never rewritten here:
// - src-tauri/resources/server: lexcraft-core's local server, `npm run build:local` (main.cjs, sql/, the driver);
// - src-tauri/resources/web: lexcraft-web's app, its production build.
//   node scripts/build-resources.mjs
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

const server = path.join(root, 'core/apps/server');
const web = path.join(root, 'web/app');
for (const dir of [server, web]) if (!existsSync(path.join(dir, 'package.json'))) throw new Error(`[build-resources] ${path.relative(root, dir)} is missing: git submodule update --init`);

run(server, 'ci');
run(server, 'exec', '--', 'prisma', 'generate');
run(server, 'run', 'local:generate');
run(server, 'run', 'build:local');
run(web, 'ci');
run(web, 'run', 'build');

rmSync(resources, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
cpSync(path.join(server, 'dist-local'), path.join(resources, 'server'), { recursive: true, filter: (from) => path.basename(from) !== 'meta.json' });
cpSync(path.join(web, 'dist'), path.join(resources, 'web'), { recursive: true });
console.log('[build-resources] src-tauri/resources/{server,web} built from the pinned core and web');
