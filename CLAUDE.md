# CLAUDE.md

LexCraft for the desktop (G-612, G-615): the shell that runs lexcraft-core's local server on the lawyer's encrypted
file and shows lexcraft-web in its window. Code, comments, commits and docs are English; the app's words are Italian.
The people who develop here are lawyers first: say plainly when a change carries a security risk.

## Where things are

| Path | What |
|---|---|
| `src-tauri/` | the Rust shell (Tauri, pinned exactly in `Cargo.toml` and `Cargo.lock`); `oauth.rs` and `online.rs` are the sign-in to LexCraft online |
| `src-tauri/capabilities/` | what each window may call; reviewed by CODEOWNERS |
| `ui/` | the shell's own starting page («si sta avviando»), nothing else |
| `scripts/tests/` | `npm test`: the configuration's security invariants |
| `core/`, `web/` | submodules: lexcraft-core and lexcraft-web, shallow, at a release tag (core v1.78.0, web v1.78.0); `scripts/check-pins.mjs` |
| `scripts/fetch-node.mjs` | Node's official binary per target triple, its SHA-256 pinned in the script, into `src-tauri/binaries/` |
| `scripts/build-resources.mjs` | the core's `build:local` and the web's build, into `src-tauri/resources/` |
| `docs/plans/m2-shell.md` | the plan of M2 and the shell's contract with lexcraft-core's local server |
| `docs/releases/` | the users' note of each version, in Italian: the owners put it on the GitHub release once the workflow has published it (`gh release edit vX.Y.Z --notes-file docs/releases/X.Y.Z.md`) |
| `src-tauri/src/updater.rs`, `.github/workflows/release.yml`, `scripts/updater-manifest.mjs`, `scripts/verify-update.mjs` | automatic updates (G-673): `docs/plans/updater.md` |

The server and the web are never written here: they come from lexcraft-core and lexcraft-web at a release tag.

## Commands

```bash
git submodule update --init                            # core/ and web/ at their pins (not recursive)
npm ci && npm test                                     # the configuration's invariants
node scripts/check-pins.mjs && node scripts/fetch-node.mjs && node scripts/build-resources.mjs
cargo test --locked --manifest-path src-tauri/Cargo.toml
npx tauri dev                                          # the window, on this computer
```

## Rules

- **The page at `http://127.0.0.1` gets no capability**: no IPC, no plugin, nothing under `remote`.
  `scripts/tests/capabilities.test.mjs` fails otherwise. The window never navigates off the local server's exact
  origin, and external links open in the system browser (lexcraft-core's spec §6: cookies ignore ports).
- **Updates (G-673)** exist only in a build of the release workflow (`LEXCRAFT_UPDATES=1`), on a tag from `main`.
  The updater's private key is a secret of the GitHub environment `updater`; only its public key is in
  `tauri.conf.json`. Nothing is installed without the lawyer's click. `scripts/tests/updater.test.mjs` holds the
  configuration and the workflow to `docs/plans/updater.md`.
- **Secrets.** The database key lives in the system's keychain (macOS) or Credential Manager (Windows) and is
  written only to the local server's stdin, with the launch secret. Never to a file, a log or the environment.
- **The online account (G-659)** reaches the public sources only; practice data never goes through it. It exists only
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
  The server is started without `NODE_TLS_REJECT_UNAUTHORIZED`, `NODE_EXTRA_CA_CERTS`, `NODE_OPTIONS` and
  `NODE_USE_ENV_PROXY` (`sidecar::NODE_TLS_VARIABLES`): the token must not travel through a weakened TLS. The
  contract with the core's server is lexcraft-core's spec `2026-12-03-desktop-sources-token-design`.
- **Files the lawyer chooses (Excel)**: the page never names a path. The server writes `LEXCRAFT_PICK id=… mode=<save|open>
  name=… ext=xlsx` (lexcraft-core's `src/work/excel/pick.ts`), the shell opens the system's dialog and answers on its stdin
  with `pick id=… path=<base64>` or `pick id=… cancel` (`src-tauri/src/pick.rs`). One dialog at a time; a path is never
  logged.
- **Pins are exact**: crates, npm packages, the Rust toolchain (`rust-toolchain.toml`), Node's binary, CI actions
  by full commit SHA. A version younger than two weeks waits.
- **No client data, no signing material** in the repository. Signing arrives with M5 (G-655).
- **Git flow** as in lexcraft-core: branch from `develop`, a pull request into `develop`, merged with a merge
  commit at green CI; `main` holds releases.
