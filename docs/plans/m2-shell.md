# M2 — the desktop app's shell: repository brief and plan

**For:** LexCraft-IT/lexcraft-app, created by G-615 once M1 (lexcraft-core #757–#764) was merged. Spec: lexcraft-core `docs/superpowers/specs/2026-11-26-desktop-local-mode-design.md`
(§6, §9, §10 and «After M1», as amended by #763). Estimate in the spec: 7–10 working days, both platforms.

**Goal of M2:** the first internal app. It is an unsigned build that the owners install on an Apple Silicon Mac and a
Windows x64 PC. It opens on the lawyer's Work, works without a network, and keeps everything in one encrypted file.

## Part 1 — what the repository contains

**Licence and visibility.** Public, MPL-2.0, as the core. The same git flow as the core: `develop` is the default
branch, `main` holds releases, there is a ruleset on both, CODEOWNERS covers `.github/` and `src-tauri/capabilities/`,
and every CI action is pinned to a full SHA.

**Layout.**

| Path | What |
|---|---|
| `src-tauri/` | the Rust shell (Tauri 2.12, crate and CLI pinned exactly): `main.rs`, `sidecar.rs`, `window.rs`, `key.rs` |
| `src-tauri/capabilities/` | the shell plugin may spawn the `node` sidecar and nothing else; **the page at `http://127.0.0.1` gets no IPC at all** |
| `src-tauri/tauri.conf.json` | the bundle, `externalBin: ["binaries/node"]`, resources, NSIS `currentUser`, WebView2 bootstrapper |
| `core/`, `web/` | submodules: lexcraft-core and lexcraft-web, each at a release tag, as the core pins its components |
| `scripts/fetch-node.mjs` | downloads Node's official binary for each target triple, pinned to one version, and checks it against the release's signed `SHASUMS256.txt` |
| `scripts/build-resources.mjs` | runs `core/apps/server`'s `npm run build:local` and `web/`'s build into `src-tauri/resources/{server,web}` |
| `scripts/check-pins.sh` | refuses a submodule that is not at a release tag (as the core's `check_pins.sh`) |
| `.github/workflows/ci.yml` | jobs on `macos-latest` and `windows-latest` (a pull request into `develop`: Windows alone): Rust tests, resources, `tauri build`, artifacts; Windows also runs the UI smoke test |
| `docs/` | this plan, the testers' note for internal builds, the security notes |
| `CLAUDE.md`, `README.md`, `LICENSE` | the map and the rules, as in the other repositories |

**What it never contains:** server code (it lives in the core, and is built from the pinned tag), web code (it lives
in lexcraft-web), a secret, signing material (M5), or any client data.

## Part 2 — the shell's contract, from the core (§6, as merged)

1. **Single instance** (`tauri-plugin-single-instance`). A second launch focuses the first window.
2. **The database key.** Use the `keyring` crate: the login keychain on macOS, Credential Manager on Windows, with
   the local persistence of §10.2. On first launch, generate 32 random bytes as 64 lower-case hex characters. The key
   is never written to a file, a log or the environment.
3. **The launch secret.** 32 random bytes, base64url, made at every launch.
4. **The sidecar.** Spawn it through the shell plugin's sidecar API:
   - **Command:** `node <resources>/server/main.cjs`.
   - **Environment:** `LEXCRAFT_DATA_DIR` = the app's **local** data folder (`app_local_data_dir`; on Windows that
     is `%LOCALAPPDATA%`, never the roaming profile, because a SQLite file must not roam), `LEXCRAFT_WEB_DIR` =
     `<resources>/web`, and `LEXCRAFT_PORT` = 47310.
   - **stdin:** first line `key=<hex> launch=<secret>`.
   - **stdout:** wait for `LEXCRAFT_READY port=<n> ready_ms=<t>`, at most 30 s.
   - **stderr:** goes to the app's log folder. The server logs no secret.
5. **The exchange.** From Rust, not from the page, send
   `POST http://127.0.0.1:<n>/__lexcraft/session` with `Authorization: Bearer <secret>` and no `Origin` or
   `Sec-Fetch-*` header. The answer gives the two cookies.
6. **The cookies.** Set them with `Webview::set_cookie`: host-only `127.0.0.1`, `Path=/`, HttpOnly, SameSite=Strict.
   Then load `http://127.0.0.1:<n>/`. **M2 checks set_cookie on WebKit and on WebView2 first** (Task 5): it is in
   Tauri 2.11.1's source and was never exercised by us.
7. **Navigation.**
   - `on_navigation` allows only that exact origin.
   - External links and new windows go to the system browser (`tauri-plugin-opener`).
   - This is binding (§6): cookies ignore ports, so a window sent to another `127.0.0.1` port would hand them over.
8. **Closing.** Close the sidecar's stdin; it exits within 3 s. `kill_on_drop` is the fallback.
9. **Failures.** The sidecar exiting before READY gives a dialog in Italian with the log's path. «another LexCraft
   process has this data folder open» becomes «LexCraft è già aperto su questo computer».

## Part 3 — the plan, as tasks

One pull request per task into `develop`, each with tests on both platforms and an independent review.

| Task | What | Done when |
|---|---|---|
| **1. Scaffold** | Tauri 2.12 app with no frontend of its own (a minimal «avvio…» page in the shell's own assets), exact pins, capabilities with no remote IPC, CI that builds and runs `cargo test` on macOS and Windows | green CI on both; a test fails if a capability grants anything to `http://127.0.0.1` |
| **2. Pins and resources** | `core/` and `web/` submodules at tags, `fetch-node.mjs` with checksum verification, `build-resources.mjs`, `check-pins.sh` | CI produces `resources/` on both platforms; a wrong checksum or an untagged pin fails |
| **3. Key and data folder** | `key.rs` (get or create, keychain and Credential Manager), the launch secret, `app_local_data_dir` | unit tests; on CI the key round-trips on both runners (the trial did on Windows; the macOS runner's keychain is checked here, with a fallback plan if it needs unlocking) |
| **4. Sidecar lifecycle** | spawn, stdin line, READY with timeout, logs, close and `kill_on_drop`, single instance, failure dialogs | an integration test against the real bundle: READY, then the shell's exit stops the sidecar; a killed shell leaves no sidecar (the core's contract, now with the real Rust shell) |
| **5. Window, cookies, navigation** | the exchange in Rust, `set_cookie`, the load; `on_navigation`, external links, new windows | `set_cookie` proven on WebKit and WebView2 (a page request carries the cookies); unit tests of the allow-list; a link to another port is refused |
| **6. Packaging** | `externalBin` node per triple, resources, the native addon of each platform, a macOS `.app`/`.dmg` with an ad-hoc signature, and a Windows NSIS `currentUser` installer with the WebView2 bootstrapper | installable artifacts from CI on both; size report |
| **7. Smoke tests** | Windows: `tauri-driver` UI smoke (launch, local profile, open a practice, highlight, close). macOS: the core's `local:flow` against the packaged sidecar, plus a written manual pass. Memory measured against G-618 | green on both, the manual pass done once on each platform |
| **8. First internal build** | tag, artifacts, a testers' note (Gatekeeper's and SmartScreen's prompts for unsigned builds, where the data live, what M1 does not do yet) | the owners install and use it on both platforms |

**Order.** Tasks 1–4 can start the day the repository exists. Task 5 needs a running window. Task 7's UI smoke and
task 8 need **the web on the session cookie** (A.1 step 2, G-455, lexcraft-web, Luca's). Without it the window opens
on the sign-in form, which locally answers «non serve accedere». That is the gate of the first internal app. If it
is late, tasks 1–6 still land, and task 7 runs the macOS flow only.

## Part 4 — decided by the owners

1. **Product name and bundle identifier** (G-654): «LexCraft», `it.lexcraft.app`. The identifier is permanent: the
   keychain item and the data folder hang on it.
2. **Internal builds** (G-655): only the two owners receive them, unsigned. Signing and notarization come with M5.

## Part 5 — what M2 does not do

It does not reach the sources or the online sections (M3), make backups (M4), sign or self-update (M5), run a local
MCP (M6), or add client features (practices as folders, the deadline register: M7, G-621/G-622). Those stay in the
app, never in the web.
