#!/usr/bin/env node
// Node's official binary for the shell's sidecar, one per target triple (docs/plans/m2-shell.md, Part 1). Each archive
// is checked against the SHA-256 pinned here, copied from https://nodejs.org/dist/v24.22.3/SHASUMS256.txt, before
// anything is extracted. Writes src-tauri/binaries/node-<triple>[.exe], the name Tauri's externalBin expects.
//   node scripts/fetch-node.mjs [<target triple>]        (default: this machine's, from rustc)
import { createHash } from 'node:crypto';
import { chmodSync, copyFileSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const VERSION = '24.22.3';
const ARCHIVES = {
  'aarch64-apple-darwin': { file: `node-v${VERSION}-darwin-arm64.tar.gz`, sha256: 'ff6e17d4874b76d272212b908cc020d6e815fba5a6c7eaaa06add725840307fd', entry: `node-v${VERSION}-darwin-arm64/bin/node` },
  'x86_64-pc-windows-msvc': { file: `node-v${VERSION}-win-x64.zip`, sha256: 'e612af99f626ab415ea225af6bce5c971feb448cb5cae250bb1c3fa50c5f7d9f', entry: `node-v${VERSION}-win-x64/node.exe` },
  // Optional platforms (lexcraft-core's spec §10.9, M8).
  'x86_64-apple-darwin': { file: `node-v${VERSION}-darwin-x64.tar.gz`, sha256: '977614af0504c81045e7fd85596dbca0e5f951b96681516dadafedcca8c447f7', entry: `node-v${VERSION}-darwin-x64/bin/node` },
  'aarch64-pc-windows-msvc': { file: `node-v${VERSION}-win-arm64.zip`, sha256: 'b3cc74a295b39d4f273271e96f58c06dd2b35757ca12abec64c7d0598b434f14', entry: `node-v${VERSION}-win-arm64/node.exe` },
};

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const triple = process.argv[2] ?? /^host: (\S+)$/m.exec(execFileSync('rustc', ['-vV'], { encoding: 'utf8' }))?.[1];
const archive = ARCHIVES[triple];
if (!archive) {
  console.error(`[fetch-node] no Node binary pinned for ${triple}`);
  process.exit(1);
}

// Three tries: a download from nodejs.org can stall midway on a CI runner. The checksum below still decides.
async function download(url) {
  for (let attempt = 1; ; attempt++) {
    try {
      const response = await fetch(url);
      if (!response.ok) throw new Error(`HTTP ${response.status}`);
      return Buffer.from(await response.arrayBuffer());
    } catch (error) {
      if (attempt === 3) throw new Error(`[fetch-node] ${url}: ${error.message}`);
      console.error(`[fetch-node] try ${attempt} failed (${error.message}); trying again`);
      await new Promise((resolve) => setTimeout(resolve, 5000 * attempt));
    }
  }
}
const bytes = await download(`https://nodejs.org/dist/v${VERSION}/${archive.file}`);
const digest = createHash('sha256').update(bytes).digest('hex');
if (digest !== archive.sha256) {
  console.error(`[fetch-node] ${archive.file}: SHA-256 ${digest}, expected ${archive.sha256}. Nothing extracted.`);
  process.exit(1);
}

const work = mkdtempSync(path.join(tmpdir(), 'lexcraft-node-'));
try {
  writeFileSync(path.join(work, archive.file), bytes);
  // bsdtar reads both .tar.gz and .zip, on macOS and on Windows 10 and later.
  execFileSync('tar', ['-xf', archive.file, archive.entry], { cwd: work, stdio: 'inherit' });
  const target = path.join(root, 'src-tauri/binaries', `node-${triple}${triple.includes('windows') ? '.exe' : ''}`);
  mkdirSync(path.dirname(target), { recursive: true });
  copyFileSync(path.join(work, archive.entry), target);
  chmodSync(target, 0o755);
  console.log(`[fetch-node] Node ${VERSION} for ${triple}, SHA-256 checked: ${path.relative(root, target)}`);
} finally {
  rmSync(work, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
}
