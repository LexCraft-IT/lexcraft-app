// The scrapers' Python (lexcraft-core's spec 2026-12-12-desktop-self-hosted-sources §2): the interpreter and every
// package pinned by SHA-256, the packages exactly the core's lock (the production image's versions, the core's rule 23),
// and the app shipping what scripts/fetch-python.mjs lays out.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { ARCHIVES, PYTHON, RELEASE } from '../fetch-python.mjs';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const normal = (name) => name.toLowerCase().replace(/[-_.]+/g, '-');
const pins = (text) => text.split(/\r?\n/).map((line) => line.replace(/#.*/, '').trim()).filter(Boolean);

test('the interpreter is pinned by SHA-256 for both platforms, at Python 3.12', () => {
  assert.deepEqual(Object.keys(ARCHIVES).sort(), ['aarch64-apple-darwin', 'x86_64-pc-windows-msvc']);
  assert.match(PYTHON, /^3\.12\.\d+$/);
  assert.match(RELEASE, /^\d{8}$/);
  for (const [triple, archive] of Object.entries(ARCHIVES)) {
    assert.match(archive.sha256, /^[0-9a-f]{64}$/, triple);
    assert.ok(archive.file.includes(`cpython-${PYTHON}+${RELEASE}-${triple}-install_only`), triple);
  }
});

// Left out of the app: Playwright and the two packages only it needs. The core imports Playwright only when a browser
// is needed (lexcraft-core #924, G-765), and the app has no browser: there `/export_pdf` answers 503
// `componente_mancante`. 133 MB less on macOS.
const LEFT_OUT = new Set(['playwright', 'greenlet', 'pyee']);

test('each platform installs exactly the core\'s lock, but for what the app leaves out, one hashed wheel per package', () => {
  const core = new Map(pins(readFileSync(path.join(root, 'core/services/visualex/requirements-lock.txt'), 'utf8'))
    .map((line) => line.split('==')).map(([name, version]) => [normal(name), version])
    .filter(([name]) => !LEFT_OUT.has(name)));
  for (const triple of Object.keys(ARCHIVES)) {
    const lines = pins(readFileSync(path.join(root, 'scripts/python', `${triple}.txt`), 'utf8'));
    const ours = new Map();
    for (const line of lines) {
      const match = /^([A-Za-z0-9_.-]+)==(\S+) --hash=sha256:([0-9a-f]{64})$/.exec(line);
      assert.ok(match, `${triple}: ${line}`);
      ours.set(normal(match[1]), match[2]);
    }
    assert.deepEqual([...ours].sort(), [...core].sort(), triple);
  }
});

test('the app ships the interpreter and the scrapers', () => {
  const conf = JSON.parse(readFileSync(path.join(root, 'src-tauri/tauri.conf.json'), 'utf8'));
  assert.equal(conf.bundle.resources['resources/python/'], 'python/');
  assert.equal(conf.bundle.resources['resources/scrapers/'], 'scrapers/');
});
