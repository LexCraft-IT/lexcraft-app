//! The page's part in connecting the app to a LexCraft online account (T201; lexcraft-core's spec
//! `2026-12-17-desktop-connect-online-account-design`): three lines of the local server, each the lawyer's click;
//! and two more of the same kind, of the calculators' page and of «Informazioni».
//!
//! - `LEXCRAFT_SIGN_OUT`: sign out of LexCraft online only; the local profile and its practices stay;
//! - `LEXCRAFT_SOURCES_CHOOSE`: open «Fonti e dati…»;
//! - `LEXCRAFT_SOURCES_CLEAR`: stop the scrapers and remove the local sources' data (never the program, which is inside
//!   the signed app); the server sends it only while the sources are read online;
//! - `LEXCRAFT_CALCULATORS_OPEN` (spec `2026-12-21-app-calculators-design` §4.1): show the folder of the files the
//!   calculators wrote. The line names no path: the folder is the shell's own (`CALCULATORS_FOLDER` in the data folder);
//! - `LEXCRAFT_UPDATES_CHECK`: «Cerca aggiornamenti» (`updater::check_now`). It names no version and no address, and
//!   installs nothing: the answer, and «Riavvia ora», are in the shell's own dialogs.

/// lexcraft-core's `src/local/calculators/files.ts` makes it, for the user alone.
pub const CALCULATORS_FOLDER: &str = "calcolatori";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Line {
    SignOut,
    ChooseSources,
    ClearSources,
    OpenCalculators,
    CheckUpdates,
}

/// One of the five lines, exactly; None for any other.
pub fn parse_line(line: &str) -> Option<Line> {
    match line.strip_suffix('\r').unwrap_or(line) {
        "LEXCRAFT_SIGN_OUT" => Some(Line::SignOut),
        "LEXCRAFT_SOURCES_CHOOSE" => Some(Line::ChooseSources),
        "LEXCRAFT_SOURCES_CLEAR" => Some(Line::ClearSources),
        "LEXCRAFT_CALCULATORS_OPEN" => Some(Line::OpenCalculators),
        "LEXCRAFT_UPDATES_CHECK" => Some(Line::CheckUpdates),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_its_five_lines_exactly() {
        assert_eq!(parse_line("LEXCRAFT_SIGN_OUT"), Some(Line::SignOut));
        assert_eq!(parse_line("LEXCRAFT_SOURCES_CHOOSE\r"), Some(Line::ChooseSources));
        assert_eq!(parse_line("LEXCRAFT_SOURCES_CLEAR"), Some(Line::ClearSources));
        assert_eq!(parse_line("LEXCRAFT_CALCULATORS_OPEN\r"), Some(Line::OpenCalculators));
        assert_eq!(parse_line("LEXCRAFT_UPDATES_CHECK"), Some(Line::CheckUpdates));
        for odd in ["LEXCRAFT_UPDATES_CHECK version=9.9.9", "LEXCRAFT_UPDATES_CHECK url=https://example.org", "LEXCRAFT_CALCULATORS_OPEN path=/", "LEXCRAFT_SIGN_OUT now", " LEXCRAFT_SIGN_OUT", "LEXCRAFT_SIGN_OUTX", "LEXCRAFT_WIPE folders=0", "LEXCRAFT_SOURCES_SETTINGS mode=online"] {
            assert_eq!(parse_line(odd), None, "{odd}");
        }
    }
}
