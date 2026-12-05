#!/usr/bin/env node
// The release workflow's check of each update archive (G-673, docs/plans/updater.md §2): its minisign signature
// against the public key in tauri.conf.json, and the version the signature was made for against the release's. The
// same checks as tauri-plugin-updater (minisign-verify), with Node's own Ed25519 and BLAKE2b: the CLI only warns when
// the private key does not match the public one; this fails. No dependency.
//   node scripts/verify-update.mjs <tauri.conf.json> <version> <archive>…   (each signature in `<archive>.sig`)
import { createHash, createPublicKey, verify } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

const fromB64 = (text) => Buffer.from(text.trim(), 'base64');
/** The lines of a base64-wrapped minisign file, as tauri stores keys and signatures. */
const linesOf = (b64) => fromB64(b64).toString('utf8').split('\n').map((line) => line.replace(/\r$/, ''));

export function publicKey(pubkeyB64) {
  const raw = fromB64(linesOf(pubkeyB64)[1] ?? '');
  if (raw.length !== 42 || raw.subarray(0, 2).toString() !== 'Ed') throw new Error('not a minisign public key');
  const key = createPublicKey({ key: { kty: 'OKP', crv: 'Ed25519', x: raw.subarray(10).toString('base64url') }, format: 'jwk' });
  return { keynum: raw.subarray(2, 10), key };
}

/** Throws unless `data` carries a valid signature by `pub`, made for `version`. */
export function check(pub, data, signatureB64, version) {
  const lines = linesOf(signatureB64);
  const raw = fromB64(lines[1] ?? '');
  const trusted = lines[2] ?? '';
  const global = fromB64(lines[3] ?? '');
  if (raw.length !== 74 || !trusted.startsWith('trusted comment: ') || global.length !== 64) throw new Error('not a minisign signature');
  const algorithm = raw.subarray(0, 2).toString();
  if (!raw.subarray(2, 10).equals(pub.keynum)) throw new Error('signed with another key');
  const signature = raw.subarray(10);
  const message = algorithm === 'ED' ? createHash('blake2b512').update(data).digest() : algorithm === 'Ed' ? data : null;
  if (!message) throw new Error(`unknown algorithm ${algorithm}`);
  if (!verify(null, message, pub.key, signature)) throw new Error('the signature does not verify');
  const comment = trusted.slice('trusted comment: '.length);
  if (!verify(null, Buffer.concat([signature, Buffer.from(comment)]), pub.key, global)) throw new Error('the trusted comment does not verify');
  const signed = comment.split('\t').find((field) => field.startsWith('version:'))?.slice('version:'.length);
  if (!signed) throw new Error('the signature names no version');
  if (signed !== version) throw new Error(`signed for ${signed}, released as ${version}`);
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const [conf, version, ...archives] = process.argv.slice(2);
  if (!archives.length) {
    console.error('usage: verify-update.mjs <tauri.conf.json> <version> <archive>…');
    process.exit(2);
  }
  const pubkey = JSON.parse(readFileSync(conf, 'utf8')).plugins?.updater?.pubkey;
  if (!pubkey) {
    console.error('NOT OK: tauri.conf.json has no updater public key');
    process.exit(1);
  }
  const pub = publicKey(pubkey);
  let failed = false;
  for (const archive of archives) {
    try {
      check(pub, readFileSync(archive), readFileSync(`${archive}.sig`, 'utf8'), version);
      console.log(`ok ${archive}`);
    } catch (error) {
      console.error(`NOT OK ${archive}: ${error.message}`);
      failed = true;
    }
  }
  process.exit(failed ? 1 : 0);
}
