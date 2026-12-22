// mcp-legal-it's Python packages (lexcraft-core's spec 2026-12-21-app-calculators-design §5): exactly its own lock, but
// for what the scrapers' Python already has at the same version and what only its network tools import.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { ARCHIVES } from '../fetch-python.mjs';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const read = (file) => readFileSync(path.join(root, file), 'utf8').replace(/\r\n/g, '\n');
const normal = (name) => name.toLowerCase().replace(/[-_.]+/g, '-');

/** Taken from the scrapers' Python, not shipped twice. Same version in both lists, or it moves out of here. */
const SHARED = ['attrs', 'beautifulsoup4', 'cffi', 'cryptography', 'h11', 'idna', 'lxml', 'pyyaml', 'soupsieve', 'typing-extensions'];
/** cffi's own parser: it comes with the scrapers' cffi, at the version that list pins. */
const WITH_CFFI = 'pycparser';
/** Imported only inside the network tools (the PDF of a norm, the code of ethics), which the app never lists. */
const UNUSED = ['fpdf2', 'fonttools', 'pillow', 'pypdf'];
const WINDOWS_ONLY = ['pywin32', 'pywin32-ctypes'];
const LINUX_ONLY = ['jeepney', 'secretstorage'];

/** Name → { versions, hashes } of mcp-legal-it's uv.lock (cryptography has two: the Intel Mac's own). */
function lock() {
  const found = new Map();
  for (const block of read('legal-it/plugin/server/uv.lock').split('[[package]]\n').slice(1)) {
    const name = normal(/^name = "([^"]+)"/m.exec(block)[1]);
    if (name === 'mcp-legal-it') continue;
    const entry = found.get(name) ?? { versions: new Set(), hashes: new Set() };
    entry.versions.add(/^version = "([^"]+)"/m.exec(block)[1]);
    for (const [, hash] of block.matchAll(/hash = "sha256:([0-9a-f]{64})"/g)) entry.hashes.add(hash);
    found.set(name, entry);
  }
  return found;
}

function pins(file) {
  const found = new Map();
  for (const line of read(file).split('\n').map((text) => text.replace(/#.*/, '').trim()).filter(Boolean)) {
    const match = /^([A-Za-z0-9_.-]+)==(\S+) --hash=sha256:([0-9a-f]{64})$/.exec(line);
    assert.ok(match, `${file}: ${line}`);
    found.set(normal(match[1]), { version: match[2], hash: match[3] });
  }
  return found;
}

test('each platform installs exactly mcp-legal-it\'s lock, but for what is shared or unused, every hash its own', () => {
  const locked = lock();
  for (const triple of Object.keys(ARCHIVES)) {
    const ours = pins(`scripts/python/legal-it-${triple}.txt`);
    const left = new Set([...SHARED, WITH_CFFI, ...UNUSED, ...LINUX_ONLY, ...(triple.includes('windows') ? [] : WINDOWS_ONLY)]);
    assert.deepEqual([...ours.keys()].sort(), [...locked.keys()].filter((name) => !left.has(name)).sort(), triple);
    for (const [name, pin] of ours) {
      assert.ok(locked.get(name).versions.has(pin.version), `${triple}: ${name} ${pin.version}`);
      assert.ok(locked.get(name).hashes.has(pin.hash), `${triple}: ${name}'s hash is not in the lock`);
    }
  }
});

test('what is shared is in the scrapers\' Python at the version mcp-legal-it locks', () => {
  const locked = lock();
  for (const triple of Object.keys(ARCHIVES)) {
    const scrapers = pins(`scripts/python/${triple}.txt`);
    for (const name of SHARED) assert.ok(locked.get(name).versions.has(scrapers.get(name)?.version), `${triple}: ${name}, ship it with mcp-legal-it`);
    assert.ok(scrapers.has(WITH_CFFI), triple);
  }
});

test('the app ships it, with its licence texts', () => {
  assert.equal(JSON.parse(read('src-tauri/tauri.conf.json')).bundle.resources['resources/legal-it/'], 'legal-it/');
  assert.match(read('legal-it/LICENSE'), /Mozilla Public License Version 2\.0/);
  assert.match(read('scripts/fetch-python.mjs'), /'LICENSE', 'NOTICE', 'LICENSES'/);
});
