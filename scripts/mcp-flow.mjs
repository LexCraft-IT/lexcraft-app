#!/usr/bin/env node
// The AI applications' connection to Work (T145), end to end, on what the app ships: lexcraft-core's local server and
// lexcraft-mcp's local entry from src-tauri/resources, run by the Node that runs this script (CI: the shipped one).
// The script plays the shell (src-tauri/src/mcp.rs: the grant on the lawyer's yes, the token's file) and the AI
// application (MCP over stdio), on a temporary data folder with a key made for the run. Invented data only.
// With an MCP that has them (T214, T216), a norm read on the computer, through a stand-in for the scrapers' process
// (no network), and a study dossier made and read.
//   node scripts/mcp-flow.mjs [<resources folder>]        (after scripts/build-resources.mjs)
import { spawn } from 'node:child_process';
import { createHash, randomBytes } from 'node:crypto';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, rmSync, statSync, writeFileSync } from 'node:fs';
import http from 'node:http';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const resources = path.resolve(process.argv[2] ?? path.join(path.dirname(fileURLToPath(import.meta.url)), '../src-tauri/resources'));
const SERVER = path.join(resources, 'server/main.cjs');
const MCP = path.join(resources, 'mcp/lexcraft-mcp-local.mjs');
for (const file of [SERVER, MCP]) {
  if (existsSync(file)) continue;
  console.error(`[mcp-flow] ${file} is missing: run scripts/build-resources.mjs first`);
  process.exit(1);
}

const base = mkdtempSync(path.join(tmpdir(), 'lxm-'));
const dataDir = path.join(base, 'data');
const webDir = path.join(base, 'web');
mkdirSync(webDir);
writeFileSync(path.join(webDir, 'index.html'), '<!doctype html><title>LexCraft</title>');
const children = new Set();
const system = { PATH: process.env.PATH, SystemRoot: process.env.SystemRoot };

let failed = 0;
function check(name, ok, detail) {
  if (!ok) failed += 1;
  console.log(`${ok ? 'ok' : 'NOT OK'} - ${name}${ok ? '' : `: ${JSON.stringify(detail)}`}`);
}

/** A child whose stdout is read line by line: `line(match)` answers the first one that matches, past ones included. */
function launch(script, env) {
  const child = spawn(process.execPath, [script], { cwd: base, env: { ...system, ...env }, stdio: ['pipe', 'pipe', 'pipe'] });
  children.add(child);
  const exited = new Promise((resolve) => child.once('exit', (code) => { children.delete(child); resolve(code); }));
  const lines = [];
  const waiting = new Set();
  let rest = '';
  let stderr = '';
  child.stderr.on('data', (chunk) => { stderr += chunk; });
  child.stdout.setEncoding('utf8');
  child.stdout.on('data', (chunk) => {
    const parts = (rest + chunk).split(/\r?\n/);
    rest = parts.pop();
    lines.push(...parts);
    for (const look of [...waiting]) look();
  });
  const line = (match, ms = 30_000) => new Promise((resolve, reject) => {
    const look = () => {
      for (const text of lines) {
        const found = match(text);
        if (!found) continue;
        clearTimeout(timer);
        waiting.delete(look);
        return resolve(found);
      }
    };
    const timer = setTimeout(() => { waiting.delete(look); reject(new Error(`no answer in ${ms} ms; stderr: ${stderr.slice(-500)}`)); }, ms);
    waiting.add(look);
    look();
  });
  return { child, exited, line, send: (text) => child.stdin.write(`${text}\n`) };
}

function call(port, method, target, headers, body) {
  const payload = body === undefined ? undefined : JSON.stringify(body);
  const sent = { host: `127.0.0.1:${port}`, ...headers };
  if (payload !== undefined) Object.assign(sent, { 'content-type': 'application/json', 'content-length': Buffer.byteLength(payload) });
  return new Promise((resolve, reject) => {
    const request = http.request({ host: '127.0.0.1', port, method, path: target, headers: sent, agent: false }, (response) => {
      let text = '';
      response.setEncoding('utf8');
      response.on('data', (chunk) => { text += chunk; });
      response.on('end', () => {
        let json = null;
        try { json = JSON.parse(text); } catch { /* not JSON */ }
        resolve({ status: response.statusCode, json });
      });
    });
    request.on('error', reject);
    if (payload !== undefined) request.write(payload);
    request.end();
  });
}

/** The AI application: the 2025 revision's handshake, and `answer` to each question the server asks its user. */
async function aiApplication(tokenFile, address) {
  const mcp = launch(MCP, { LEXCRAFT_MCP_TOKEN_FILE: tokenFile, LEXCRAFT_MCP_ADDRESS: address });
  const asked = [];
  const state = { answer: 'accept' };
  let id = 0;
  const parse = (text) => { try { return JSON.parse(text); } catch { return null; } };
  const seen = new Set();
  mcp.child.stdout.on('data', () => {
    void mcp.line((text) => {
      const message = parse(text);
      return message?.method === 'elicitation/create' && !seen.has(message.id) ? message : null;
    }, 1000).then((message) => {
      if (seen.has(message.id)) return;
      seen.add(message.id);
      asked.push(message.params.message);
      const result = state.answer === 'accept' ? { action: 'accept', content: { conferma: true } } : { action: 'decline' };
      mcp.send(JSON.stringify({ jsonrpc: '2.0', id: message.id, result }));
    }).catch(() => undefined);
  });
  const request = async (method, params) => {
    const mine = `c${(id += 1)}`;
    mcp.send(JSON.stringify({ jsonrpc: '2.0', id: mine, method, params }));
    const message = await mcp.line((text) => { const m = parse(text); return m?.id === mine && !m.method ? m : null; });
    if (message.error) throw new Error(JSON.stringify(message.error));
    return message.result;
  };
  await request('initialize', { protocolVersion: '2025-06-18', capabilities: { elicitation: {} }, clientInfo: { name: 'mcp-flow', version: '1' } });
  mcp.send(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }));
  const tool = async (name, args = {}) => {
    const result = await request('tools/call', { name, arguments: args });
    const text = result.content.map((block) => block.text);
    return { error: result.isError === true, text, json: parse(text[0]) };
  };
  return { mcp, asked, state, request, tool };
}

/** The scrapers' process, as far as the server sees it (src-tauri/src/scrapers.rs, `local_app.py`): its secret, two routes. */
async function fakeScrapers() {
  const secret = randomBytes(32).toString('base64url');
  const seen = [];
  const server = http.createServer((req, res) => {
    let body = '';
    req.on('data', (chunk) => { body += chunk; });
    req.on('end', () => {
      seen.push({ url: req.url, secret: req.headers['x-lexcraft-secret'] === secret, authorization: req.headers.authorization, body });
      if (req.headers['x-lexcraft-secret'] !== secret) return void res.writeHead(401).end();
      const send = (value) => res.writeHead(200, { 'content-type': 'application/json' }).end(JSON.stringify(value));
      if (req.url === '/parse_query') return send({ recognized: true, parsed: { act_type: 'codice civile', article: '2043' }, urn: 'urn:nir:stato:regio.decreto:1942-03-16;262~art2043' });
      if (req.url === '/fetch_article_text') return send([{ article_text: 'Qualunque fatto doloso o colposo, che cagiona ad altri un danno ingiusto…', norma_data: { urn: 'urn:nir:stato:regio.decreto:1942-03-16;262~art2043' }, url: 'https://www.normattiva.it/' }]);
      res.writeHead(404, { 'content-type': 'application/json' }).end('{"error":"not here"}');
    });
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  return { secret, seen, port: server.address().port, close: () => server.close() };
}

async function flow() {
  // The shell starts the server, and the window gets its session.
  const secret = randomBytes(32).toString('base64url');
  const server = launch(SERVER, { LEXCRAFT_DATA_DIR: dataDir, LEXCRAFT_WEB_DIR: webDir, LEXCRAFT_PORT: String(20000 + Math.floor(Math.random() * 30000)) });
  server.send(`key=${randomBytes(32).toString('hex')} launch=${secret}`);
  const port = Number((await server.line((text) => /^LEXCRAFT_READY port=(\d+) /.exec(text), 60_000))[1]);
  // The shell's scrapers (here a stand-in) and the lawyer's choice: the sources read on the computer.
  const scrapers = await fakeScrapers();
  server.send(`scrapers port=${scrapers.port} secret=${scrapers.secret}`);
  server.send('sources-mode=local');
  const session = await call(port, 'POST', '/__lexcraft/session', { authorization: `Bearer ${secret}` });
  const web = { cookie: session.json.cookies.map((c) => `${c.name}=${c.value}`).join('; '), 'x-visualex-client': 'web', origin: `http://127.0.0.1:${port}`, 'sec-fetch-site': 'same-origin' };
  const practice = (await call(port, 'POST', '/api/work/practices', web, { notes: 'Prova' })).json;
  check('a practice is written from the page', /^P-\d{3}$/.test(practice?.code ?? ''), practice);

  // The lawyer asks in the page; the shell asks him, makes the token, keeps it in a file and gives the server its hash.
  const connect = async (access) => {
    const asked = await call(port, 'POST', '/api/local/mcp/connect', web, { client: 'other', access });
    check(`the page asks to connect an application (${access})`, asked.status === 202, asked);
    const request = (await server.line((text) => new RegExp(`^LEXCRAFT_MCP_CONNECT request=(\\S+) client=other access=${access}$`).exec(text)))[1];
    const token = randomBytes(32).toString('base64url');
    const file = path.join(base, `token-${access}`);
    writeFileSync(file, token, { mode: 0o600 });
    server.send(`mcp-grant=${request} client=other access=${access} hash=${createHash('sha256').update(token).digest('hex')}`);
    const granted = await server.line((text) => new RegExp(`^LEXCRAFT_MCP_GRANTED request=${request} connection=(\\S+) address=(\\S+)$`).exec(text));
    return { file, connection: granted[1], address: Buffer.from(granted[2], 'base64url').toString('utf8') };
  };
  const full = await connect('full');

  // The AI application reads, writes, and asks before it deletes.
  const ai = await aiApplication(full.file, full.address);
  const tools = (await ai.request('tools/list', {})).tools.map((t) => t.name);
  check('the AI application lists the tools', tools.includes('work_leggi_pratica') && tools.includes('work_cestina'), tools);
  const read = await ai.tool('work_leggi_pratica', { pratica: practice.code });
  check('it reads the practice', !read.error && JSON.stringify(read.json).includes(practice.code), read);
  const changed = await ai.tool('work_modifica_pratica', { pratica: practice.code, versione: practice.version, dati: { notes: 'Dall’AI' } });
  check('it changes it', !changed.error && changed.json?.notes === 'Dall’AI', changed);

  // The sources and the study dossiers, without the web (T214, T216): only with an MCP that has them.
  if (tools.includes('lexcraft_leggi_norma')) {
    const norm = await ai.tool('lexcraft_leggi_norma', { riferimento: 'art. 2043 c.c.' });
    check('it reads a norm on the computer', !norm.error && norm.text.join('\n').includes('Qualunque fatto doloso o colposo'), norm);
    const asked = scrapers.seen.map((s) => s.url);
    check('through the scrapers, with their secret and never the profile\'s token', asked.includes('/parse_query') && asked.includes('/fetch_article_text')
      && scrapers.seen.every((s) => s.secret && s.authorization === undefined), scrapers.seen.map(({ url, secret: ok, authorization }) => ({ url, ok, authorization })));
  } else {
    console.log('skip - the bundled MCP has no source tools yet: its pin is older than T214');
  }
  if (tools.includes('lexcraft_crea_dossier')) {
    const made = await ai.tool('lexcraft_crea_dossier', { nome: '[PROVA] Responsabilità extracontrattuale', note: [{ testo: 'Una nota di prova.' }] });
    check('it makes a study dossier', !made.error, made);
    const listed = await ai.tool('lexcraft_elenca_dossier');
    check('and finds it among the study dossiers', !listed.error && listed.text.join('\n').includes('[PROVA] Responsabilità extracontrattuale'), listed);
    const practices = listed.text.join('\n').includes(practice.code);
    check('where no practice ever shows', !practices, listed);
  } else {
    console.log('skip - the bundled MCP has no study dossiers yet: its pin is older than T216');
  }

  // The lawyer's calculators (lexcraft-core's spec 2026-12-21-app-calculators-design): the real mcp-legal-it, on the app's
  // Python; only with an MCP and a server that have them.
  if (tools.includes('lexcraft_usa_calcolatore')) {
    const found = await ai.tool('lexcraft_cerca_calcolatore', { cerca: 'interessi legali' });
    check('it finds a calculator with its arguments', found.json?.adatti?.[0]?.nome === 'interessi_legali' && 'capitale' in (found.json.adatti[0].argomenti?.properties ?? {}), found);
    const sum = { nome: 'interessi_legali', argomenti: { capitale: 10000, data_inizio: '2023-01-01', data_fine: '2026-06-30' } };
    const done = await ai.tool('lexcraft_usa_calcolatore', sum);
    check('it runs it: the sum, the calculator\'s name, its tables\' dates', !done.error && /«Interessi legali»/.test(done.text[0]) && /tassi legali: .*\d{2}\/\d{2}\/\d{4}/.test(done.text[0]) && JSON.parse(done.text[1]).totale_interessi === 1028.66, done);
    const guess = await ai.tool('lexcraft_usa_calcolatore', { ...sum, argomenti: { ...sum.argomenti, accetta_precisione: 'BOH' } });
    check('a grade that does not exist is refused, and none is offered', guess.error && /ripeti senza/.test(guess.text[0]), guess);
    const act = await ai.tool('lexcraft_crea_file_calcolatore', { nome: 'esporta_atto_docx', argomenti: { testo: '[PROVA] Testo.', titolo: '[PROVA] Atto' } });
    const folder = path.join(dataDir, 'calcolatori');
    const files = existsSync(folder) ? readdirSync(folder) : [];
    check('a file goes in the app\'s own folder, the user\'s alone', !act.error && files.length === 1 && (process.platform === 'win32' || (statSync(path.join(folder, files[0])).mode & 0o077) === 0), { act, files });
    // The lawyer turns everything off but one group: it holds at once.
    const page = (await call(port, 'GET', '/api/local/calculators', web)).json;
    const penalties = page.groups.find((group) => group.id === 'penale').tools.map((tool) => tool.name);
    const kept = await call(port, 'PUT', '/api/local/calculators', web, { profiles: [], groups: ['penale'], tools: penalties });
    const off = await ai.tool('lexcraft_usa_calcolatore', sum);
    check('turned off in the page, it is refused at once and says where to turn it on', kept.status === 204 && off.error && /è spento.*Impostazioni/.test(off.text[0]), { kept, off });
    const foreign = await ai.tool('lexcraft_usa_calcolatore', { nome: 'cite_law', argomenti: { reference: 'art. 1 c.c.' } });
    check('a tool of mcp-legal-it that reaches the network is not there', foreign.error && /non esiste/.test(foreign.text[0]), foreign);
  } else {
    console.log('skip - the bundled MCP or server has no calculators yet: their pins are older than G-872');
  }

  const trash = { cosa: 'pratica', codice: practice.code, versione: changed.json?.version };
  const there = async () => (await call(port, 'GET', `/api/work/practices/${practice.code}`, { cookie: web.cookie })).status === 200;
  ai.state.answer = 'decline';
  const declined = await ai.tool('work_cestina', trash);
  check('the lawyer says no: nothing goes', declined.error && ai.asked.length === 1 && (await there()), { declined, asked: ai.asked });
  check('the question names the practice by its code, never its text', ai.asked[0]?.includes(practice.code) && !ai.asked[0].includes('Dall’AI'), ai.asked);
  ai.state.answer = 'accept';
  const trashed = await ai.tool('work_cestina', trash);
  check('the lawyer says yes: it goes to the trash', !trashed.error && ai.asked.length === 2 && !(await there()), { trashed, asked: ai.asked });

  // Revoked in the page: the next call is refused, and the shell is told.
  const revoked = await call(port, 'DELETE', `/api/local/mcp/connections/${full.connection}`, web);
  await server.line((text) => text === `LEXCRAFT_MCP_REVOKED connection=${full.connection} client=other`);
  const after = await ai.tool('work_panoramica').catch((error) => ({ error: true, text: [String(error)] }));
  check('revoked, it reads nothing more', revoked.status === 204 && !JSON.stringify(after.text).includes('Studio'), { revoked, after });
  ai.mcp.child.stdin.end();

  // A connection that only reads.
  await new Promise((resolve) => setTimeout(resolve, 2100)); // one request to connect every two seconds
  const reader = await connect('read');
  const only = await aiApplication(reader.file, reader.address);
  const reads = (await only.request('tools/list', {})).tools;
  check('a read-only application sees the reads alone', reads.length > 0 && reads.every((t) => t.annotations?.readOnlyHint === true), reads.map((t) => t.name));
  check('and reads', !(await only.tool('work_elenca_pratiche')).error, null);
  if (tools.includes('lexcraft_leggi_norma')) {
    check('the sources are reads: a read-only application has them', reads.some((t) => t.name === 'lexcraft_leggi_norma'), reads.map((t) => t.name));
  }

  // The app closes: the AI application says to open it.
  server.child.stdin.end();
  check('the server stops when the shell goes', (await server.exited) === 0, null);
  const closed = await only.tool('work_elenca_pratiche');
  check('with the app closed, the tool says to open LexCraft', closed.error && /LexCraft è chiusa/.test(closed.text[0]), closed);
  only.mcp.child.stdin.end();
  scrapers.close();
}

try {
  await flow();
} catch (error) {
  check('the flow reaches its end', false, error instanceof Error ? error.message : String(error));
} finally {
  for (const child of children) child.kill('SIGKILL');
  // Windows lets go of a killed process's files a moment later.
  rmSync(base, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
}
console.log(failed ? `[mcp-flow] ${failed} check(s) failed` : '[mcp-flow] all checks passed');
process.exit(failed ? 1 : 0);
