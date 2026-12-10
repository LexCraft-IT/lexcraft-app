#!/usr/bin/env node
// The submodules are pinned at a release tag of their repository (as lexcraft-core pins its own components).
// DEVELOP_ALLOWED once let `web` sit at a commit of its `develop` until its first release with the session cookie
// (A.1 step 2); web v1.75.1 is that release. A submodule named here again may sit at a commit of its `develop`, for a
// time, with the reason written beside it.
//   node scripts/check-pins.mjs
import { execFileSync } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const git = (cwd, ...args) => execFileSync('git', args, { cwd: path.join(root, cwd), encoding: 'utf8' }).trim();
// T145, while this branch is a draft: no release carries the AI applications' channel yet (core, lexcraft-mcp) nor the
// web that goes with that core. Emptied before the merge, with the three submodules at their tags.
const DEVELOP_ALLOWED = new Set(['core', 'mcp', 'web']);
let failed = false;

for (const sub of ['core', 'mcp', 'web']) {
  const head = git(sub, 'rev-parse', 'HEAD');
  const tags = git(sub, 'ls-remote', '--tags', 'origin')
    .split('\n')
    .filter((line) => line.startsWith(head) && /refs\/tags\/v\d+\.\d+\.\d+(\^\{\})?$/.test(line))
    .map((line) => line.split('refs/tags/')[1].replace('^{}', ''));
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
process.exit(failed ? 1 : 0);
