// The shell's security invariants that live in configuration (docs/plans/m2-shell.md, Part 2): the page lexcraft-core's
// local server serves at http://127.0.0.1 gets no capability, and the window never loads a remote address by itself.
// A new permission fails here until this list grants it, in a pull request that CODEOWNERS sends for review.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const read = (file) => JSON.parse(readFileSync(path.join(root, file), 'utf8'));
const ALLOWED_PERMISSIONS = ['core:default'];

const capabilities = readdirSync(path.join(root, 'src-tauri/capabilities'))
  .filter((name) => name.endsWith('.json'))
  .map((name) => ({ name, ...read(`src-tauri/capabilities/${name}`) }));

test('no capability is given to a remote address, the local server included', () => {
  assert.ok(capabilities.length > 0);
  for (const capability of capabilities) {
    assert.equal(capability.remote, undefined, `${capability.name} grants to remote URLs`);
  }
});

test('capabilities name only the main window and only the allowed permissions', () => {
  for (const capability of capabilities) {
    assert.deepEqual(capability.windows, ['main'], capability.name);
    for (const permission of capability.permissions) {
      const id = typeof permission === 'string' ? permission : permission.identifier;
      assert.ok(ALLOWED_PERMISSIONS.includes(id), `${capability.name}: ${id} is not allowed here`);
    }
  }
});

test('the app is LexCraft, it.lexcraft.app (G-654), without global Tauri and with a CSP', () => {
  const config = read('src-tauri/tauri.conf.json');
  assert.equal(config.productName, 'LexCraft');
  assert.equal(config.identifier, 'it.lexcraft.app');
  assert.equal(config.app.withGlobalTauri, false);
  assert.match(config.app.security.csp, /default-src 'self'/);
  assert.equal(config.build.devUrl, undefined);
  for (const window of config.app.windows) {
    assert.ok(window.url === undefined || !/^[a-z]+:/i.test(window.url), `window ${window.label} loads ${window.url}`);
  }
});
