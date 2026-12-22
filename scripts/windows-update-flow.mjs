#!/usr/bin/env node
// An update on Windows while an AI application is using LexCraft: its MCP process runs the installed node.exe, and a
// calculator the installed Python, for as long as that application is open. Windows does not let a running program be
// written over, so the new installer must close those two, and nothing else
// (src-tauri/windows/hooks.nsh). Windows only, after `tauri build`, on a computer without LexCraft: CI.
//   node scripts/windows-update-flow.mjs [<installer>]
// The installed version is made «old» by hand: a few files are changed, and must come back as the installer has them.
import { spawn, spawnSync } from 'node:child_process';
import { createHash, createHmac } from 'node:crypto';
import { appendFileSync, copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync } from 'node:fs';
import http from 'node:http';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

if (process.platform !== 'win32') {
  console.error('[windows-update-flow] Windows only');
  process.exit(1);
}
const bundle = path.join(path.dirname(fileURLToPath(import.meta.url)), '../src-tauri/target/release/bundle/nsis');
const installer = path.resolve(process.argv[2] ?? path.join(bundle, readdirSync(bundle).find((name) => name.endsWith('-setup.exe')) ?? 'missing'));
const home = path.join(process.env.LOCALAPPDATA, 'LexCraft');
if (existsSync(home)) {
  console.error(`[windows-update-flow] ${home} is there already: not run on a computer that has LexCraft`);
  process.exit(1);
}
const neighbour = `${home} altro`;
const guest = path.join(home, 'di un altro');
const base = mkdtempSync(path.join(tmpdir(), 'lxu-'));
const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
let failed = 0;
const check = (name, ok, detail = '') => {
  if (!ok) failed += 1;
  console.log(`${ok ? 'ok' : 'NOT OK'} - ${name}${ok ? '' : `: ${typeof detail === 'string' ? detail : JSON.stringify(detail)}`}`);
};
const digest = (file) => (existsSync(file) ? createHash('sha256').update(readFileSync(file)).digest('hex') : 'missing');
/** The processes whose program is under `folder`: { id, file }. */
function running(folder) {
  const script = "Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath } | ForEach-Object { \"$($_.ProcessId)|$($_.ExecutablePath)\" }";
  const out = spawnSync('powershell', ['-NoProfile', '-Command', script], { encoding: 'utf8' }).stdout ?? '';
  return out.split(/\r?\n/).map((line) => line.split('|')).filter(([, file]) => file?.toLowerCase().startsWith(`${folder.toLowerCase()}\\`)).map(([id, file]) => ({ id: Number(id), file }));
}
/** Runs a program to its end; `null` when it is still there after `ms` (a question on the screen that no one answers). */
function run(file, args, ms) {
  const child = spawn(file, args, { stdio: 'ignore' });
  return new Promise((resolve) => {
    const timer = setTimeout(() => {
      spawnSync('taskkill', ['/PID', String(child.pid), '/T', '/F']);
      resolve(null);
    }, ms);
    child.once('exit', (code) => { clearTimeout(timer); resolve(code); });
    child.once('error', () => { clearTimeout(timer); resolve(-1); });
  });
}

// --- The app, as far as the MCP process sees it (lexcraft-core's src/local/mcp.ts) ---
const token = 'U'.repeat(43);
const tokenHash = createHash('sha256').update(token).digest('hex');
const address = `\\\\.\\pipe\\lexcraft-update-${process.pid}`;
const app = http.createServer((req, res) => {
  req.resume();
  const send = (body) => res.writeHead(200, { 'content-type': 'application/json' }).end(JSON.stringify(body));
  const url = new URL(req.url, 'http://x');
  if (url.pathname === '/__lexcraft/mcp/hello') return send({ proof: createHmac('sha256', tokenHash).update(`lexcraft-mcp-server:${url.searchParams.get('nonce')}`).digest('hex') });
  if (url.pathname === '/__lexcraft/mcp/connection') return send({ access: 'full', glosses: false, calculators: true });
  if (url.pathname === '/__lexcraft/mcp/calculators') {
    if (req.method === 'POST') return res.writeHead(204).end();
    return send({ folder: null, tools: [{ name: 'interessi_legali', title: 'Interessi legali', line: 'Fra due date', group: 'Interessi', on: true, writes: false, superseded: false }] });
  }
  res.writeHead(404).end();
});

/** The AI application: starts the installed MCP process, and starts it again whenever it goes, as some do. */
function aiApplication() {
  const state = { child: null, open: true, starts: 0 };
  const waiting = new Map();
  let id = 0;
  const begin = () => {
    if (!state.open) return;
    let child;
    try {
      child = spawn(path.join(home, 'node.exe'), [path.join(home, 'mcp/lexcraft-mcp-local.mjs')], {
        cwd: base, env: { SystemRoot: process.env.SystemRoot, TEMP: base, TMP: base, LEXCRAFT_MCP_TOKEN: token, LEXCRAFT_MCP_ADDRESS: address }, stdio: ['pipe', 'pipe', 'ignore'],
      });
    } catch {
      // The installer is writing it: Node throws EBUSY or EPERM here, where a missing file is an «error» event.
      setTimeout(begin, 100);
      return;
    }
    state.child = child;
    let rest = '';
    child.stdin.on('error', () => undefined);
    child.stdout.on('data', (chunk) => {
      const lines = (rest + chunk).split('\n');
      rest = lines.pop();
      for (const line of lines) {
        const message = JSON.parse(line);
        waiting.get(message.id)?.(message);
      }
    });
    const again = () => { if (state.child === child) { state.child = null; setTimeout(begin, 100); } };
    child.once('spawn', () => { state.starts += 1; });
    child.once('error', again);
    child.once('exit', again);
  };
  begin();
  const request = (method, params) => new Promise((resolve, reject) => {
    const mine = (id += 1);
    const timer = setTimeout(() => reject(new Error(`${method}: no answer in 60 s`)), 60_000);
    waiting.set(mine, (message) => { clearTimeout(timer); resolve(message.result ?? message.error); });
    state.child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id: mine, method, params })}\n`);
  });
  const calculate = async () => {
    await request('initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'windows-update-flow', version: '1' } });
    state.child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' })}\n`);
    const answer = await request('tools/call', { name: 'lexcraft_usa_calcolatore', arguments: { nome: 'interessi_legali', argomenti: { capitale: 10000, data_inizio: '2023-01-01', data_fine: '2026-06-30' } } });
    return JSON.stringify(answer).includes('1028.66');
  };
  return { state, calculate, close: () => { state.open = false; state.child?.kill(); } };
}

const OLD = ['node.exe', 'python/python.exe', 'python/python312.dll', 'legal-it/main.py', 'legal-it/mcp_legal_it/cli.py', 'mcp/lexcraft-mcp-local.mjs'];
let ai = null;
let strangers = [];
try {
  await new Promise((resolve) => app.listen(address, resolve));
  check('the version before installs', (await run(installer, ['/S', '/NS'], 300_000)) === 0 && existsSync(path.join(home, 'node.exe')), home);
  const released = Object.fromEntries(OLD.map((file) => [file, digest(path.join(home, file))]));
  // Trailing bytes do not stop a program; the scripts get a comment of theirs.
  for (const file of OLD) appendFileSync(path.join(home, file), file.endsWith('.mjs') ? '\n// old\n' : file.endsWith('.py') ? '\n# old\n' : Buffer.alloc(16));

  ai = aiApplication();
  await wait(1000);
  check('an AI application runs a calculator of the version before', await ai.calculate());
  const before = running(home);
  check('the installed Node and Python are running', ['node.exe', 'python.exe'].every((name) => before.some(({ file }) => file.toLowerCase().endsWith(name))), before);
  // Programs of the same name that are not ours to close: in a folder whose name begins the same way, and in one of
  // someone else's inside the app's (a lawyer may have chosen a folder that holds other programs).
  strangers = [neighbour, guest].map((folder) => {
    mkdirSync(folder);
    copyFileSync(process.execPath, path.join(folder, 'node.exe'));
    return spawn(path.join(folder, 'node.exe'), ['-e', 'setInterval(() => {}, 1000)'], { stdio: 'ignore' });
  });
  const untouched = () => strangers.every((child) => child.exitCode === null && child.signalCode === null) && running(neighbour).length === 1 && running(guest).length === 1;
  await wait(500);
  check('two programs that are not the app\'s are running', untouched());

  // As the updater runs it (tauri-plugin-updater: passive), but for the restart of the app.
  const started = Date.now();
  const code = await run(installer, ['/UPDATE', '/P', '/NS'], 240_000);
  console.log(`the update took ${Math.round((Date.now() - started) / 1000)} s`);
  check('the update ends by itself, with no question on the screen', code === 0, `exit ${code}`);
  for (const file of OLD) check(`${file} is the new one`, digest(path.join(home, file)) === released[file], digest(path.join(home, file)).slice(0, 12));
  check('nothing is left of the file moved aside', !existsSync(path.join(home, 'node.exe.closing')));
  const after = running(home);
  check('nothing of the version before is still running', before.every(({ id }) => !after.some((now) => now.id === id)), { before, after });
  check('the programs that are not the app\'s were left alone', untouched());
  for (let n = 0; n < 50 && !ai.state.child?.pid; n += 1) await wait(200);
  await wait(1000);
  check('the AI application starts it again and runs a calculator of the new version', ai.state.starts > 1 && (await ai.calculate()), ai.state.starts);

  // The installer started by hand runs the uninstaller in place («uninstall first»), so from the app's own folder: it must
  // not close itself. Its exit says nothing (a program closed so may answer 0): the files do.
  const left = () => ['lexcraft.exe', 'node.exe', 'python/python.exe'].filter((file) => existsSync(path.join(home, file)));
  await run(path.join(home, 'uninstall.exe'), ['/S', `_?=${home}`], 120_000);
  check('the uninstaller run in place removes the programs in use', left().length === 0, left());
  check('and leaves the others alone', untouched());

  // Installed again and removed as from Windows' settings, where the uninstaller runs from a copy.
  check('it installs again', (await run(installer, ['/S', '/NS'], 300_000)) === 0 && left().length === 3, left());
  for (let n = 0; n < 50 && !running(home).some(({ file }) => file.toLowerCase() === path.join(home, 'node.exe').toLowerCase()); n += 1) await wait(200);
  await run(path.join(home, 'uninstall.exe'), ['/S'], 120_000);
  for (let n = 0; n < 120 && left().length > 0; n += 1) await wait(500);
  check('the uninstaller removes the programs in use', left().length === 0, left());
  check('and leaves the others alone', untouched());
} catch (error) {
  check('the flow reaches its end', false, error instanceof Error ? error.message : String(error));
} finally {
  ai?.close();
  for (const child of strangers) child.kill();
  app.closeAllConnections();
  app.close();
  await wait(1000);
  for (const folder of [neighbour, home, base]) rmSync(folder, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
}
console.log(failed ? `[windows-update-flow] ${failed} check(s) failed` : '[windows-update-flow] all checks passed');
process.exit(failed ? 1 : 0);
