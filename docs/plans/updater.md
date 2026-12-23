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
- **When it looks.** 60 s after start, then every 6 hours, in a build that has updates (§3) and runs from its own
  place. It never looks from a disk image or a translocated copy, which the install could not replace. A failure (no
  network, no release, a bad answer) writes one line to the shell's log and waits for the next turn: there is no
  dialog for it, unless the lawyer asked. Timeouts: 30 s for `latest.json`, 10 minutes for the archive, so a stalled connection never stops
  the looks.
- **«Cerca aggiornamenti…»** (Guglielmo, 23 Dec 2026) asks for a look now: an item of the Impostazioni menu and, on
  Windows, of the tray's, only in a build that has updates; and the page's button in «Impostazioni → Informazioni».
  - **The page's button** gives the page no permission. The local server writes the fixed line `LEXCRAFT_UPDATES_CHECK`
    (`account.rs`), which names no version and no address. The shell tells the server that this build updates itself with
    `LEXCRAFT_APP_UPDATES=1`; without it the button is not drawn.
  - **Every click is answered** in the shell's own dialog: up to date (with the version), downloading, could not check,
    could not download, or, with an update already kept, «Riavvia ora / Più tardi» again, even for a version already
    announced or whose install failed. From a disk image it says to move the app to Applicazioni.
  - **One look at a time** (`Desk`): the clicks and the timer share one state, taken under one lock. A click during a
    look is answered by that look; nothing is downloaded twice, and no look starts while an update waits or is installed.
  - It only looks: the address, the signature's checks and the install after «Riavvia ora» are the same.
  - **A dialog the lawyer has not seen is no answer.** A sheet shown while the page loads was answered by itself
    (measured, 13 December 2026): an answer within 0.3 s, sooner than a hand, does not count, and the dialog is
    shown again, three times in all. «Riavvia ora» counts from 0.5 s, so the second click of a double one never restarts.
    One prompt at a time. On macOS, with the window hidden, a notification takes the prompt's place: there the system
    draws the dialog, and what Escape answers is not documented.
    The buttons cannot be held inactive meanwhile: the dialog library gives no way to reach them.
- **Download.**
  - The archive is downloaded in the background, then its signature is checked (`Update::download`).
  - It is written to the app's cache folder as `update-<version>.bin` and released from memory. Holding about 50 MB in
    the shell until the lawyer restarts would eat into the 450 MB of G-618.
  - A bad signature, or a signed version that differs from the announced one, means:
    - the file is deleted;
    - one line is written to the log: `[updater] refused <version>: <reason>`;
    - nothing is shown.
- **The prompt.** By itself, once per version:
  - a dialog: «È pronta una nuova versione di LexCraft (X.Y.Z). Riavvia per aggiornare: il lavoro salvato resta.»;
  - its buttons: «Più tardi» (what Return presses) and «Riavvia ora». A dismissed prompt is «Più tardi»; only a click
    on «Riavvia ora» restarts, even when the prompt comes while the lawyer is writing;
  - the item «Riavvia per aggiornare a X.Y.Z…» in the Impostazioni menu, and on Windows in the tray's menu too. It is
    added once and only renamed for a newer version, and it stays until the restart;
  - «Più tardi» closes the dialog, and the item stays.
- **Install, only after «Riavvia ora» or the menu item.** The same sequence on both systems:
  1. The kept file is read and deleted.
  2. Its signature and signed version are checked (`Update::verify`). A file changed on disk since the download is
     refused here, the app goes on as it was, and a dialog says so.
  3. A marker is written, so that the next start opens the window. A session started at login (`--autostart`, G-635)
     would otherwise come back hidden: the plugin passes the same arguments on.
  4. The local server is stopped and waited for (stdin closed, then a grace period, as at quit).
  5. The plugin installs:
     - on macOS it replaces the `.app` in place;
     - on Windows it runs the NSIS installer in passive mode and ends the process. Its hook before that exit stops the
       server too, since `RunEvent::Exit` does not run there, and `node.exe` must be released.
  6. The app restarts whatever happened. A failed install starts the old version again; it never stays without its
     server.
     A failed install also leaves a marker with its version. The next start says «L'aggiornamento a X non è
     riuscito», once, and does not offer X again in that session.
  - **The data.** The new version opens the same encrypted file. Its migrations run at start, with their own backup
    (lexcraft-core spec §4).
- **Guards against an old or crafted version:**
  - `requireSignedVersion: true`: the signature's trusted comment carries the version it was signed for (tauri-cli
    2.12.6 writes it), and the plugin refuses an archive whose signed version is not the announced one;
  - `allowDowngrades` stays false;
  - so a crafted `latest.json` cannot pair a new version number with an old signed archive.

## 2. The release workflow (`.github/workflows/release.yml`)

**When it runs.** Only on `push` of a tag `v*.*.*`, never on a pull request.

GitHub runs the workflow as the file stands at the tagged commit. A guard written in that file therefore binds only
someone who does not change it. The protection lies in the repository's settings, set before the key is loaded:
- a **tag ruleset** on `refs/tags/v*`: only admins may create, move or delete such a tag;
- the **`updater` environment**:
  - it admits only tags `v*`;
  - it has a **required reviewer** (Guglielmo), who approves each signing run;
  - it holds the two secrets, which are never repository secrets.

The guard job then catches mistakes. It refuses unless:
- the tag's commit is a commit of `main` itself (first parent), not one of a branch merged into it;
- the tag equals the version in `tauri.conf.json`, `Cargo.toml` and `package.json`;
- the online origin, written in the guard, is https and is the issuer that its own OAuth discovery declares (the app
  refuses the sign-in otherwise, as 0.4.3 did);
- the public key is set.

**Build, without the key.** One job per system: `macos-latest` for aarch64, `windows-latest` for x64.
- They do what CI does, then run `npx tauri build --ci -- --locked` with `LEXCRAFT_UPDATES=1` and the origin from
  the guard's output, `https://app.lexcraft.it`, the site's public address.
- The update archive:
  - on macOS, the `.app` in a `tar.gz`, as the updater reads it;
  - on Windows, the NSIS installer itself.
- No build script, dependency or install script ever runs with the key.

**Apple, the only job with the Apple secrets (§2a).** The build job's macOS files go out as `unsigned-macOS`; only this
job's `release-macOS` reaches the release. The sign and publish jobs read `release-macOS` and `release-Windows` by name,
each into a folder of its own, and copy into `dist` only the three files they expect.

### 2a. Developer ID and notarization (macOS)

Luca decided on 15 December 2026 to bring signing forward from M5 (G-655): Developer ID Application of his personal
Apple team (`8PDA788V8U`), so Gatekeeper names «Luca Pileri».

- **The `apple` environment** holds three secrets: `APPLE_CERTIFICATE` (the Developer ID's `.p12`, base64),
  `APPLE_CERTIFICATE_PASSWORD` and `APPLE_API_KEY_P8` (the App Store Connect API key «LexCraft notarizzazione», role
  Developer, LexCraft's alone); and three variables: `APPLE_SIGNING_IDENTITY`, `APPLE_API_KEY` (the key's ID) and
  `APPLE_API_ISSUER`. Like `updater`, it admits only tags `v*` and has a required reviewer. Luca pastes them; no
  session sees them. They are personal to Luca: a team in a company's name would replace all of them.
- **The job** runs on a fresh macOS runner, builds nothing and installs no package. It imports the certificate into a
  keychain made for the run and deleted at the end, whatever happened, and writes the key to a file only it can read.
- **`scripts/macos-notarize.sh`** takes the build job's `.app.tar.gz` and `.dmg`:
  1. signs the app from the inside out: every Mach-O under `Contents/Resources` (`scripts/sign-macos-resources.mjs`:
     the scrapers' Python, the native modules), the bundled Node, then the bundle, with hardened runtime, timestamp
     and `src-tauri/Entitlements.plist` for the executables;
  2. has Apple notarize it and staples the ticket;
  3. only then makes the update archive, so automatic updates bring the notarized app;
  4. puts the stapled app in the build's disk image (its layout kept), then signs, notarizes and staples the image;
  5. fails unless `codesign --verify --deep --strict`, `stapler validate` and `spctl --assess` pass for both, and
     Node keeps its JIT entitlement.
  The app inside the finished image is checked too, before Apple sees it. A busy disk is tried five times, then let go
  by force; every failed command is named and Apple's log is printed, so a
  stop can be read in the run (`scripts/tests/macos-notarize.test.mjs`, with stand-ins for the system's tools).
  A missing secret fails the job: a release is never published unsigned for macOS.
- **The local build** signs the resources too when `APPLE_SIGNING_IDENTITY` is set (`beforeBundleCommand`), so a test
  build on the owner's Mac can be notarized with the same identity.
- **The certificate expires on 14 January 2028.** A new one before then: notarized releases keep working after it
  expires (the timestamp), new ones need a valid certificate.

**Sign, the only job with the key.**
- It runs on a fresh Ubuntu runner, in the `updater` environment, and builds nothing.
- The CLI comes from `package-lock.json`, installed with `npm ci --ignore-scripts`. It signs the two archives with
  `tauri signer sign --app-version <version>`, so each signature names its version.
- `scripts/verify-update.mjs` then checks each signature against the public key in `tauri.conf.json` and the
  version. It is minisign with Node's own Ed25519 and BLAKE2b, with no dependency. The CLI only warns when the key
  does not match; this fails.

**Publish, the only job with `contents: write`.**
- It checks the signatures again.
- `scripts/updater-manifest.mjs` writes `latest.json`. Its URLs are built from constants and the version, and it
  refuses files with other names.
- `gh release create <tag> --verify-tag` publishes, as a normal release, the `.dmg`, the NSIS `.exe`, the macOS
  archive, the signatures and `latest.json`.

### 2b. The two approvals, from the phone

Guglielmo gives both approvals of a release. A session may push the tag and follow the run; it never approves.

The run stops twice, and the second request comes only after the first job has finished:

| Stop | When, about | What the approval lets out |
|---|---|---|
| `apple` | 15–30 minutes after the tag, when both builds are done; longer when GitHub has no Mac free | the Developer ID and the notarization key (§2a) |
| `updater` | about 10 minutes after the first approval | the key that signs the updates of every installed app; the release is published right after |

**Once, on the phone.** In the GitHub app: Profile, the gear, Notifications («Configure Notifications» on Android), and
turn on the requests to approve a deployment. Until one has been seen to arrive, do not count on it: the session sends
the run's link at each stop.

**At each stop:**
1. Open the link of the run, from the session's message or from the notification. If the GitHub app shows no button to
   approve, open the same link in the phone's browser, signed in to GitHub.
2. Check three things: the run is «Release» of `LexCraft-IT/lexcraft-app`; its tag is the version you agreed to
   publish; the jobs before the stop are green.
3. **Review deployments**, tick the environment (`apple` the first time, `updater` the second), **Approve and deploy**.

If a request comes for a release you did not agree to, choose **Reject**: the run fails and nothing is released. Then
ask who pushed the tag. After a reject at `updater`, delete the run's artifacts too: the app signed with the Developer ID
is already among them, for a week, and the repository is public.

**Actions.** Every action is pinned to a full SHA, and no cache is restored. There is no third-party release
action. `permissions: contents: read` applies at the top.

`scripts/tests/updater.test.mjs` holds all of this:
- the trigger;
- the pins;
- the key in the sign job alone, the Apple secrets in the apple job alone;
- two `environment:` (`apple`, `updater`) and a single `contents: write`;
- the macOS files reaching the release only from the apple job;
- the names;
- the verifier, on a fixture signed with a throwaway key.

## 3. Builds without updates

- Local builds, CI on pull requests and development runs carry no `LEXCRAFT_UPDATES`.
- The plugin is not registered in them, and they never look for updates.
- So only a release built by the workflow updates itself, and a test build never replaces itself with a release.

## 4. The key

Guglielmo generates it on his Mac, with a password, using the instructions in the test folder. No session sees it.
The same instructions set the tag ruleset and the `updater` environment with its reviewer (§2).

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

## 5. Known limits of unsigned builds

- **macOS, until the first release signed with the Developer ID (§2a).** From then on macOS builds are signed and
  notarized; before that release, check that the keychain still gives the database key to the signed app.
  - Each build is signed ad hoc, so its code identity changes with each update. The keychain may ask again, once,
    whether LexCraft may read its key («Consenti sempre»).
  - Whether macOS's «Gestione app» (App Management) lets an ad-hoc app replace itself in `/Applications` is to be
    seen in the first test (step 4).
  - An archive the app downloads itself carries no quarantine flag, so there is no second «Apri comunque».
- **Windows, with an AI application open.** Its MCP process runs the installed `node.exe`, and a calculator the installed
  Python, and Windows does not let a running program be written over. `src-tauri/windows/hooks.nsh` closes, before anything
  is copied or removed, the app's `node.exe` and what runs from its `python` folder, known by their whole path, and no other
  program, even in that folder: the uninstaller runs there too when the installer starts it. It is the new version's
  installer that does it (an update never runs the old one's uninstaller), so it holds for the versions already out. The AI
  application starts its process again by itself, or when it is reopened. `scripts/windows-update-flow.mjs` tries it in CI.
- **Windows.** The installer the app downloads itself has no Mark of the Web, so SmartScreen does not ask.

## 6. Open points for Alfred and Guglielmo

1. **lexcraft-app has no `main` yet.** The plan of M2 says `main` holds releases. The first release pull request
   (`develop → main`) creates it, with the same ruleset as `develop`.
2. **The releases are public, because the repository is.** The code is already public. The release notes say
   «Versione beta: fai spesso una copia con Esporta tutto», and how each system's build is signed (G-842).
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
   - `scripts/verify-update.mjs`;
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
