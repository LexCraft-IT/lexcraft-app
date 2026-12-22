#!/usr/bin/env node
// The scrapers' Python for the shell's second process (lexcraft-core's spec 2026-12-12-desktop-self-hosted-sources §2):
// 1. a relocatable CPython 3.12 from python-build-standalone, one per target triple, checked against the SHA-256 pinned
//    here before anything is extracted, into src-tauri/resources/python/;
// 2. the scrapers' packages, installed by that interpreter from scripts/python/<triple>.txt: one wheel each, its SHA-256
//    pinned (`--require-hashes --only-binary=:all: --no-deps`), the production image's versions (the core's rule 23);
// 3. the scrapers themselves from the pinned core (`services/visualex`: app.py, local_app.py and the package, not the
//    tests, MERL-T or the harnesses), into src-tauri/resources/scrapers/, laid out as in the repository because the
//    service reads `version.txt` two folders above itself;
// 4. mcp-legal-it, the lawyer's calculators (lexcraft-core's spec 2026-12-21-app-calculators-design §5), from the pinned
//    legal-it/, with its own packages in a folder of its own, into src-tauri/resources/legal-it/. Same interpreter.
// It runs on the triple it builds for (the interpreter installs its own wheels): CI builds each platform on its own.
//   node scripts/fetch-python.mjs [<target triple>]        (default: this machine's, from rustc)
import { createHash } from 'node:crypto';
import { cpSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

export const RELEASE = '20261124';
export const PYTHON = '3.12.16';
// The digests GitHub records for the release's assets, checked again against the files downloaded on 13 December 2026.
export const ARCHIVES = {
  'aarch64-apple-darwin': { file: `cpython-${PYTHON}+${RELEASE}-aarch64-apple-darwin-install_only_stripped.tar.gz`, sha256: '9d6d9d0d85feda3f9cb4eb3e048f0fed21ed280feda087927eaa4fbc7124826f', python: 'bin/python3' },
  'x86_64-pc-windows-msvc': { file: `cpython-${PYTHON}+${RELEASE}-x86_64-pc-windows-msvc-install_only_stripped.tar.gz`, sha256: '96694b50dcfde13d56e40346ddaa552a9cd650290e9b933cecf83c1d82226960', python: 'python.exe' },
};
/** Taken out of the interpreter after the install, by triple: nothing the service imports. */
export const PRUNED = {
  'aarch64-apple-darwin': ['include', 'share', 'lib/python3.12/ensurepip', 'lib/python3.12/idlelib', 'lib/python3.12/tkinter', 'lib/python3.12/turtledemo',
    'lib/python3.12/site-packages/pip', 'lib/tcl9', 'lib/tcl9.0', 'lib/tk9.0', 'lib/itcl4.3.8', 'lib/thread3.0.6', 'lib/libtcl9.0.dylib', 'lib/libtcl9tk9.0.dylib'],
  'x86_64-pc-windows-msvc': ['include', 'tcl', 'Lib/ensurepip', 'Lib/idlelib', 'Lib/tkinter', 'Lib/turtledemo', 'Lib/site-packages/pip'],
};
/** What of `services/visualex` the app ships: the service and its package. */
export const SCRAPER_FILES = ['app.py', 'local_app.py', 'visualex_api'];
/** Taken out of mcp-legal-it's packages: pywin32's IDE, COM and samples (`mcp` uses its job objects only), the launchers. */
export const LEGAL_IT_PRUNED = ['bin', 'Scripts', 'share', 'pythonwin', 'win32com', 'win32comext', 'adodbapi', 'isapi', 'pythoncom.py', 'PyWin32.chm',
  'win32/Demos', 'win32/test', 'win32/include', 'win32/libs', 'win32/scripts'];
/** Never shipped, wherever they sit in the package. */
const SKIPPED = new Set(['__pycache__', 'tests', '.pytest_cache']);

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

async function download(url) {
  for (let attempt = 1; ; attempt++) {
    try {
      const response = await fetch(url);
      if (!response.ok) throw new Error(`HTTP ${response.status}`);
      return Buffer.from(await response.arrayBuffer());
    } catch (error) {
      if (attempt === 3) throw new Error(`[fetch-python] ${url}: ${error.message}`);
      console.error(`[fetch-python] try ${attempt} failed (${error.message}); trying again`);
      await new Promise((resolve) => setTimeout(resolve, 5000 * attempt));
    }
  }
}

function sizeOf(folder) {
  let total = 0;
  for (const entry of readdirSync(folder, { withFileTypes: true })) {
    const full = path.join(folder, entry.name);
    total += entry.isDirectory() ? sizeOf(full) : entry.isFile() ? statSync(full).size : 0;
  }
  return total;
}

async function main() {
  const triple = process.argv[2] ?? /^host: (\S+)$/m.exec(execFileSync('rustc', ['-vV'], { encoding: 'utf8' }))?.[1];
  const archive = ARCHIVES[triple];
  if (!archive) {
    console.error(`[fetch-python] no Python pinned for ${triple}`);
    process.exit(1);
  }
  const visualex = path.join(root, 'core/services/visualex');
  if (!existsSync(path.join(visualex, 'local_app.py'))) {
    console.error('[fetch-python] core/services/visualex/local_app.py is missing: core/ is not initialised, or pinned before the scrapers\' process');
    process.exit(1);
  }
  const resources = path.join(root, 'src-tauri/resources');
  const pythonDir = path.join(resources, 'python');
  const scrapersDir = path.join(resources, 'scrapers');
  const legalItDir = path.join(resources, 'legal-it');
  const legalIt = path.join(root, 'legal-it');
  if (!existsSync(path.join(legalIt, 'plugin/server/mcp_legal_it/cli.py'))) {
    console.error('[fetch-python] legal-it/ is missing: git submodule update --init');
    process.exit(1);
  }

  const bytes = await download(`https://github.com/astral-sh/python-build-standalone/releases/download/${RELEASE}/${encodeURIComponent(archive.file)}`);
  const digest = createHash('sha256').update(bytes).digest('hex');
  if (digest !== archive.sha256) {
    console.error(`[fetch-python] ${archive.file}: SHA-256 ${digest}, expected ${archive.sha256}. Nothing extracted.`);
    process.exit(1);
  }
  const work = mkdtempSync(path.join(tmpdir(), 'lexcraft-python-'));
  try {
    writeFileSync(path.join(work, 'python.tar.gz'), bytes);
    execFileSync('tar', ['-xf', 'python.tar.gz'], { cwd: work, stdio: 'inherit' });
    rmSync(pythonDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
    mkdirSync(resources, { recursive: true });
    cpSync(path.join(work, 'python'), pythonDir, { recursive: true, verbatimSymlinks: true });
  } finally {
    rmSync(work, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
  }

  // The packages, by the interpreter just checked: only the pinned wheels, nothing resolved, nothing built.
  const python = path.join(pythonDir, archive.python);
  // --isolated: -I keeps Python from the user's site, not pip from its own configuration files (an index named there).
  const install = (list, ...where) => execFileSync(python, ['-I', '-m', 'pip', 'install', '--isolated', '--quiet', '--disable-pip-version-check', '--no-cache-dir',
    '--require-hashes', '--only-binary=:all:', '--no-deps', '--no-compile', ...where, '-r', path.join(root, 'scripts/python', list)],
  { stdio: 'inherit', env: { PATH: process.env.PATH ?? '', SystemRoot: process.env.SystemRoot ?? '' } });
  install(`${triple}.txt`);
  rmSync(legalItDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
  const packages = path.join(legalItDir, 'site-packages');
  install(`legal-it-${triple}.txt`, '--target', packages);
  for (const unused of LEGAL_IT_PRUNED) rmSync(path.join(packages, unused), { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });

  // What the scrapers never use: the installer once the wheels are in, the IDE, Tk, the headers.
  for (const unused of PRUNED[triple]) rmSync(path.join(pythonDir, unused), { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });

  // The scrapers, as in the repository: scrapers/version.txt, scrapers/services/visualex/{app.py, local_app.py, …}.
  rmSync(scrapersDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
  const target = path.join(scrapersDir, 'services/visualex');
  mkdirSync(target, { recursive: true });
  for (const name of SCRAPER_FILES) {
    cpSync(path.join(visualex, name), path.join(target, name), { recursive: true, filter: (from) => !SKIPPED.has(path.basename(from)) });
  }
  cpSync(path.join(root, 'core/version.txt'), path.join(scrapersDir, 'version.txt'));

  // mcp-legal-it: its package as released, our two-line start, its licence texts beside it.
  cpSync(path.join(legalIt, 'plugin/server/mcp_legal_it'), path.join(legalItDir, 'mcp_legal_it'), { recursive: true, filter: (from) => !SKIPPED.has(path.basename(from)) });
  cpSync(path.join(root, 'scripts/python/legal_it_main.py'), path.join(legalItDir, 'main.py'));
  for (const text of ['LICENSE', 'NOTICE', 'LICENSES']) cpSync(path.join(legalIt, text), path.join(legalItDir, text), { recursive: true });
  // Copied, not installed: its version is in its pyproject, not in the packages' metadata.
  const version = /^version = "([^"]+)"/m.exec(readFileSync(path.join(legalIt, 'plugin/server/pyproject.toml'), 'utf8'))[1];
  execFileSync(python, ['-I', '-B', path.join(root, 'scripts/python/legal_it_catalog.py'), legalItDir, version],
    { stdio: 'inherit', env: { PATH: process.env.PATH ?? '', SystemRoot: process.env.SystemRoot ?? '', LEGAL_CACHE: 'off' } });

  // The bytecode, once, here: the app runs Python with -B, so nothing is written into its own folder at run time (a
  // signed app's seal, a per-user install's files). `unchecked-hash`: valid whatever the files' times after copying.
  execFileSync(python, ['-I', '-m', 'compileall', '-q', '-j', '0', '--invalidation-mode', 'unchecked-hash', pythonDir, scrapersDir, legalItDir],
    { stdio: 'inherit', env: { PATH: process.env.PATH ?? '', SystemRoot: process.env.SystemRoot ?? '' } });

  const mb = (n) => `${(n / 1024 / 1024).toFixed(1)} MB`;
  console.log(`[fetch-python] Python ${PYTHON} for ${triple}, SHA-256 checked, its packages hash-pinned: python ${mb(sizeOf(pythonDir))}, scrapers ${mb(sizeOf(scrapersDir))}, legal-it ${mb(sizeOf(legalItDir))}`);
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) await main();
