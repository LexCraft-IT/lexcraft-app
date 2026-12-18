//! The page's part in connecting the app to a LexCraft online account (T201; lexcraft-core's spec
//! `2026-12-17-desktop-connect-online-account-design`): three lines of the local server, each the lawyer's click.
//!
//! - `LEXCRAFT_SIGN_OUT`: sign out of LexCraft online only; the local profile and its practices stay;
//! - `LEXCRAFT_SOURCES_CHOOSE`: open «Fonti e dati…»;
//! - `LEXCRAFT_SOURCES_CLEAR`: stop the scrapers and remove the local sources' data (never the program, which is inside
//!   the signed app); the server sends it only while the sources are read online.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Line {
    SignOut,
    ChooseSources,
    ClearSources,
}

/// One of the three lines, exactly; None for any other.
pub fn parse_line(line: &str) -> Option<Line> {
    match line.strip_suffix('\r').unwrap_or(line) {
        "LEXCRAFT_SIGN_OUT" => Some(Line::SignOut),
        "LEXCRAFT_SOURCES_CHOOSE" => Some(Line::ChooseSources),
        "LEXCRAFT_SOURCES_CLEAR" => Some(Line::ClearSources),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_its_three_lines_exactly() {
        assert_eq!(parse_line("LEXCRAFT_SIGN_OUT"), Some(Line::SignOut));
        assert_eq!(parse_line("LEXCRAFT_SOURCES_CHOOSE\r"), Some(Line::ChooseSources));
        assert_eq!(parse_line("LEXCRAFT_SOURCES_CLEAR"), Some(Line::ClearSources));
        for odd in ["LEXCRAFT_SIGN_OUT now", " LEXCRAFT_SIGN_OUT", "LEXCRAFT_SIGN_OUTX", "LEXCRAFT_WIPE folders=0", "LEXCRAFT_SOURCES_SETTINGS mode=online"] {
            assert_eq!(parse_line(odd), None, "{odd}");
        }
    }
}
