# CLAUDE.md

LexCraft for the desktop (G-612, G-615): the shell that runs lexcraft-core's local server on the lawyer's encrypted
file and shows lexcraft-web in its window. Code, comments, commits and docs are English; the app's words are Italian.
The people who develop here are lawyers first: say plainly when a change carries a security risk.

## Where things are

| Path | What |
|---|---|
| `src-tauri/` | the Rust shell (Tauri, pinned exactly in `Cargo.toml` and `Cargo.lock`); `oauth.rs` and `online.rs` are the sign-in to LexCraft online |
| `src-tauri/src/mcp.rs` | the AI applications' connection to Work (T145): the native consent and the writing of the application's configuration; see the rule below |
| `src-tauri/windows/hooks.nsh`, `scripts/windows-update-flow.mjs` | the Windows installer closes the app's Node and Python, which an AI application keeps running, before it copies or removes; tried in CI (`docs/plans/updater.md`) |
| `src-tauri/capabilities/` | what each window may call; reviewed by CODEOWNERS |
| `ui/` | the shell's own starting page («si sta avviando»), nothing else |
| `scripts/tests/` | `npm test`: the configuration's security invariants |
| `legal-it/`, `scripts/python/legal-it-<triple>.txt`, `scripts/legal-it-flow.mjs` | the calculators (lexcraft-core's spec 2026-12-21-app-calculators-design): mcp-legal-it, a submodule at a stable tag from 3.0.2, its own packages hash-pinned beside the scrapers' (the shared ones not twice), into `src-tauri/resources/legal-it/`; the flow runs one of each group, and what 3.0.2 corrected, with the network refused |
| `core/`, `mcp/`, `web/` | submodules: lexcraft-core, lexcraft-mcp and lexcraft-web, shallow, each at a release tag of its repository `scripts/check-pins.mjs` prints each one's tag and refuses any other commit |
| `scripts/fetch-node.mjs` | Node's official binary per target triple, its SHA-256 pinned in the script, into `src-tauri/binaries/` |
| `scripts/fetch-python.mjs`, `scripts/python/<triple>.txt` | the scrapers' Python (lexcraft-core's spec 2026-12-12-desktop-self-hosted-sources §2): CPython 3.12 from python-build-standalone and one wheel per package, every SHA-256 pinned, the core's `requirements-lock.txt` exactly (`scripts/tests/python.test.mjs`); the scrapers from the pinned core, into `src-tauri/resources/{python,scrapers}/` |
| `src-tauri/src/scrapers.rs` | the scrapers' process beside the server: a new secret on its stdin at each start, its port and the secret handed to the server (`scrapers port=… secret=…`, `scrapers=` when gone), the lawyer's choice of where the sources are read (asked at the first start, G-764; menu «Fonti…»); `SUSPENDED_SOURCES`, the sources this version never reads automatically on the computer (the owners', empty today; online, the server's switch decides) |
| `scripts/sign-macos-resources.mjs` | `tauri build`'s beforeBundleCommand: with `APPLE_SIGNING_IDENTITY` set (a Developer ID), every Mach-O under `src-tauri/resources/` signed with hardened runtime and timestamp, as notarization requires; without it, nothing |
| `scripts/macos-notarize.sh` | the release workflow's `apple` job: the built app signed with the Developer ID, notarized and stapled, the update archive and the `.dmg` made again around it (`docs/plans/updater.md` §2a) |
| `scripts/build-resources.mjs` | the core's and lexcraft-mcp's `build:local` and the web's build, into `src-tauri/resources/` |
| `scripts/mcp-flow.mjs` | the AI applications' connection end to end (T145), on the built resources: the script plays the shell and the AI application |
| `docs/plans/m2-shell.md` | the plan of M2 and the shell's contract with lexcraft-core's local server |
| `docs/releases/` | the users' note of each version, in Italian: the owners put it on the GitHub release once the workflow has published it (`gh release edit vX.Y.Z --notes-file docs/releases/X.Y.Z.md`) |
| `src-tauri/src/updater.rs`, `.github/workflows/release.yml`, `scripts/updater-manifest.mjs`, `scripts/verify-update.mjs` | automatic updates (G-673): `docs/plans/updater.md` |

The server, the web and the MCP process are never written here: they come from lexcraft-core, lexcraft-web and
lexcraft-mcp at a release tag.

## Commands

```bash
git submodule update --init                            # core/, mcp/, web/ and legal-it/ at their pins (not recursive)
npm ci && npm test                                     # the configuration's invariants
node scripts/check-pins.mjs && node scripts/fetch-node.mjs && node scripts/fetch-python.mjs && node scripts/build-resources.mjs
cargo test --locked --manifest-path src-tauri/Cargo.toml
npx tauri dev                                          # the window, on this computer
```

## Rules

- **The page at `http://127.0.0.1` gets no capability**: no IPC, no plugin, nothing under `remote`.
  `scripts/tests/capabilities.test.mjs` fails otherwise. The window never navigates off the local server's exact
  origin, and external links open in the system browser (lexcraft-core's spec §6: cookies ignore ports).
- **Updates (G-673)** exist only in a build of the release workflow (`LEXCRAFT_UPDATES=1`), on a tag from `main`.
  The updater's private key is a secret of the GitHub environment `updater`; only its public key is in
  `tauri.conf.json`. Nothing is installed without the lawyer's click. «Cerca aggiornamenti…» (menu, tray, the page's line
  `LEXCRAFT_UPDATES_CHECK`) only looks, and one look runs at a time (`updater::Desk`). `scripts/tests/updater.test.mjs` holds the
  configuration and the workflow to `docs/plans/updater.md`.
- **Secrets.** The database key lives in the system's keychain (macOS) or Credential Manager (Windows) and is
  written only to the local server's stdin, with the launch secret. Never to a file, a log or the environment.
- **The online account (G-659)** reaches the public sources and the community: its glosse, and, with a permission the
  lawyer gives once on the web's page (`community:write`, G-850, G-851), what he publishes from the reader. The app asks
  for that permission at every sign-in and tells the server so (`LEXCRAFT_COMMUNITY_WRITE=1`); the box on the page grants
  it, never the request. Practice data never goes through the account. It exists only
  in a build given `LEXCRAFT_ONLINE_ORIGIN` (an https origin, at build time: `LEXCRAFT_ONLINE_ORIGIN=https://…
  cargo build`); without it there is no menu item and the server is started without the variable, so it never forwards.
  The sign-in runs in the system browser (OAuth, PKCE S256, a loopback listener on 127.0.0.1 that answers one
  `GET /callback` and checks `state` and `iss`). The refresh token lives in the keychain (the database key's service,
  account `online-refresh`), never on disk and never sent to the server; the access token lives in memory and on the
  server's stdin (`access=<token> expires=<unix>`, `access=` to sign out). The access token is renewed only when the server asks for one, for a search or the glosse (G-678): never at start-up, never on a timer; the server holds the request a few seconds for it, and with no refresh token kept the shell answers `access=` at once. The glosse ask with `reason=quiet`, which never opens a sign-in. A sign-in made with no refresh token kept registers the device again (LexCraft online deletes a registration thirty days after its connection was revoked). One worker thread does every refresh:
  refresh tokens rotate and a reused one revokes the grant, so two refreshes at once would sign the lawyer out.
  The sign-in starts from the page too (G-659, contract section 7): the web's «Collega» makes the local server write
  `LEXCRAFT_ACCESS_NEEDED reason=user`, and the shell opens the browser at once, with no native dialog (the menu item
  keeps its dialog); one sign-in at a time, at most one start per 2 s. The browser ends on a LexCraft page (fixed
  Italian text, nothing of the request reflected, its own CSP) that is shown only once the tokens are kept (the code's
  exchange, the keychain, the sign-in still standing), «Fatto» or «Accesso non riuscito» as it went; the page's
  «Collega» again, while the sign-in is open, opens the same authorize address again (the lawyer closed the tab). When
  the token arrives the window comes to the front. A token is written as two lines, `access=<t> expires=<n>` then the same with ` scopes=a,b` (`sources:read` when
  the reply names none): a core that does not read `scopes=` (v1.74.0) keeps the first and drops the second.
  The page may ask to open a page of LexCraft online in the system browser («Vedi tutta la discussione», Learn's
  «Apri nel browser»; lexcraft-core's spec `2026-12-13-search-two-views-design` §3.3): the local server writes
  `LEXCRAFT_OPEN_WEB path=<path>`, and the shell checks the path again (`sidecar::web_page_path`: one leading `/`,
  printable ASCII, no space or backslash, at most 512 bytes), joins it to the build's origin and opens it; the page
  never learns the origin, and a build without one opens nothing.
  «Cancella i dati di questo computer» (T201, lexcraft-core's spec `2026-12-17-desktop-wipe-local-data-design`): the
  server writes `wipe-manifest.json` in the data folder (with the box) and `LEXCRAFT_WIPE folders=<0|1>`
  (`wipe::parse_line`, strict). The shell reads the manifest first, stops the server and deletes in order, stopping at
  the first failure: the data, config and logs folders (each renamed aside, then removed; leftovers swept at the next
  start; WebView2's `EBWebView` spared on Windows), the keychain items, then, if asked, only what the manifest lists
  in the practices' folder (its files, its own folders, and the layout's folders when empty), never through a link. A
  development build deletes nothing unless `LEXCRAFT_DATA_DIR` and `LEXCRAFT_KEY_SERVICE` are set together, or neither.
  Connecting an account (T201, lexcraft-core's spec `2026-12-17-desktop-connect-online-account-design`): the server
  writes `LEXCRAFT_SIGN_OUT` (the account only; sources read online go back to the computer when the build carries
  them), `LEXCRAFT_SOURCES_CHOOSE` («Fonti e dati…») and `LEXCRAFT_SOURCES_CLEAR` (the scrapers stopped, their data folder
  removed; never the program) (`account::parse_line`). After the first start's «Leggile online», an app with no account
  is offered to connect one.
  The server is started without `NODE_TLS_REJECT_UNAUTHORIZED`, `NODE_EXTRA_CA_CERTS`, `NODE_OPTIONS` and
  `NODE_USE_ENV_PROXY` (`sidecar::NODE_TLS_VARIABLES`): the token must not travel through a weakened TLS. The
  contract with the core's server is lexcraft-core's spec `2026-12-03-desktop-sources-token-design`.
- **The AI applications' connection to Work (T145)** is the shell's, never the page's: the local server writes
  `LEXCRAFT_MCP_CONNECT request=<id> client=<claude-desktop|claude-code|cursor|vscode|windsurf|codex|gemini|lm-studio|other> access=<full|read>` when the lawyer asks
  in the page, and the shell asks him in a native dialog (the applications' names are fixed Italian labels, never
  text from the line; one dialog at a time, a second request is denied). The dialog's buttons are «Non collegare»
  (first: what Return presses), «Collega» (the only yes) and «Annulla» (what Escape answers): the dialog plugin cannot
  name a default button, and it turns a dismissed two-button dialog into its second label, so `mcp::accepted` takes
  only a click on «Collega». On «Collega» the shell makes the token (32 random bytes, base64url) and gives the server
  only its SHA-256 (`mcp-grant=…`); the token stays in memory until `LEXCRAFT_MCP_GRANTED` (or `…_REFUSED`, which
  writes nothing). On GRANTED the token goes to `<data>/mcp/token-<client>` (0600, atomic; the folder 0700, narrowed
  if it already existed) and **nowhere else**: every configuration, command line and text to copy names the file
  (`LEXCRAFT_MCP_TOKEN_FILE`), never the token. Then `mcpServers.lexcraft-app` («LexCraft (app)», T170; the app's own
  entry under the old name `lexcraft`, recognised by its token file, is taken out with it) goes into Claude desktop's configuration (a
  copy `.lexcraft-backup` beside it, an atomic write, 0600, a symbolic link never followed, a file that does not parse
  never touched), or `claude mcp add --scope user lexcraft-app …` runs (Claude Code's entry under the old name is
  left: nothing tells the app it is its own; the lawyer removes it with `claude mcp remove --scope user lexcraft`) (arguments as a list, never through a shell; only
  a `claude` that the user or root owns, in a folder neither the group nor everyone can write: `mcp::trusted_executable`),
  or the text to copy is saved as `<data>/mcp/<client>.txt` (0600, no secret in it, deleted at the next launch) and
  shown in the file manager. A failure the lawyer cannot mend by pasting sends `mcp-revoke=<connection>`. Revoking
  deletes the token file and takes the entry out again. The lines are read strictly (`mcp::parse_line`); no log line
  carries the token, its hash, a configuration or a path. The contract is lexcraft-core's spec
  `2026-12-08-desktop-local-mcp-design`, sections 5 and 7, and lexcraft-mcp's local entry, which reads the token from
  the file (it refuses one that is not a regular file of the user's, with group or other permissions). The MCP process
  itself (`resources/mcp/lexcraft-mcp-local.mjs`) comes from lexcraft-mcp; without it in the build the shell denies the request.
- **A file an AI application asks for (G-726)** goes into a practice only by the lawyer's click in the shell's own dialog
  (`src-tauri/src/mcp_file.rs`, `mcp::Mcp::file`): the server has found the file and judged its place, the dialog shows
  the whole real path, the name, the size and the practice, and Return or Escape refuse (`FILE_BUTTONS`). The dialog has the
  window as its parent, so on macOS it is an `NSAlert`, whose keys are known; a yes in its first second (`HASTY`) is the
  second click of a double one, and is asked again. The shell opens
  no file; it refuses one the system marks as hidden, which the server cannot see. When there is nothing to ask the lawyer
  gets a notice, and the server hears «no» only once he has closed it: the application must not tell a missing file from a
  refusal, by words or by time. A path, a file's or a practice's name is never logged. The contract is lexcraft-core's
  spec `2026-12-08-desktop-local-mcp-design`, section 6.1.
- **Files the lawyer chooses (Excel, the archive of «Esporta tutto»)**: the page never names a path. The server writes
  `LEXCRAFT_PICK id=… mode=<save|open> name=… ext=<xlsx|zip>` (lexcraft-core's `src/work/excel/pick.ts`), the shell opens
  the system's dialog offering that extension only and answers on its stdin with `pick id=… path=<base64>` or
  `pick id=… cancel` (`src-tauri/src/pick.rs`). One dialog at a time; a path is never logged.
- **The archives' passwords** (lexcraft-core's `2026-12-17-desktop-export-all-design`, `src-tauri/src/archive.rs`): after
  an export the lawyer asked to keep, `LEXCRAFT_ARCHIVE_PASSWORD name=<base64> secret=<base64>`; the shell keeps it as an
  item of its own, service «LexCraft — archivi esportati», account the file's name (a trial build: beside its own
  `LEXCRAFT_KEY_SERVICE`). The wipe never removes it. An archive of the same name opened for «Importa tutto» is answered
  `pick id=… path=… saved=<base64>`. Neither the line nor the password is ever logged (`Request`'s `Debug` hides it).
- **Pins are exact**: crates, npm packages, the Rust toolchain (`rust-toolchain.toml`), Node's binary, CI actions
  by full commit SHA. A version younger than two weeks waits.
- **No client data, no signing material** in the repository. macOS signing and notarization (Developer ID, brought
  forward from M5 by Luca on 15 December 2026) run in the release workflow's `apple` job, with the secrets of the
  `apple` environment: `docs/plans/updater.md` §2a.
- **Git flow** as in lexcraft-core: branch from `develop`, a pull request into `develop`, merged with a merge
  commit at green CI; `main` holds releases. A pull request into `develop` is tried on Windows alone; macOS runs on
  `develop` after the merge and on the pull request into `main`: look at `develop`'s run after merging.
