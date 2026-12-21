# LexCraft for the desktop

The desktop app of LexCraft, for macOS (Apple Silicon) and Windows (x64).

- **Where the data live.** The lawyer's Work stays on the computer: the database and the practices' documents are encrypted. The practices' folder (chosen at first start, changed from Impostazioni) holds their files unencrypted: the app says so at each choice and checks whether the disk is encrypted.
- **How it is built.** The app runs [lexcraft-core](https://github.com/LexCraft-IT/lexcraft-core)'s local server and shows [lexcraft-web](https://github.com/LexCraft-IT/lexcraft-web) in its window. This repository holds only the shell (Tauri) that joins them.
- **Status.** The version is in `src-tauri/tauri.conf.json`; each release's note for users is in [`docs/releases/`](docs/releases/). The release workflow signs the macOS build with a Developer ID and notarizes it; the Windows installer carries no code signature (the update archives of both are signed for the updater, `docs/plans/updater.md`). The shell's plan: [`docs/plans/m2-shell.md`](docs/plans/m2-shell.md).

The code is licensed under the [Mozilla Public License 2.0](LICENSE). The LexCraft name, logo and
icon (the files in `src-tauri/icons/`, see its `NOTICE`) are all rights reserved, as in lexcraft-web.
