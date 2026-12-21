#!/usr/bin/env node
// latest.json for the updater (G-673, docs/plans/updater.md §2): the release's version, and for each system the URL of
// its update archive on this release and the archive's signature. The URLs are built from constants and the checked
// version, never from a file name or anything else the build produced.
//   node scripts/updater-manifest.mjs <version> <mac .app.tar.gz> <windows -setup.exe> <out.json>
// Each archive's signature is read from `<archive>.sig`.
import { readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

export const RELEASES = 'https://github.com/LexCraft-IT/lexcraft-app/releases/download';
/**
 * The note in latest.json (the app's own prompt does not show it), and the release's first words (G-842: «Versione beta: fai spesso una
 * copia con Esporta tutto»). It still says how each system's build is signed: on Windows not yet.
 */
export const NOTES = 'Versione beta: fai spesso una copia con Esporta tutto. Per macOS firmata e notarizzata da Apple, per Windows non ancora firmata.';
const VERSION = /^\d{1,9}\.\d{1,9}\.\d{1,9}$/;

/** The release asset names the workflow uploads: fixed per version, so the URL never comes from the build. */
export const assetNames = (version) => ({
  'darwin-aarch64': `LexCraft_${version}_aarch64.app.tar.gz`,
  'windows-x86_64': `LexCraft_${version}_x64-setup.exe`,
});

export function manifest({ version, signatures, notes, pubDate }) {
  if (!VERSION.test(version)) throw new Error(`not a release version: ${version}`);
  const names = assetNames(version);
  const platforms = {};
  for (const [platform, name] of Object.entries(names)) {
    const signature = (signatures[platform] ?? '').trim();
    if (!/^[A-Za-z0-9+/=]+$/.test(signature)) throw new Error(`no signature for ${platform}`);
    platforms[platform] = { signature, url: `${RELEASES}/v${version}/${name}` };
  }
  return { version, notes, pub_date: pubDate, platforms };
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const [version, mac, windows, out] = process.argv.slice(2);
  if (!out) {
    console.error('usage: updater-manifest.mjs <version> <mac .app.tar.gz> <windows -setup.exe> <out.json>');
    process.exit(2);
  }
  // The files given must be the ones the URLs name, or latest.json would point at nothing.
  const names = assetNames(version);
  for (const [file, platform] of [[mac, 'darwin-aarch64'], [windows, 'windows-x86_64']]) {
    if (path.basename(file) !== names[platform]) {
      console.error(`NOT OK: ${file} is not ${names[platform]}`);
      process.exit(1);
    }
  }
  const json = manifest({
    version,
    signatures: { 'darwin-aarch64': readFileSync(`${mac}.sig`, 'utf8'), 'windows-x86_64': readFileSync(`${windows}.sig`, 'utf8') },
    notes: NOTES,
    pubDate: new Date().toISOString(),
  });
  writeFileSync(out, `${JSON.stringify(json, null, 2)}\n`);
  console.log(`latest.json for ${version}: ${Object.keys(json.platforms).join(', ')}`);
}
