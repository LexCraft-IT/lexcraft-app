//! The password of an archive of «Esporta tutto», kept in the system's keychain when the lawyer asks (lexcraft-core's
//! `2026-12-17-desktop-export-all-design`, «Saved in the keychain, if the lawyer wants»).
//!
//! - After writing an archive the lawyer asked to keep, the server writes one line on stdout:
//!   `LEXCRAFT_ARCHIVE_PASSWORD name=<base64 of the UTF-8 file name> secret=<base64 of the UTF-8 password>`. The shell keeps
//!   the password as an item of its own: service «LexCraft — archivi esportati», account the file's name, which the lawyer
//!   sees in Keychain Access or Credential Manager. Nothing logs the line or the password.
//! - «Cancella i dati di questo computer» does not remove it (`wipe.rs` removes only the app's own service): it is the key
//!   to an archive kept elsewhere, not data of this computer.
//! - «Importa tutto» on this computer: when the lawyer opens an archive of the same file name, the shell sends the
//!   password with the path (`pick.rs`, ` saved=`); the page never reads it back.

use keyring_core::Entry;

const PREFIX: &str = "LEXCRAFT_ARCHIVE_PASSWORD name=";
/// The keychain service of the archives' passwords.
pub const SERVICE: &str = "LexCraft — archivi esportati";
const MAX_NAME: usize = 255;
/// The core takes a password of up to 4096 characters; in UTF-8 that is up to four times as many bytes.
const MAX_SECRET: usize = 4096;

/// The characters of the base64 of `bytes` bytes, with padding.
const fn base64_len(bytes: usize) -> usize {
    bytes.div_ceil(3) * 4
}

/// A password to keep. Its `Debug` never shows the password.
#[derive(Clone, PartialEq, Eq)]
pub struct Request {
    pub name: String,
    pub secret: String,
}

impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Request").field("name", &self.name).field("secret", &"…").finish()
    }
}

/// The request of the server's line, or None for any other line.
pub fn parse_line(line: &str) -> Option<Request> {
    let rest = line.strip_suffix('\r').unwrap_or(line).strip_prefix(PREFIX)?;
    let (name, secret) = rest.split_once(" secret=")?;
    if name.len() > base64_len(MAX_NAME * 4) || secret.len() > base64_len(MAX_SECRET * 4) {
        return None;
    }
    let name = String::from_utf8(crate::notify::decode_base64(name)?).ok()?;
    let secret = String::from_utf8(crate::notify::decode_base64(secret)?).ok()?;
    let plain = name.chars().count() <= MAX_NAME
        && name.len() > ".zip".len()
        && name.ends_with(".zip")
        && !name.starts_with('.')
        && !name.chars().any(|c| c.is_control() || matches!(c, '/' | '\\' | ':'));
    (plain && !secret.is_empty() && secret.chars().count() <= MAX_SECRET).then_some(Request { name, secret })
}

/// The service of the archives' items: a development build that names a keychain service of its own
/// (LEXCRAFT_KEY_SERVICE) keeps them beside it, never among the computer's own; a release build never reads it.
pub fn service_name() -> String {
    if cfg!(debug_assertions) {
        if let Ok(name) = std::env::var("LEXCRAFT_KEY_SERVICE") {
            return format!("{name} — archivi esportati");
        }
    }
    SERVICE.to_owned()
}

/// The keychain item of an archive of that file name.
pub fn entry(name: &str) -> Option<Entry> {
    crate::key::entry(&service_name(), name).ok()
}

/// Keeps the password. The core names an archive with its day and time (`LexCraft-tutto-2026-12-18-1605.zip`), so two
/// archives share an item only when the lawyer gave them one name; then the last one's password is kept.
pub fn save(entry: &Entry, request: &Request) -> bool {
    entry.set_password(&request.secret).is_ok()
}

/// The password kept for an archive of that name, if any.
pub fn saved(entry: &Entry) -> Option<String> {
    entry.get_password().ok().filter(|secret| !secret.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use keyring_core::api::CredentialStoreApi;

    fn b64(text: &str) -> String {
        let mut out = crate::key::base64url(text.as_bytes()).replace('-', "+").replace('_', "/");
        while out.len() % 4 != 0 {
            out.push('=');
        }
        out
    }

    fn line(name: &str, secret: &str) -> String {
        format!("LEXCRAFT_ARCHIVE_PASSWORD name={} secret={}", b64(name), b64(secret))
    }

    #[test]
    fn reads_the_line_the_core_writes() {
        // lexcraft-core's `keychainLine('LexCraft-tutto-2026-12-18.zip', 'àèì frase')`, byte for byte.
        let core = "LEXCRAFT_ARCHIVE_PASSWORD name=TGV4Q3JhZnQtdHV0dG8tMjAyNi0xMi0xOC56aXA= secret=w6DDqMOsIGZyYXNl";
        assert_eq!(parse_line(core), Some(Request { name: "LexCraft-tutto-2026-12-18.zip".into(), secret: "àèì frase".into() }));
        assert_eq!(parse_line(&format!("{core}\r")).map(|r| r.name), Some("LexCraft-tutto-2026-12-18.zip".into()));
    }

    #[test]
    fn ignores_anything_else() {
        for bad in [
            line("../a.zip", "frase"),
            line("a/b.zip", "frase"),
            line("C:a.zip", "frase"),
            line("a.xlsx", "frase"),
            line(".zip", "frase"),
            line("a.ZIP", "frase"),
            line("a\n.zip", "frase"),
            line("a.zip", ""),
            format!("LEXCRAFT_ARCHIVE_PASSWORD name={} secret=%%", b64("a.zip")),
            format!("LEXCRAFT_ARCHIVE_PASSWORD name={}", b64("a.zip")),
            format!(" {}", line("a.zip", "frase")),
            format!("LEXCRAFT_ARCHIVE_PASSWORD secret={} name={}", b64("frase"), b64("a.zip")),
        ] {
            assert_eq!(parse_line(&bad), None, "{bad}");
        }
    }

    #[test]
    fn takes_the_longest_password_the_core_takes() {
        let long = "è".repeat(MAX_SECRET);
        assert_eq!(parse_line(&line("a.zip", &long)).map(|r| r.secret.chars().count()), Some(MAX_SECRET));
        assert_eq!(parse_line(&line("a.zip", &"è".repeat(MAX_SECRET + 1))), None);
    }

    #[test]
    fn never_shows_the_password() {
        let request = parse_line(&line("a.zip", "segretissima")).unwrap();
        assert!(!format!("{request:?}").contains("segretissima"));
    }

    #[test]
    fn keeps_and_gives_back_the_password_on_its_own_item() {
        let store = keyring_core::mock::Store::new().unwrap();
        let entry = store.build(SERVICE, "LexCraft-tutto-2026-12-18.zip", None).unwrap();
        assert_eq!(saved(&entry), None);
        let request = parse_line(&line("LexCraft-tutto-2026-12-18.zip", "una frase di prova")).unwrap();
        assert!(save(&entry, &request));
        assert_eq!(saved(&entry), Some("una frase di prova".into()));
        assert!(save(&entry, &Request { secret: "un'altra frase".into(), ..request }));
        assert_eq!(saved(&entry), Some("un'altra frase".into()));
    }

    #[test]
    fn a_trial_build_keeps_them_beside_its_own_service() {
        // Only the release name is checked here: the environment is the process's, shared by the tests.
        assert_eq!(SERVICE, "LexCraft — archivi esportati");
        assert_ne!(SERVICE, crate::key::SERVICE);
    }
}
