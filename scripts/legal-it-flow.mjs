#!/usr/bin/env node
// The calculators (lexcraft-core's spec 2026-12-21-app-calculators-design §7) as the app ships them: mcp-legal-it from
// src-tauri/resources/legal-it on the app's Python, over stdio, with any connection off this computer refused.
// One calculation for each of the page's fifteen groups against scripts/fixtures/legal-it-golden.json, which the whole
// mcp-legal-it of the pinned tag answered on its own (`--record`, below); then the four that write a file.
//   node scripts/legal-it-flow.mjs [<resources folder>]
//   node scripts/legal-it-flow.mjs --record <python> <run_server.py>      (after the pin moves: a full install)
import { spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const GOLDEN = path.join(here, 'fixtures/legal-it-golden.json');
const recording = process.argv[2] === '--record';
const resources = path.resolve((!recording && process.argv[2]) || path.join(here, '../src-tauri/resources'));
const python = recording ? process.argv[3] : path.join(resources, process.platform === 'win32' ? 'python/python.exe' : 'python/bin/python3');
const main = recording ? process.argv[4] : path.join(resources, 'legal-it/main.py');

/** Runs main.py with every connection but to this computer refused (Python's own loop connects to itself on Windows). */
const OFFLINE = `import runpy, sys
def hook(event, args):
    if event == "socket.getaddrinfo" or (event == "socket.connect" and args[1][0] not in ("127.0.0.1", "::1")):
        sys.stderr.write("NETWORK " + event + "\\n")
        raise OSError("no network here")
sys.addaudithook(hook)
runpy.run_path(sys.argv[1], run_name="__main__")`;

/** The day the golden was recorded: a table past its last one makes mcp-legal-it refuse, whatever the packaging. */
const TODAY = '2026-12-22';
const P = '[PROVA]';
const CALLS = {
  interessi: ['interessi_legali', { capitale: 10000, data_inizio: '2023-01-01', data_fine: '2026-06-30' }],
  termini: ['scadenze_impugnazioni', { data_pubblicazione: '2026-06-15', tipo_impugnazione: 'cassazione' }],
  avvocati: ['parcella_avvocato_civile', { valore_causa: 30000 }],
  professionisti: ['compenso_mediatore_familiare', { n_incontri: 4 }],
  giudiziari: ['contributo_unificato', { valore_causa: 30000 }],
  danni: ['danno_biologico_micro', { percentuale_invalidita: 5, eta_vittima: 40 }],
  successioni: ['calcolo_eredita', { massa_ereditaria: 300000, eredi: { coniuge: true, figli: 2 } }],
  fisco: ['regime_forfettario', { ricavi: 40000 }],
  lavoro: ['indennita_licenziamento', { anni_servizio: 5, retribuzione_mensile: 2000 }],
  penale: ['aumenti_riduzioni_pena', { pena_base_mesi: 24, recidiva: true }],
  societa: ['quorum_assembleari', { tipo_societa: 'srl', tipo_delibera: 'ordinaria', capitale_totale: 100000 }],
  privacy: ['calcolo_sanzione_gdpr', { tipo_violazione: 'art83_4' }],
  investimenti: ['rendimento_bot', { valore_nominale: 10000, prezzo_acquisto: 9800, giorni_scadenza: 180 }],
  utilita: ['conta_giorni', { data_inizio: '2026-01-01', data_fine: '2026-12-22' }],
  modelli: ['genera_modello_atto', { tipo_atto: 'precetto' }],
};
const lawyer = { nome: `${P} Caia`, cf: 'XXXXXX00X00X000X', foro: 'Milano' };
const FILES = {
  esporta_atto_docx: { testo: `# ${P} Atto\n\nTesto **di prova**.`, titolo: `${P} Atto` },
  genera_procura_liti_docx: { mandante_denominazione: `${P} Alfa S.r.l.`, mandante_sede: 'via Prova 1, Milano', mandante_cf_piva: '00000000000', firmatario_nome: `${P} Tizio`, firmatario_cf: 'XXXXXX00X00X000X', controparte: `${P} Beta S.r.l.`, difensori: [lawyer], domicilio_studio: 'via Prova 2', pec: 'prova@example.test' },
  genera_quotazione_docx: { tipo: 'monitorio', valore_causa: 10000, debitore: `${P} Beta`, cliente_denominazione: `${P} Alfa`, cliente_indirizzo: 'via Prova 1; Milano', difensori: [`Avv. ${P}`] },
  genera_report_fornitori: { cliente: `${P} Alfa`, fornitori: [{ denominazione_mastrino: `${P} Gamma`, qualificazione: 'titolare_autonomo', motivazione: 'prova', confidenza: 'alto', classe_attivita: 'banca' }] },
};

const base = mkdtempSync(path.join(tmpdir(), 'lxc-'));
const out = path.join(base, 'calcolatori');
mkdirSync(out, { mode: 0o700 });
let failed = 0;
const check = (name, ok, detail = '') => {
  if (!ok) failed += 1;
  console.log(`${ok ? 'ok' : 'NOT OK'} - ${name}${ok ? '' : `: ${detail}`}`);
};

const names = [...Object.values(CALLS).map(([name]) => name), ...Object.keys(FILES)];
const started = Date.now();
const child = spawn(python, recording ? ['-I', '-B', '-X', 'utf8', main] : ['-I', '-B', '-X', 'utf8', '-c', OFFLINE, main], {
  cwd: base,
  // As lexcraft-mcp's local entry starts it: nothing of the caller's environment but what Windows needs.
  env: { PATH: process.env.PATH, SystemRoot: process.env.SystemRoot, TEMP: base, TMP: base, HOME: base, USERPROFILE: base, LEGAL_CACHE: 'off', MCP_OUTPUT_DIR: out, LEGAL_TOOLS: names.join(','), LEGAL_TODAY: TODAY },
  stdio: ['pipe', 'pipe', 'pipe'],
});
let stderr = '';
child.stderr.on('data', (chunk) => { stderr += chunk; });
const gone = new Promise((resolve) => child.once('exit', resolve));
const waiting = new Map();
let rest = '';
child.stdout.setEncoding('utf8');
child.stdout.on('data', (chunk) => {
  const lines = (rest + chunk).split('\n');
  rest = lines.pop();
  for (const line of lines) {
    const message = JSON.parse(line);
    waiting.get(message.id)?.(message);
  }
});
let id = 0;
const request = (method, params) => new Promise((resolve, reject) => {
  const mine = (id += 1);
  const timer = setTimeout(() => reject(new Error(`${method}: no answer in 60 s; ${stderr.slice(-1500)}`)), 60_000);
  void gone.then(() => reject(new Error(`gone; ${stderr.slice(-1500)}`)));
  waiting.set(mine, (message) => { clearTimeout(timer); if (message.error) reject(new Error(JSON.stringify(message.error))); else resolve(message.result); });
  child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id: mine, method, params })}\n`);
});
/** The answer without the tables' footer, whose words change on the day a table runs out. */
const result = (answer) => {
  const value = answer.structuredContent ?? answer.content.map((block) => block.text).join('\n');
  if (value && typeof value === 'object') delete value.dati_applicati;
  return typeof value === 'string' ? value.split('\n\n> **Dati applicati**')[0] : value;
};

try {
  await request('initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'legal-it-flow', version: '1' } });
  child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' })}\n`);
  console.log(`started in ${Date.now() - started} ms`);
  const { tools } = await request('tools/list', {});
  check('only the calculators named are listed', JSON.stringify(tools.map((tool) => tool.name).sort()) === JSON.stringify([...names].sort()), tools.map((tool) => tool.name).join(','));
  check('none of them says it reaches the network', tools.every((tool) => tool.annotations?.openWorldHint === false));
  const golden = recording ? {} : JSON.parse(readFileSync(GOLDEN, 'utf8'));
  for (const [group, [name, args]] of Object.entries(CALLS)) {
    const answer = await request('tools/call', { name, arguments: args });
    const got = result(answer);
    if (recording) golden[name] = got;
    else check(`${group}: ${name}, as mcp-legal-it on its own`, answer.isError !== true && JSON.stringify(got) === JSON.stringify(golden[name]), JSON.stringify(got).slice(0, 400));
  }
  if (recording) {
    mkdirSync(path.dirname(GOLDEN), { recursive: true });
    writeFileSync(GOLDEN, `${JSON.stringify(golden, null, 1)}\n`);
  } else {
    for (const [name, args] of Object.entries(FILES)) {
      const before = new Set(readdirSync(out));
      const answer = await request('tools/call', { name, arguments: args });
      const files = readdirSync(out).filter((file) => !before.has(file));
      check(`${name} writes one file in the folder it was given`, files.length === 1 && statSync(path.join(out, files[0])).size > 1000, JSON.stringify(answer).slice(0, 400));
      if (process.platform !== 'win32' && files.length === 1) check(`${name}: the user's alone`, (statSync(path.join(out, files[0])).mode & 0o077) === 0);
    }
    check('nothing tried to reach the network', !stderr.includes('NETWORK '), stderr.slice(-400));
    check('nothing in the fixed /tmp folder', process.platform === 'win32' || !existsSync(path.join(base, 'mcp-legal-it')));
  }
} finally {
  child.stdin.end();
  const timer = setTimeout(() => child.kill(), 5000);
  await gone;
  clearTimeout(timer);
  rmSync(base, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
}
console.log(failed ? `${failed} failed` : 'all right');
process.exit(failed ? 1 : 0);
