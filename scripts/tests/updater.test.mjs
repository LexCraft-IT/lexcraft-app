// The updater's invariants that live in configuration and in the manifest (G-673, docs/plans/updater.md).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { RELEASES, assetNames, manifest } from '../updater-manifest.mjs';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const conf = JSON.parse(readFileSync(path.join(root, 'src-tauri/tauri.conf.json'), 'utf8'));
const updater = conf.plugins.updater;

test('updates come from this repository\'s latest release only, over https', () => {
  assert.deepEqual(updater.endpoints, ['https://github.com/LexCraft-IT/lexcraft-app/releases/latest/download/latest.json']);
});

test('the signature must name the version it was made for, and no downgrade or insecure setting is on', () => {
  assert.equal(updater.requireSignedVersion, true);
  for (const key of ['allowDowngrades', 'dangerousInsecureTransportProtocol', 'dangerousAcceptInvalidCerts', 'dangerousAcceptInvalidHostnames']) {
    assert.ok(!updater[key], key);
  }
});

test('Windows installs passively; the base config makes no update archives (only the release workflow asks for them)', () => {
  assert.equal(updater.windows.installMode, 'passive');
  assert.notEqual(conf.bundle.createUpdaterArtifacts, true);
});

test('the release workflow never runs on pull requests and holds the key only where it builds', () => {
  const workflow = readFileSync(path.join(root, '.github/workflows/release.yml'), 'utf8');
  assert.doesNotMatch(workflow, /pull_request/);
  assert.match(workflow, /^on:\n {2}push:\n {4}tags: \['v\*\.\*\.\*'\]\n/m);
  for (const line of workflow.split('\n').filter((l) => /uses:/.test(l))) {
    assert.match(line, /uses: [\w.-]+\/[\w.-]+@[0-9a-f]{40} # v/, `not pinned to a SHA: ${line.trim()}`);
  }
  const keyLines = workflow.split('\n').filter((l) => /TAURI_SIGNING_PRIVATE_KEY/.test(l));
  assert.ok(keyLines.length === 2, 'the key and its password, once each');
});

test('the manifest names each platform\'s archive on this release, from the version only', () => {
  const json = manifest({ version: '0.2.1', signatures: { 'darwin-aarch64': 'c2ln\n', 'windows-x86_64': 'c2lnMg==' }, notes: 'n', pubDate: 'd' });
  assert.equal(json.version, '0.2.1');
  assert.deepEqual(json.platforms['darwin-aarch64'], { signature: 'c2ln', url: `${RELEASES}/v0.2.1/${assetNames('0.2.1')['darwin-aarch64']}` });
  assert.equal(json.platforms['windows-x86_64'].url, `${RELEASES}/v0.2.1/LexCraft_0.2.1_x64-setup.exe`);
});

test('the manifest refuses a version that is not X.Y.Z and a missing signature', () => {
  for (const version of ['v0.2.1', '0.2', '0.2.1/../x', '0.2.1-rc.1']) {
    assert.throws(() => manifest({ version, signatures: { 'darwin-aarch64': 'a', 'windows-x86_64': 'a' } }), /not a release version/);
  }
  assert.throws(() => manifest({ version: '0.2.1', signatures: { 'darwin-aarch64': 'a' } }), /no signature for windows/);
});
