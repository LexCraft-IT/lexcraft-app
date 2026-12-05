# LexCraft for the desktop

The desktop app of LexCraft, for macOS (Apple Silicon) and Windows (x64).

- **Where the data live.** The lawyer's Work stays on the computer, in one encrypted file.
- **How it is built.** The app runs [lexcraft-core](https://github.com/LexCraft-IT/lexcraft-core)'s local server and shows [lexcraft-web](https://github.com/LexCraft-IT/lexcraft-web) in its window. This repository holds only the shell (Tauri) that joins them.
- **Status.** Work in progress (M2), see [`docs/plans/m2-shell.md`](docs/plans/m2-shell.md). Internal builds go to the owners only and are unsigned (G-655).

The code is licensed under the [Mozilla Public License 2.0](LICENSE). The LexCraft name, logo and
icon (the files in `src-tauri/icons/`, see its `NOTICE`) are all rights reserved, as in lexcraft-web.
