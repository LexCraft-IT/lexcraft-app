#!/usr/bin/env node
// The submodules are pinned at a release tag of their repository (as lexcraft-core pins its own components).
// DEVELOP_ALLOWED once let `web` sit at a commit of its `develop` until its first release with the session cookie
// (A.1 step 2); web v1.75.1 is that release, so the set is empty and the submodules must be at a tag. A submodule
// named here again may sit at a commit of its `develop`, for a time, with the reason written beside it.
//   node scripts/check-pins.mjs
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const git = (cwd, ...args) => execFileSync('git', args, { cwd: path.join(root, cwd), encoding: 'utf8' }).trim();
const DEVELOP_ALLOWED = new Set();
let failed = false;

for (const sub of ['core', 'mcp', 'web', 'legal-it']) {
  const head = git(sub, 'rev-parse', 'HEAD');
  const tags = git(sub, 'ls-remote', '--tags', 'origin')
    .split('\n')
    .filter((line) => line.startsWith(head) && /refs\/tags\/v\d+\.\d+\.\d+(\^\{\})?$/.test(line))
    .map((line) => line.split('refs/tags/')[1].replace('^{}', ''));
  // mcp-legal-it from 3.0.2 on: LEGAL_TOOLS and MCP_OUTPUT_DIR, which the calculators rest on, came with 3.0.0; that one and
  // 3.0.1 called offences time-barred too early, spared a data breach its communication on a word («non cifrati») and
  // gave a dismissal's challenge as lost where the law is open. A beta is no release tag here (the pattern above).
  if (sub === 'legal-it' && tags.length > 0 && /^v(?:[0-2]\.|3\.0\.[01]$)/.test(tags[0])) {
    console.error(`NOT OK ${sub} at ${tags[0]}: 3.0.2 or later`);
    failed = true;
    continue;
  }
  if (tags.length > 0) {
    console.log(`ok ${sub} at ${tags[0]}`);
    continue;
  }
  if (DEVELOP_ALLOWED.has(sub)) {
    git(sub, 'fetch', '--quiet', '--depth=500', 'origin', 'develop');
    try {
      git(sub, 'merge-base', '--is-ancestor', head, 'FETCH_HEAD');
      console.log(`ok ${sub} at ${head.slice(0, 12)}, a commit of its develop (until its release)`);
      continue;
    } catch { /* not an ancestor */ }
  }
  console.error(`NOT OK ${sub} at ${head.slice(0, 12)}: not a release tag${DEVELOP_ALLOWED.has(sub) ? ' nor a commit of develop' : ''}`);
  failed = true;
}

// A source suspended in the package (`SUSPENDED_SOURCES`, src-tauri/src/scrapers.rs) stays silent only if the pinned core
// can suspend it (`SUSPENDABLE_SOURCES`): an older core would go on asking the source, a name it does not know stops the reader.
const suspended = readFileSync(path.join(root, 'src-tauri/src/scrapers.rs'), 'utf8')
  .match(/^const SUSPENDED_SOURCES: &str = "([^"]*)";$/m);
if (!suspended) {
  console.error('NOT OK SUSPENDED_SOURCES: not found in src-tauri/src/scrapers.rs');
  failed = true;
}
for (const name of (suspended?.[1] ?? '').split(',').map((part) => part.trim()).filter(Boolean)) {
  let known = '';
  try {
    known = git('core', 'grep', '-h', '^SUSPENDABLE_SOURCES = ', 'HEAD', '--', 'services/visualex/visualex_api/tools/config.py');
  } catch { /* git grep: nothing found, a core without the switch */ }
  const ok = known.includes(`"${name}"`);
  console[ok ? 'log' : 'error'](`${ok ? 'ok' : 'NOT OK'} ${name} suspended${ok ? '' : ': the pinned core cannot suspend it'}`);
  failed ||= !ok;
}
process.exit(failed ? 1 : 0);
