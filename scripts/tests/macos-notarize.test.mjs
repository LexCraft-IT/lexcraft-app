// scripts/macos-notarize.sh with every system tool replaced by a stand-in: no disk, no key, no Apple. What it holds:
// a busy disk is tried again and then let go by force, and nothing fails without saying why.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const script = fileURLToPath(new URL('../macos-notarize.sh', import.meta.url));
const skip = process.platform === 'win32' && 'a macOS script: tried on macOS and Linux';

// BUSY=<verb>:<n>: hdiutil refuses that verb n times, never with -force.
const tools = {
  hdiutil: `echo "$*" >> "$LOG"
if [ "$1" = info ]; then [ -n "$GONE" ] || printf '/dev/disk9\\tGUID_partition_scheme\\n'; exit 0; fi
case "$*" in *-force*) [ -z "$GONE$STUCK" ] || { echo "hdiutil: detach failed" >&2; exit 1; }; exit 0 ;; esac
if [ "$1" = "\${BUSY%%:*}" ]; then
  n=$(cat "$LOG.n" 2>/dev/null || echo 0)
  if [ "$n" -lt "\${BUSY##*:}" ]; then echo $((n + 1)) > "$LOG.n"; echo "hdiutil: $1 failed - Resource busy" >&2; exit 16; fi
fi
while [ $# -gt 0 ]; do
  case "$1" in
    -o) echo image > "$2" ;;
    -mountpoint) mkdir -p "$2"; printf '/dev/disk9\\tGUID_partition_scheme\\n/dev/disk9s1\\tApple_HFS\\t%s\\n' "$2" ;;
  esac
  shift
done`,
  xcrun: `case "$1 $2" in
  "notarytool submit") case "$3" in *.dmg) echo "\${IMAGE_ANSWER:-$ANSWER}" ;; *) echo "$ANSWER" ;; esac; exit "$SUBMIT" ;;
  "notarytool log") echo "APPLE LOG of $3" ;;
esac`,
  tar: `case "$1" in -xzf) mkdir -p "$4/LexCraft.app/Contents/MacOS" "$4/LexCraft.app/Contents/Resources" ;; esac`,
  codesign: `case "$*" in *--verify*/mnt/*) [ -z "$BROKEN" ] || { echo "a sealed resource is missing or invalid" >&2; exit 1; } ;; esac
case "$*" in *--xml*) echo com.apple.security.cs.allow-jit ;; esac`,
  ditto: ':',
  sync: ':',
  spctl: ':',
};

function run({ busy = 'none:0', answer = '{"id":"ID-1","status":"Accepted"}', submit = 0, env = {} } = {}) {
  const dir = mkdtempSync(join(tmpdir(), 'notarize-'));
  try {
    mkdirSync(join(dir, 'bin'));
    for (const [name, body] of Object.entries(tools)) writeFileSync(join(dir, 'bin', name), `#!/bin/bash\n${body}\n`, { mode: 0o755 });
    // sign-macos-resources.mjs is run by node too: the stand-in lets only the script's own `node -e` through.
    writeFileSync(join(dir, 'bin', 'node'), `#!/bin/bash\n[ "$1" = -e ] || exit 0\nexec "${process.execPath}" "$@"\n`, { mode: 0o755 });
    const log = join(dir, 'hdiutil.log');
    const done = spawnSync('bash', [script, join(dir, 'a.app.tar.gz'), join(dir, 'a.dmg'), join(dir, 'out')], {
      encoding: 'utf8',
      env: {
        PATH: `${join(dir, 'bin')}:${process.env.PATH}`, TMPDIR: dir, LOG: log, BUSY: busy, ANSWER: answer, SUBMIT: String(submit), DISK_WAIT: '0',
        APPLE_SIGNING_IDENTITY: 'none', APPLE_API_KEY: 'KEY', APPLE_API_ISSUER: 'ISSUER', APPLE_API_KEY_PATH: '/nowhere', ...env,
      },
    });
    const calls = existsSync(log) ? readFileSync(log, 'utf8').trim().split('\n') : [];
    return { code: done.status, out: done.stdout, err: done.stderr, calls, detach: calls.filter((c) => c.startsWith('detach')) };
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

test('a free disk is let go once, without force', { skip }, () => {
  const r = run();
  assert.equal(r.code, 0, r.err);
  assert.deepEqual(r.detach, Array(2).fill('detach /dev/disk9'), 'the image written, then the finished one checked');
  assert.ok(!r.calls.some((c) => c.includes('-quiet')), 'hdiutil with -quiet hides its errors');
});

test('a disk busy for a while is tried again, without force', { skip }, () => {
  const r = run({ busy: 'detach:3' });
  assert.equal(r.code, 0, r.err);
  assert.deepEqual(r.detach, Array(5).fill('detach /dev/disk9'));
  assert.match(r.err, /Resource busy/);
});

test('a disk that stays busy is let go by force, and the image is made after', { skip }, () => {
  const r = run({ busy: 'detach:99' });
  assert.equal(r.code, 0, r.err);
  const forced = r.calls.indexOf('detach /dev/disk9 -force');
  assert.equal(r.calls.slice(0, forced).filter((c) => c === 'detach /dev/disk9').length, 5);
  assert.match(r.calls[forced + 1], /^convert .*UDZO/);
});

test('a disk that went away by itself is let go; one that not even force removes stops the release', { skip }, () => {
  assert.equal(run({ busy: 'detach:99', env: { GONE: '1' } }).code, 0);
  assert.notEqual(run({ busy: 'detach:99', env: { STUCK: '1' } }).code, 0);
});

test('an incomplete app inside the finished image stops the release before Apple sees it', { skip }, () => {
  const r = run({ env: { BROKEN: '1' } });
  assert.notEqual(r.code, 0);
  assert.match(r.err, /sealed resource/);
  assert.doesNotMatch(r.out, /a\.dmg: /);
});

for (const verb of ['convert', 'resize', 'attach']) {
  test(`${verb} is tried again, and says why when it never works`, { skip }, () => {
    assert.equal(run({ busy: `${verb}:2` }).code, 0);
    const r = run({ busy: `${verb}:99` });
    assert.notEqual(r.code, 0);
    assert.match(r.err, /Resource busy/);
    assert.match(r.err, /\[notarize\] failed: /);
  });
}

test("Apple's log is printed, and a refusal stops the release", { skip }, () => {
  assert.match(run().out, /APPLE LOG of ID-1/);
  const r = run({ answer: '{"id":"ID-2","status":"Invalid"}' });
  assert.notEqual(r.code, 0);
  assert.match(r.out, /Invalid \(ID-2\)\nAPPLE LOG of ID-2/);
  assert.deepEqual(r.calls, []);
  const image = run({ env: { IMAGE_ANSWER: '{"id":"ID-3","status":"Invalid"}' } });
  assert.notEqual(image.code, 0);
  assert.match(image.out, /a\.dmg: Invalid \(ID-3\)\nAPPLE LOG of ID-3/);
});

test("notarytool's own failure is printed, whatever it answered", { skip }, () => {
  for (const answer of ['{"message":"The Internet connection appears to be offline."}', 'offline']) {
    const r = run({ answer, submit: 69 });
    assert.notEqual(r.code, 0);
    assert.match(r.err, /ended with 69 and answered: .*offline/);
  }
  assert.notEqual(run({ submit: 1 }).code, 0, 'an accepted answer with a failed exit is not trusted');
});
