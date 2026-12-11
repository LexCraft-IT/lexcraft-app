#!/usr/bin/env node
// What the app ships beside the shell (docs/plans/m2-shell.md, Part 1), built from the pinned submodules with their own
// scripts, never rewritten here:
// - src-tauri/resources/server: lexcraft-core's local server, `npm run build:local` (main.cjs, sql/, the driver);
// - src-tauri/resources/mcp: lexcraft-mcp's local entry (T145), `npm run build:local`, one file the AI application launches;
// - src-tauri/resources/web: lexcraft-web's app, its production build.
//   node scripts/build-resources.mjs [--only=server|mcp|web]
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

/** What `SCRIPT_RESOURCE` (src-tauri/src/mcp.rs) launches. */
const MCP_SCRIPT = 'lexcraft-mcp-local.mjs';
const only = process.argv.find((arg) => arg.startsWith('--only='))?.slice('--only='.length);
const FROM = { server: 'core', mcp: 'mcp', web: 'web' };
if (only && !Object.hasOwn(FROM, only)) throw new Error(`[build-resources] --only=${only}: server, mcp or web`);
const parts = only ? [only] : Object.keys(FROM);
const server = path.join(root, 'core/apps/server');
const mcp = path.join(root, 'mcp');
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
if (parts.includes('mcp')) {
  if (!existsSync(path.join(mcp, 'package.json'))) throw new Error('[build-resources] mcp/ is missing: git submodule update --init');
  run(mcp, 'ci');
  run(mcp, 'run', 'build:local');
  fresh('mcp');
  // The one file, without esbuild's report beside it.
  cpSync(path.join(mcp, 'dist-local', MCP_SCRIPT), path.join(resources, 'mcp', MCP_SCRIPT));
}
if (parts.includes('web')) {
  if (!existsSync(path.join(web, 'package.json'))) throw new Error('[build-resources] web/ is missing: git submodule update --init');
  run(web, 'ci');
  run(web, 'run', 'build');
  fresh('web');
  cpSync(path.join(web, 'dist'), path.join(resources, 'web'), { recursive: true });
}
console.log(`[build-resources] src-tauri/resources/{${parts.join(',')}} built from the pinned ${parts.map((part) => FROM[part]).join(', ')}`);
