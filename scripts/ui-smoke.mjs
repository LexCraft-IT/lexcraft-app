#!/usr/bin/env node
// The UI smoke test (M2 task 7; lexcraft-core's spec §10.7): the real app, its real WebView2 window, driven through
// tauri-driver's WebDriver on Windows (macOS has no WKWebView driver). A development build on a data folder and a
// keychain item of the test's own (`dev_run`: no login item, no question), with the resources task 2 builds:
// - the window reaches the local server's page and the web is signed in as the local profile, without a form;
// - a write from the page itself (its cookie, its header) is accepted, and reads back;
// - the window refuses to leave its origin;
// - when the session ends the app quits and leaves no server behind.
// It also prints the memory the shell, its server and the WebView hold, the page open and used (a measure, not a check).
// Each check prints one line; any failure exits 1.
//   node scripts/ui-smoke.mjs    (after fetch-node, build-resources and `cargo build`; tauri-driver on the PATH)
import { spawn, execFileSync } from 'node:child_process';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { randomBytes } from 'node:crypto';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const windows = process.platform === 'win32';
const triple = /^host: (\S+)$/m.exec(execFileSync('rustc', ['-vV'], { encoding: 'utf8' }))[1];
const app = path.join(root, 'src-tauri/target/debug', windows ? 'lexcraft.exe' : 'lexcraft');
const work = mkdtempSync(path.join(tmpdir(), 'lexcraft-ui-smoke-'));
const keyService = `it.lexcraft.app.ui-smoke-${randomBytes(6).toString('hex')}`;
const DRIVER = 'http://127.0.0.1:4444';
/** G-618's cap, in private bytes, with the window open and used. */
const MEMORY_CAP_MB = 450;

let passed = 0;
let failed = 0;
function check(name, ok, detail = '') {
  if (ok) passed += 1;
  else failed += 1;
  console.log(`${ok ? 'ok' : 'NOT OK'} ${passed + failed} - ${name}${ok || !detail ? '' : `: ${detail}`}`);
}

const env = {
  ...process.env,
  LEXCRAFT_NODE: path.join(root, 'src-tauri/binaries', `node-${triple}${windows ? '.exe' : ''}`),
  LEXCRAFT_RESOURCES: path.join(root, 'src-tauri/resources'),
  LEXCRAFT_DATA_DIR: path.join(work, 'data'),
  LEXCRAFT_KEY_SERVICE: keyService,
};
const nativeDriver = process.env.EDGEWEBDRIVER ? path.join(process.env.EDGEWEBDRIVER, 'msedgedriver.exe') : undefined;
const driver = spawn('tauri-driver', nativeDriver ? ['--native-driver', nativeDriver] : [], { env, stdio: ['ignore', 'inherit', 'inherit'] });

async function wd(method, url, body) {
  const response = await fetch(`${DRIVER}${url}`, {
    method,
    headers: { 'content-type': 'application/json' },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const json = await response.json().catch(() => ({}));
  if (!response.ok) throw new Error(`${method} ${url}: ${response.status} ${JSON.stringify(json).slice(0, 300)}`);
  return json.value;
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
async function until(what, test, seconds = 60) {
  const deadline = Date.now() + seconds * 1000;
  let last;
  while (Date.now() < deadline) {
    try {
      last = await test();
      if (last) return last;
    } catch (error) {
      last = error instanceof Error ? error.message : String(error);
    }
    await sleep(500);
  }
  throw new Error(`${what}: not within ${seconds} s (${String(last).slice(0, 200)})`);
}

/** The server processes this run started (their command line names its data folder). */
function serversLeft() {
  try {
    const out = windows
      // Node processes only: the query's own command line holds the words it looks for.
      ? execFileSync('powershell.exe', ['-NoProfile', '-Command', "Get-CimInstance Win32_Process | Where-Object { $_.Name -like 'node*' -and $_.CommandLine -like '*main.cjs*' } | Select-Object -ExpandProperty ProcessId"], { encoding: 'utf8' })
      : execFileSync('pgrep', ['-f', 'resources/server/main.cjs'], { encoding: 'utf8' });
    return out.split(/\s+/).filter(Boolean);
  } catch {
    return [];
  }
}

let session;
try {
  await until('tauri-driver', () => fetch(`${DRIVER}/status`).then((r) => r.ok), 30);
  try {
    session = (await wd('POST', '/session', { capabilities: { alwaysMatch: { 'tauri:options': { application: app } } } })).sessionId;
  } catch (error) {
    // Where the WebView wrote its debugging port, if anywhere: the driver looks for it in the folder it chose.
    if (windows) {
      const found = execFileSync('powershell.exe', ['-NoProfile', '-Command',
        "Get-ChildItem -Path $env:LOCALAPPDATA, $env:TEMP -Recurse -Filter DevToolsActivePort -ErrorAction SilentlyContinue | ForEach-Object { $_.FullName + ' ' + $_.LastWriteTime.ToString('s') }"], { encoding: 'utf8' }).trim();
      console.log(`# DevToolsActivePort files: ${found || 'none'}`);
    }
    throw error;
  }
  const run = (script, args = []) => wd('POST', `/session/${session}/execute/sync`, { script, args });
  const runAsync = (script, args = []) => wd('POST', `/session/${session}/execute/async`, { script, args });

  const url = await until('the server page', async () => {
    const current = await wd('GET', `/session/${session}/url`);
    return /^http:\/\/127\.0\.0\.1:\d+\//.test(current) ? current : null;
  }, 90);
  check('the window reaches the local server on 127.0.0.1', true, url);
  const origin = new URL(url).origin;

  // Signed in: the page itself, with its cookie, is the local profile, and it is not the sign-in page. The name is
  // not always on screen (a collapsed menu), so the page asks the server, as the web does at load.
  const signedIn = await until('the signed-in page', async () => {
    const state = await runAsync(`
      const done = arguments[arguments.length - 1];
      fetch('/api/auth/me').then(async (r) => done({ status: r.status, me: r.ok ? (await r.json()).username : null, path: location.pathname }))
        .catch((e) => done({ error: String(e), path: location.pathname }));`);
    return state.status === 200 && state.me === 'profilo-locale' && state.path !== '/login' ? state : null;
  }, 60).catch(async (error) => {
    const page = await run('return location.href + " | " + (document.body ? document.body.innerText.slice(0, 300) : "")').catch(() => '?');
    throw new Error(`${error.message}; the page: ${page}`);
  });
  check('the web is signed in as the local profile, without a sign-in form', signedIn.me === 'profilo-locale', JSON.stringify(signedIn));

  const write = await runAsync(`
    const done = arguments[arguments.length - 1];
    fetch('/api/dossiers', { method: 'POST', headers: { 'Content-Type': 'application/json', 'X-VisuaLex-Client': 'web' }, body: JSON.stringify({ name: 'Prova UI' }) })
      .then(async (r) => { const created = await r.json(); const read = await fetch('/api/dossiers/' + created.id); done({ status: r.status, read: read.status, name: (await read.json()).name }); })
      .catch((e) => done({ error: String(e) }));`);
  check('a write from the page (its cookie, its header) is accepted and reads back', write.status === 201 && write.read === 200 && write.name === 'Prova UI', JSON.stringify(write));

  // The memory measure (task 7, G-618): per process, private bytes (what the process alone holds; the cap is read on
  // it) and working set (which counts the pages the WebView2 processes share once per process), with the WebView2
  // process kind from its command line. Once with the window open and used, once 20 s after minimising it.
  if (windows) {
    const measure = (label) => {
      const script = [
        "$rows = Get-CimInstance Win32_Process | Where-Object { $_.Name -like 'lexcraft*' -or $_.Name -like 'node*' -or $_.Name -like 'msedgewebview2*' }",
        "foreach ($r in $rows) { $p = Get-Process -Id $r.ProcessId -ErrorAction SilentlyContinue; if ($p) {",
        "  $kind = if ($r.CommandLine -match '--type=([a-z-]+)') { $Matches[1] } else { 'main' }",
        "  '{0}|{1}|{2}|{3}' -f $r.Name, $kind, [math]::Round($p.PrivateMemorySize64 / 1MB), [math]::Round($p.WorkingSet64 / 1MB) } }",
      ].join('; ');
      const rows = execFileSync('powershell.exe', ['-NoProfile', '-Command', script], { encoding: 'utf8' }).trim().split(/\r?\n/).filter(Boolean);
      let privateTotal = 0;
      let workingTotal = 0;
      for (const row of rows) {
        const [name, kind, priv, ws] = row.split('|');
        // The test's own Node (this script) is not the app's: the app's server is the bundled node-<triple>.exe.
        if (name.toLowerCase() === 'node.exe') continue;
        privateTotal += Number(priv) || 0;
        workingTotal += Number(ws) || 0;
        console.log(`# memory ${label}: ${name} ${kind} private=${priv} MB working=${ws} MB`);
      }
      console.log(`# memory ${label}: total private=${privateTotal} MB working=${workingTotal} MB`);
      return privateTotal;
    };
    const open = measure('open');
    // G-618: the cap is read on private bytes, with the window open and used (450 MB; 500 once the MCP ships).
    check(`the app holds at most ${MEMORY_CAP_MB} MB of private memory with the window open and used`, open > 0 && open <= MEMORY_CAP_MB, `${open} MB`);
    try {
      await wd('POST', `/session/${session}/window/minimize`, {});
      await sleep(20_000);
      measure('minimised');
    } catch (error) {
      console.log(`# memory minimised: not measured (${error instanceof Error ? error.message.slice(0, 120) : error})`);
    }
    await wd('POST', `/session/${session}/window/maximize`, {}).catch(() => null);
  }

  await run("window.location.href = 'http://127.0.0.1:1/'");
  await sleep(1500);
  const after = await wd('GET', `/session/${session}/url`);
  check('the window refuses another 127.0.0.1 port', after.startsWith(origin), after);

  await wd('DELETE', `/session/${session}`);
  session = undefined;
  await until('the server stopping', () => serversLeft().length === 0, 15).catch(() => null);
  check('the app gone, no server is left behind', serversLeft().length === 0, serversLeft().join(' '));
} catch (error) {
  check('the smoke test ran to its end', false, error instanceof Error ? error.message : String(error));
} finally {
  if (session) await wd('DELETE', `/session/${session}`).catch(() => null);
  driver.kill();
  // The test's own keychain item.
  if (windows) {
    try { execFileSync('cmdkey', [`/delete:${keyService}`], { stdio: 'ignore' }); } catch { /* none, or named otherwise */ }
  }
  rmSync(work, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
}
console.log(`${passed} / ${passed + failed} checks passed`);
process.exit(failed === 0 ? 0 : 1);
