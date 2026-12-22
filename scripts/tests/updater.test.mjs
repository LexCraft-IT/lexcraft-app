// The updater's invariants that live in configuration, in the release workflow and in the manifest (G-673,
// docs/plans/updater.md).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { NOTES, RELEASES, assetNames, manifest } from '../updater-manifest.mjs';
import { check, publicKey } from '../verify-update.mjs';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
// Windows checks files out with CRLF.
const read = (file) => readFileSync(path.join(root, file), 'utf8').replace(/\r\n/g, '\n');
const conf = JSON.parse(read('src-tauri/tauri.conf.json'));
const updater = conf.plugins.updater;
const workflow = read('.github/workflows/release.yml');

/** The workflow's jobs, each as its own text: from `  name:` at two spaces to the next. */
const jobs = Object.fromEntries(
  workflow.slice(workflow.indexOf('\njobs:\n') + 7).split(/\n(?=  [a-z][\w-]*:\n)/).map((block) => [block.match(/^ {2}([a-z][\w-]*):/)[1], block]),
);
const count = (text, pattern) => (text.match(pattern) ?? []).length;

test('updates come from this repository\'s latest release only, over https', () => {
  assert.deepEqual(updater.endpoints, ['https://github.com/LexCraft-IT/lexcraft-app/releases/latest/download/latest.json']);
});

test('the signature must name the version it was made for, and no downgrade or insecure setting is on', () => {
  assert.equal(updater.requireSignedVersion, true);
  for (const key of ['allowDowngrades', 'dangerousInsecureTransportProtocol', 'dangerousAcceptInvalidCerts', 'dangerousAcceptInvalidHostnames']) {
    assert.ok(!updater[key], key);
  }
});

test('Windows installs passively; the base config makes no update archives', () => {
  assert.equal(updater.windows.installMode, 'passive');
  assert.notEqual(conf.bundle.createUpdaterArtifacts, true);
});

test('the Windows installer closes the app\'s Node and Python by their whole path, and nothing else in its folder, before it copies or removes', () => {
  const file = conf.bundle.windows.nsis.installerHooks;
  assert.equal(file, 'windows/hooks.nsh');
  const hooks = read(`src-tauri/${file}`);
  for (const hook of ['NSIS_HOOK_PREINSTALL', 'NSIS_HOOK_PREUNINSTALL']) assert.match(hooks, new RegExp(`!macro ${hook}\\n  !insertmacro LEXCRAFT_CLOSE_PROCESSES\\n!macroend`));
  // Never by a program's name: another application's node.exe is not ours to close.
  assert.match(hooks, /QueryFullProcessImageNameW/);
  assert.doesNotMatch(hooks, /taskkill|KillProcess|FindProcess/i);
  // Nor everything in the folder: the uninstaller itself runs there when the installer starts it.
  assert.match(hooks, /\$\{If\} \$R1 == "\$9node\.exe"\n +\$\{OrIf\} \$R1 == "\$9node\.exe\.closing"\n +\$\{OrIf\} \$R0 == "\$9python\\"/);
  assert.match(read('.github/workflows/ci.yml'), /run: node scripts\/windows-update-flow\.mjs/);
});

test('the builds carry the online origin the guard checked against its own discovery', () => {
  assert.match(jobs.guard, /ORIGIN: https:\/\/app\.lexcraft\.it\n/);
  assert.match(jobs.guard, /\[ "\$\{issuer%\/\}" = "\$ORIGIN" \]/);
  assert.match(jobs.build, /LEXCRAFT_ONLINE_ORIGIN: \$\{\{ needs\.guard\.outputs\.origin \}\}/);
  assert.doesNotMatch(workflow, /vars\.LEXCRAFT_ONLINE_ORIGIN/);
});

test('the release workflow runs on a version tag and nothing else', () => {
  assert.match(workflow, /\non:\n {2}push:\n {4}tags: \['v\*\.\*\.\*'\]\n\npermissions:\n {2}contents: read\n/);
  for (const trigger of ['pull_request', 'workflow_dispatch', 'workflow_run', 'schedule', 'branches:']) {
    assert.ok(!workflow.includes(trigger), trigger);
  }
});

test('every action is pinned to a full SHA', () => {
  const uses = workflow.split('\n').filter((line) => /^\s*-?\s*uses:/.test(line));
  assert.ok(uses.length > 0);
  for (const line of uses) assert.match(line, /uses: [\w.-]+\/[\w.-]+@[0-9a-f]{40} # v/, line.trim());
  assert.ok(!/cache:/.test(workflow), 'no cache is restored');
});

test('the key reaches one step of the sign job alone, which builds nothing, and only publish may write', () => {
  assert.deepEqual(Object.keys(jobs), ['guard', 'web', 'build', 'apple', 'sign', 'publish']);
  assert.equal(count(workflow, /secrets\.TAURI_/g), 2);
  assert.equal(count(jobs.sign, /secrets\.TAURI_SIGNING_PRIVATE_KEY(_PASSWORD)? \}\}/g), 2);
  assert.ok(!/secrets: inherit|toJSON\(secrets/.test(workflow));
  assert.equal(count(workflow, /environment:/g), 2);
  assert.match(jobs.sign, /\n {4}environment: updater\n/);
  assert.match(jobs.sign, /npm ci --ignore-scripts/);
  assert.ok(!/tauri build|cargo |build-resources/.test(jobs.sign), 'the sign job builds nothing');
  assert.equal(count(workflow, /contents: write/g), 1);
  assert.match(jobs.publish, /\n {4}permissions:\n {6}contents: write\n/);
});

test('the Apple secrets reach the apple job alone, which builds nothing and installs no package', () => {
  // Five secrets in the workflow: the updater's two, the Apple job's three.
  assert.equal(count(workflow, /secrets\./g), 5);
  assert.equal(count(workflow, /secrets\.APPLE_/g), 3);
  assert.equal(count(jobs.apple, /secrets\.APPLE_(CERTIFICATE|CERTIFICATE_PASSWORD|API_KEY_P8) \}\}/g), 3);
  assert.match(jobs.apple, /\n {4}environment: apple\n/);
  assert.ok(!/tauri build|cargo |build-resources|npm (ci|install)/.test(jobs.apple), 'the apple job builds nothing');
  assert.match(jobs.apple, /scripts\/macos-notarize\.sh/);
  assert.match(jobs.apple, /if: always\(\)\n[^\n]*\n[^\n]*\n[^\n]*delete-keychain/);
});

test('the macOS files reach the release only signed and notarized', () => {
  // The build's macOS artifact is not one of the two names the sign and publish jobs read; the apple job publishes
  // release-macOS, and the sign job waits for it. They read by name, never by a pattern; no other artifact of the run
  // (the build job ran npm ci with install scripts) can stand in for a signed file.
  assert.match(jobs.build, /name: \$\{\{ runner\.os == 'macOS' && 'unsigned-macOS' \|\| 'release-Windows' \}\}/);
  assert.match(jobs.apple, /name: unsigned-macOS\n/);
  assert.match(jobs.apple, /name: release-macOS\n/);
  assert.match(jobs.sign, /needs: \[guard, build, apple\]/);
  for (const job of [jobs.sign, jobs.publish]) {
    assert.doesNotMatch(job, /pattern:/);
    assert.doesNotMatch(job, /merge-multiple/);
    assert.match(job, /name: release-macOS\n\s+path: artifacts\/macos\n/);
    assert.match(job, /name: release-Windows\n\s+path: artifacts\/windows\n/);
    // Only the three expected files reach dist: a Windows file cannot replace a macOS one, nor join the release.
    assert.match(job, /cp "artifacts\/macos\/LexCraft_\$\{VERSION\}_aarch64\.app\.tar\.gz" "artifacts\/macos\/LexCraft_\$\{VERSION\}_aarch64\.dmg" dist\/\n/);
    assert.match(job, /cp "artifacts\/windows\/LexCraft_\$\{VERSION\}_x64-setup\.exe" dist\/\n/);
  }
});

test('the apple job forgets the secrets once imported, and writes the certificate only for its owner', () => {
  assert.match(jobs.apple, /\(umask 077 && printf '%s' "\$APPLE_CERTIFICATE" \| base64 --decode > "\$RUNNER_TEMP\/certificate\.p12"\)/);
  assert.match(jobs.apple, /unset APPLE_CERTIFICATE APPLE_CERTIFICATE_PASSWORD APPLE_API_KEY_P8\n/);
});

test('the manifest names each platform\'s archive on this release, from the version only', () => {
  const json = manifest({ version: '0.2.1', signatures: { 'darwin-aarch64': 'c2ln\n', 'windows-x86_64': 'c2lnMg==' }, notes: 'n', pubDate: 'd' });
  assert.equal(json.version, '0.2.1');
  assert.deepEqual(json.platforms['darwin-aarch64'], { signature: 'c2ln', url: `${RELEASES}/v0.2.1/${assetNames('0.2.1')['darwin-aarch64']}` });
  assert.equal(json.platforms['windows-x86_64'].url, `${RELEASES}/v0.2.1/LexCraft_0.2.1_x64-setup.exe`);
  // The workflow writes the files under the same names.
  assert.ok(workflow.includes('dist/LexCraft_${VERSION}_aarch64.app.tar.gz') && workflow.includes('LexCraft_${VERSION}_x64-setup.exe'));
});

test('the release carries the installers under the fixed names the download links use', () => {
  // lexcraft.it and app.lexcraft.it link to releases/latest/download/<name>: renaming these breaks both pages.
  assert.match(jobs.publish, /cp "dist\/LexCraft_\$\{VERSION\}_aarch64\.dmg" dist\/LexCraft_aarch64\.dmg\n/);
  assert.match(jobs.publish, /cp "dist\/LexCraft_\$\{VERSION\}_x64-setup\.exe" dist\/LexCraft_x64-setup\.exe\n/);
});

test('the manifest refuses a version that is not X.Y.Z and a missing signature', () => {
  for (const version of ['v0.2.1', '0.2', '0.2.1/../x', '0.2.1-rc.1']) {
    assert.throws(() => manifest({ version, signatures: { 'darwin-aarch64': 'a', 'windows-x86_64': 'a' } }), /not a release version/);
  }
  assert.throws(() => manifest({ version: '0.2.1', signatures: { 'darwin-aarch64': 'a' } }), /no signature for windows/);
});

test('the verifier accepts a signature for its version and refuses another version, a changed file, another key', () => {
  const dir = path.join(root, 'scripts/tests/fixtures/updater');
  const pub = publicKey(readFileSync(path.join(dir, 'test-key.pub'), 'utf8'));
  const data = readFileSync(path.join(dir, 'archive.bin'));
  const sig = readFileSync(path.join(dir, 'archive.bin.sig'), 'utf8');
  check(pub, data, sig, '0.2.1');
  assert.throws(() => check(pub, data, sig, '0.2.2'), /signed for 0\.2\.1, released as 0\.2\.2/);
  assert.throws(() => check(pub, Buffer.concat([data, Buffer.from('x')]), sig, '0.2.1'), /does not verify/);
  const other = { ...pub, keynum: Buffer.alloc(8) };
  assert.throws(() => check(other, data, sig, '0.2.1'), /another key/);
});

test('the update\'s note and the release\'s say beta, and how each system is signed (G-842)', () => {
  assert.equal(NOTES, 'Versione beta: fai spesso una copia con Esporta tutto. Per macOS firmata e notarizzata da Apple, per Windows non ancora firmata.');
  const release = jobs.publish.match(/--notes "([^"]*)"/)[1];
  assert.ok(release.startsWith(`${NOTES} `), release);
  for (const note of [NOTES, release]) assert.doesNotMatch(note, /Build interna|dati di prova/i);
});
