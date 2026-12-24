<p align="center">
  <a href="https://github.com/LexCraft-IT">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/LexCraft-IT/.github/main/profile/assets/logo-scuro.svg">
      <img src="https://raw.githubusercontent.com/LexCraft-IT/.github/main/profile/assets/logo-chiaro.svg" alt="LexCraft" width="320">
    </picture>
  </a>
</p>

<h1 align="center">lexcraft-app</h1>

<p align="center">L’app per Mac e Windows</p>

<p align="center">
  <a href="https://github.com/LexCraft-IT/lexcraft-app/releases/latest/download/LexCraft_aarch64.dmg"><strong>Scarica per Mac</strong></a> ·
  <a href="https://github.com/LexCraft-IT/lexcraft-app/releases/latest/download/LexCraft_x64-setup.exe"><strong>Scarica per Windows</strong></a> ·
  <a href="https://github.com/LexCraft-IT/lexcraft-app/releases">Tutte le versioni</a> ·
  <a href="#for-developers">For developers</a>
</p>

LexCraft tiene lo studio legale sul tuo computer: pratiche, agenda, documenti e contabilità. Legge norme e sentenze dalle fonti pubbliche e si collega all’IA che usi già.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/LexCraft-IT/.github/main/profile/assets/analizza-scuro.webp">
  <img src="https://raw.githubusercontent.com/LexCraft-IT/.github/main/profile/assets/analizza-chiaro.webp" alt="Una diffida aperta in LexCraft: le norme citate sono collegate alla fonte. I nomi sono inventati">
</picture>

## Prima di installarla

| | Mac | Windows |
|---|---|---|
| **Serve** | Chip Apple (M1 o successivi), macOS 12 o successivo | Windows 10 o 11 a 64 bit |
| **Firma** | Firmata e notarizzata da Apple | Non ancora firmata: se compare «Windows ha protetto il PC», premi **Ulteriori informazioni**, poi **Esegui comunque** |
| **Installazione** | Apri il `.dmg` e trascina LexCraft in Applicazioni | Apri il `.exe`: non servono i permessi di amministratore |

L’app è in versione beta: fai spesso una copia con «Esporta tutto». Le novità di ogni versione, con i limiti noti, sono nella [pagina dei rilasci](https://github.com/LexCraft-IT/lexcraft-app/releases).

## Dove stanno i tuoi dati

- Le pratiche dei clienti restano sul tuo computer e non passano dal server di LexCraft.
- Il database e i documenti sono **cifrati**. La chiave del database sta nel portachiavi del Mac o in Gestione credenziali di Windows.
- La cartella delle pratiche, che leggono anche le app di IA, è **in chiaro**. L’app te lo dice quando la scegli e controlla se il disco è cifrato.
- L’account online è facoltativo e serve per le fonti e la comunità, mai per le pratiche.
- Se colleghi un’IA, ciò che legge va al suo fornitore, testo dei documenti compreso, a meno che non giri sul tuo computer. Il collegamento lo confermi tu.

L’[informativa privacy](https://app.lexcraft.it/privacy) spiega il resto.

## Serve aiuto?

[Apri una segnalazione](https://github.com/LexCraft-IT/lexcraft-app/issues/new/choose) senza dati di clienti: è pubblica. Per una vulnerabilità usa il [canale privato](https://github.com/LexCraft-IT/.github/blob/main/SECURITY.md).

## For developers

This repository holds only the shell ([Tauri](https://tauri.app)). It runs [lexcraft-core](https://github.com/LexCraft-IT/lexcraft-core)’s local server and shows [lexcraft-web](https://github.com/LexCraft-IT/lexcraft-web) in its window. Both, with [lexcraft-mcp](https://github.com/LexCraft-IT/lexcraft-mcp) and [mcp-legal-it](https://github.com/LexCraft-IT/mcp-legal-it), are submodules at a release tag and are never edited here.

```bash
git clone https://github.com/LexCraft-IT/lexcraft-app.git && cd lexcraft-app
git submodule update --init            # core/, mcp/, web/ and legal-it/ at their pins (not recursive)
npm ci && npm test                     # the configuration's security invariants
node scripts/check-pins.mjs && node scripts/fetch-node.mjs && node scripts/fetch-python.mjs && node scripts/build-resources.mjs
cargo test --locked --manifest-path src-tauri/Cargo.toml
npx tauri dev                          # the window, on this computer
```

| Where | What |
|---|---|
| [`src-tauri/`](src-tauri) | the Rust shell |
| [`ui/`](ui) | the starting page, nothing else |
| [`scripts/`](scripts) | the build, the pins, the end-to-end flows |
| [`docs/plans/`](docs/plans) | the shell’s plan and the updater’s design |
| [`docs/releases/`](docs/releases) | each version’s note for users, in Italian |
| [`CLAUDE.md`](CLAUDE.md) | the rules of the repository |

The release workflow signs the macOS build with a Developer ID and notarizes it. The Windows installer carries no code signature; the update archives of both are signed for the updater ([`docs/plans/updater.md`](docs/plans/updater.md)).

## Contributing

Errors and ideas are welcome, in Italian or English: [open an issue](https://github.com/LexCraft-IT/lexcraft-app/issues/new/choose) or write in the [Discussions](https://github.com/LexCraft-IT/.github/discussions). Never post client data. Before writing code, read [how to contribute](https://github.com/LexCraft-IT/.github/blob/main/CONTRIBUTING.md); report a vulnerability [in private](https://github.com/LexCraft-IT/.github/blob/main/SECURITY.md).

## Licence

The code is licensed under the [Mozilla Public License 2.0](LICENSE). The LexCraft name, logo and icon (the files in `src-tauri/icons/`, see its [`NOTICE`](src-tauri/icons/NOTICE)) are all rights reserved.
