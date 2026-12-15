#!/usr/bin/env node
// Signs every Mach-O file under src-tauri/resources (the scrapers' Python and its extension modules, the native
// modules of the server and of lexcraft-mcp) with the Developer ID in APPLE_SIGNING_IDENTITY, hardened runtime and a
// secure timestamp. Tauri signs only Contents/MacOS; Apple's notarization refuses an app with any executable signed
// ad hoc. Run by `tauri build` as beforeBundleCommand: without APPLE_SIGNING_IDENTITY, or off macOS, it does nothing,
// and the build stays as it was (ad hoc). An executable gets src-tauri/Entitlements.plist, as the bundled Node does.
// The release workflow's apple job runs it on an app already built: `node scripts/sign-macos-resources.mjs <folder>`.
//   node scripts/sign-macos-resources.mjs [<folder>]        (default: src-tauri/resources)
import { execFileSync } from 'node:child_process';
import { readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const identity = process.env.APPLE_SIGNING_IDENTITY;
if (process.platform !== 'darwin' || !identity || identity === '-') {
  console.log('[sign-macos-resources] no Developer ID identity: resources left as they are');
  process.exit(0);
}

const tauri = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../src-tauri');
const entitlements = path.join(tauri, 'Entitlements.plist');
const MACHO = new Set([0xfeedfacf, 0xcffaedfe, 0xcafebabe, 0xbebafeca]); // 64-bit and universal, either byte order
const MH_EXECUTE = 2;

const files = [];
const walk = (dir) => {
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const file = path.join(dir, entry.name);
    if (entry.isDirectory()) walk(file);
    else if (entry.isFile()) files.push(file);
  }
};
const root = path.resolve(process.argv[2] ?? path.join(tauri, 'resources'));
walk(root);

let signed = 0;
for (const file of files) {
  const head = readFileSync(file).subarray(0, 16);
  if (head.length < 16 || !MACHO.has(head.readUInt32BE(0))) continue;
  // A thin 64-bit header holds its file type at offset 12; a universal binary is treated as an executable if any
  // slice could be one, which only adds entitlements to a library (harmless).
  const thin = head.readUInt32BE(0) === 0xcffaedfe;
  const executable = !thin || head.readUInt32LE(12) === MH_EXECUTE;
  const args = ['--force', '--sign', identity, '--options', 'runtime', '--timestamp'];
  if (executable) args.push('--entitlements', entitlements);
  execFileSync('codesign', [...args, file], { stdio: 'inherit' });
  execFileSync('codesign', ['--verify', '--strict', file], { stdio: 'inherit' });
  signed += 1;
}
if (signed === 0) throw new Error(`no Mach-O file under ${root}: were the resources built?`);
console.log(`[sign-macos-resources] ${signed} files under ${root} signed with ${identity}`);
