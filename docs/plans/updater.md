# Automatic updates (G-673): spec and plan

**Decision.** Guglielmo: «dobbiamo assolutamente inserire un sistema di aggiornamento automatico», then «A»:
- the app downloads a new version in the background;
- the lawyer chooses when to restart, so an update never interrupts work;
- nothing is installed without the lawyer's click.

## 1. How it works

- **The plugin.** `tauri-plugin-updater` 2.14.1, pinned exactly. It is driven only from Rust: the page at
  `http://127.0.0.1` gets no capability for it, as for every other plugin.
- **Where updates come from.** The endpoint is fixed in `tauri.conf.json`:
  `https://github.com/LexCraft-IT/lexcraft-app/releases/latest/download/latest.json`.
  - GitHub's `latest` is the newest release that is neither a draft nor a pre-release.
  - `latest.json` names, for `darwin-aarch64` and `windows-x86_64`, the version, the archive's URL on the same
    release and its signature.
- **When it looks.** 60 s after start, then every 6 hours, in a build that has updates (§3). A failure (no network, no
  release, a bad answer) writes one line to the shell's log and waits for the next turn: there is no dialog for it.
- **Download.**
  - The archive is downloaded in the background, then its signature is checked (`Update::download`).
  - It is written to the app's cache folder as `update-<version>.bin` and released from memory. Holding about 50 MB in
    the shell until the lawyer restarts would eat into the 450 MB of G-618.
  - A bad signature, or a signed version that differs from the announced one, means:
    - the file is deleted;
    - one line is written to the log: `[updater] refused <version>: <reason>`;
    - nothing is shown.
- **The prompt.** Once per version:
  - a dialog: «È pronta una nuova versione di LexCraft (X.Y.Z). Riavvia per aggiornare: il lavoro salvato resta.»;
  - its buttons: «Riavvia ora» and «Più tardi»;
  - the item «Riavvia per aggiornare a X.Y.Z…» in the Impostazioni menu, which stays until the restart (and on
    Windows in the tray's menu too);
  - «Più tardi» closes the dialog, and the item stays.
- **Install, only after «Riavvia ora» or the menu item.** The file is read and its signature checked again
  (`Update::install` verifies before installing). Then:
  - **macOS:**
    1. The plugin replaces the `.app` in place.
    2. The shell stops the local server (stdin closed, waited for, as at quit).
    3. It restarts (`AppHandle::restart`).
  - **Windows:**
    1. The plugin runs the NSIS installer in passive mode and exits the process with `std::process::exit`, without
       `RunEvent::Exit`.
    2. So the shell replaces the plugin's `on_before_exit` with one that stops the local server first, then calls
       `cleanup_before_exit`.
    3. Otherwise `node.exe` would still be running and the installer could not replace it.
  - **The data.** The new version opens the same encrypted file. Its migrations run at start, with their own backup
    (lexcraft-core spec §4).
- **Guards against an old or crafted version:**
  - `requireSignedVersion: true`: the signature's trusted comment carries the version it was signed for (tauri-cli
    2.12.6 writes it), and the plugin refuses an archive whose signed version is not the announced one;
  - `allowDowngrades` stays false;
  - so a crafted `latest.json` cannot pair a new version number with an old signed archive.

## 2. The release workflow (`.github/workflows/release.yml`)

**When it runs.** Only on `push` of a tag `v*.*.*`, never on a pull request. Its first job refuses unless:
- the tag's commit is on `origin/main`;
- the tag equals the version in `tauri.conf.json`, `Cargo.toml` and `package.json`.

**Building.** One job per system: `macos-latest` for aarch64, `windows-latest` for x64.
- They do what CI does (pins, Node, resources) and then run
  `npx tauri build --ci --config '{"bundle":{"createUpdaterArtifacts":true}}'`.
- The build's environment carries:
  - `LEXCRAFT_UPDATES=1`;
  - `LEXCRAFT_ONLINE_ORIGIN` from the repository variable `vars.LEXCRAFT_ONLINE_ORIGIN`. The address is not written
    in the repository, which is public.
- The signing key is in that step's environment only:
  - `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`, secrets of the GitHub environment
    `updater`;
  - the environment admits only tags `v*`, so no branch, fork or pull request can reach them.

**Checking the signatures.** Each signature is verified against the public key in `tauri.conf.json`, with a small
example of the shell's own crate (`cargo run --example verify_update`, minisign-verify, already in the lock). The CLI
only warns when the key does not match; the workflow fails.

**Publishing.** A last job, the only one with `contents: write`:
- `scripts/updater-manifest.mjs` writes `latest.json` from the two signatures, with the release's own URLs;
- `gh release create <tag> --verify-tag` publishes, as a normal release:
  - the `.dmg`;
  - the NSIS `.exe`;
  - the two update archives (`.app.tar.gz`, the NSIS `.exe` with its `.sig`);
  - `latest.json`.

**Actions.** Every action is pinned to a full SHA. No third-party release action: `gh` on the runner does it. The
workflow becomes the supply chain, so it gets the least it needs:
- `permissions: contents: read` at the top;
- `contents: write` in the publishing job only.

## 3. Builds without updates

- Local builds, CI on pull requests and development runs carry no `LEXCRAFT_UPDATES`.
- The plugin is not registered in them, and they never look for updates.
- So only a release built by the workflow updates itself, and a test build never replaces itself with a release.

## 4. The key

Guglielmo generates it on his Mac, with a password, using the instructions in the test folder. No session sees it.

- **The private key and its password:**
  - pasted as two secrets of the `updater` environment;
  - kept offline by Guglielmo: a copy on a USB key or in his password manager, never in the repository or the vault.
- **The public key:** goes into `tauri.conf.json` (`plugins.updater.pubkey`) in a pull request.
- **If the key is lost:**
  - the apps already installed can never accept another update, because they trust only the old public key;
  - recovery is a new key, a release with the new public key, and each owner installing that release by hand from its
    `.dmg` or `.exe` once.
- **Rotation (a suspected leak):**
  - a new key;
  - a release signed with the old key that carries the new public key;
  - from then on, releases signed with the new key only;
  - the old secret deleted.

  With a leak, an attacker who also controls the release endpoint could ship a signed update. So rotate at once, and
  check the releases published since.

## 5. Known limits of unsigned builds (until Developer ID, Luca's item)

- **macOS.**
  - Each build is signed ad hoc, so its code identity changes with each update. The keychain may ask again, once,
    whether LexCraft may read its key («Consenti sempre»).
  - Whether macOS's «Gestione app» (App Management) lets an ad-hoc app replace itself in `/Applications` is to be
    seen in the first test (step 4).
  - An archive the app downloads itself carries no quarantine flag, so there is no second «Apri comunque».
- **Windows.** The installer the app downloads itself has no Mark of the Web, so SmartScreen does not ask.

## 6. Open points for Alfred and Guglielmo

1. **lexcraft-app has no `main` yet.** The plan of M2 says `main` holds releases. The first release pull request
   (`develop → main`) creates it, with the same ruleset as `develop`.
2. **The releases are public, because the repository is.** The code is already public. The release notes say
   «build interna, non firmata: solo dati di prova» until the distributable build.
3. **Pre-releases are invisible to `latest`.** For the first test (step 4), N+1 is published as a normal release, since
   only the owners have the app. A channel for pre-releases can come later if it is needed.

## 7. Plan

1. This document (the pull request).
2. **Code:**
   - the plugin and its config;
   - `src-tauri/src/updater.rs`: the schedule, the download to file, the prompt, the menu item, the install with the
     server stopped;
   - Rust tests for the parts without a network: the cache file's name and cleanup, the once-per-version prompt, the
     log line without URLs or keys;
   - the `verify_update` example;
   - `scripts/updater-manifest.mjs` with a test.
3. **The release workflow**, with its guards.
4. **An attack review** of the workflow and the updater, covering:
   - a crafted `latest.json`;
   - a downgrade;
   - the secret reaching a pull request;
   - a tag not on `main`;
   - the file in the cache swapped before install.
5. **The key instructions** for Guglielmo (Italian, in the test folder), and the public key in a pull request once he
   has it.
6. **The first test:**
   1. release `v0.2.0` from `main`;
   2. install it from its `.dmg`;
   3. release `v0.2.1`;
   4. see the prompt, restart, and find the same data.
