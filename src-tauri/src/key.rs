//! The database key and the launch secret (lexcraft-core's spec §3, §6 and §10.2; docs/plans/m2-shell.md, Part 2).
//!
//! The key is 32 random bytes as 64 lower-case hex characters, made on first launch and kept in the login keychain on
//! macOS and in Credential Manager on Windows, with Local persistence there: it never roams with a Windows profile.
//! It is never written to a file, a log or the environment, only to the local server's stdin.
//!
//! A key is never replaced. A value that is not a key, or no key beside a data file that already exists, is an error
//! the app shows: a new key would leave the lawyer's file unreadable for ever.

use keyring_core::{Entry, Error};

/// The keychain item: the app's identifier (G-654) and a fixed account name.
pub const SERVICE: &str = "it.lexcraft.app";
pub const ACCOUNT: &str = "database-key";

#[derive(Debug)]
pub enum KeyError {
    /// The item exists and holds something that is not a key: left as it is.
    Malformed,
    /// No item, but the data file exists: the key that opens it is gone (M4's backups restore it).
    MissingForExistingData,
    Store(Error),
    Random(String),
}

impl From<Error> for KeyError {
    fn from(error: Error) -> Self {
        KeyError::Store(error)
    }
}

impl std::fmt::Display for KeyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KeyError::Malformed => write!(f, "the keychain item {SERVICE} does not hold a database key"),
            KeyError::MissingForExistingData => write!(f, "the data file exists but its key is not in the keychain"),
            KeyError::Store(error) => write!(f, "the keychain: {error}"),
            KeyError::Random(error) => write!(f, "the system's random source: {error}"),
        }
    }
}

/// Makes the system's store the default one: the login keychain, or Credential Manager. Called once at start-up.
pub fn use_system_store() -> Result<(), KeyError> {
    #[cfg(target_os = "macos")]
    keyring_core::set_default_store(apple_native_keyring_store::keychain::Store::new()?);
    #[cfg(target_os = "windows")]
    keyring_core::set_default_store(windows_native_keyring_store::Store::new()?);
    Ok(())
}

/// The keychain entry of the database key.
pub fn key_entry(service: &str) -> Result<Entry, KeyError> {
    entry(service, ACCOUNT)
}

/// A keychain entry of the app, whatever it holds (the database key; the online sign-in's refresh token). On Windows
/// with Local persistence, so that no secret roams with a profile.
pub fn entry(service: &str, account: &str) -> Result<Entry, KeyError> {
    #[cfg(target_os = "windows")]
    {
        let modifiers = std::collections::HashMap::from([("persistence", "Local")]);
        return Ok(Entry::new_with_modifiers(service, account, &modifiers)?);
    }
    #[cfg(not(target_os = "windows"))]
    Ok(Entry::new(service, account)?)
}

/// The keychain service: the app's identifier. A development build may name one of its own (LEXCRAFT_KEY_SERVICE) so
/// that a trial run never touches the computer's own LexCraft items; a release build never reads it.
pub fn service_name() -> String {
    if cfg!(debug_assertions) {
        if let Ok(name) = std::env::var("LEXCRAFT_KEY_SERVICE") {
            return name;
        }
    }
    SERVICE.to_owned()
}

/// The database key: the one kept, or a new one when there is neither a key nor a data file yet.
pub fn database_key(entry: &Entry, data_file_exists: bool) -> Result<String, KeyError> {
    match entry.get_password() {
        Ok(key) if is_key(&key) => Ok(key),
        Ok(_) => Err(KeyError::Malformed),
        Err(Error::NoEntry) if data_file_exists => Err(KeyError::MissingForExistingData),
        Err(Error::NoEntry) => {
            let key = new_key()?;
            entry.set_password(&key)?;
            Ok(key)
        }
        Err(error) => Err(error.into()),
    }
}

/// A new database key (also for tests of the server).
pub fn new_key() -> Result<String, KeyError> {
    Ok(hex(&random_bytes()?))
}

/// A new launch secret: 32 random bytes, base64url without padding (43 characters, the core's `LAUNCH_SECRET`).
pub fn launch_secret() -> Result<String, KeyError> {
    random_urlsafe()
}

/// 32 random bytes as base64url without padding: a launch secret, a PKCE verifier, an OAuth `state`.
pub fn random_urlsafe() -> Result<String, KeyError> {
    Ok(base64url(&random_bytes()?))
}

/// 64 lower-case hex characters, as the core's stdin line requires.
pub fn is_key(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn random_bytes() -> Result<[u8; 32], KeyError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|error| KeyError::Random(error.to_string()))?;
    Ok(bytes)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8) | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..=chunk.len() {
            out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_secrets_have_the_cores_shapes() {
        let key = hex(&random_bytes().unwrap());
        assert!(is_key(&key));
        assert_ne!(key, hex(&random_bytes().unwrap()));
        assert!(!is_key(&key.to_uppercase()));
        assert!(!is_key(&key[1..]));
        let secret = launch_secret().unwrap();
        assert_eq!(secret.len(), 43);
        assert!(secret.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
    }

    #[test]
    fn base64url_matches_known_values() {
        assert_eq!(base64url(b""), "");
        assert_eq!(base64url(b"f"), "Zg");
        assert_eq!(base64url(b"fo"), "Zm8");
        assert_eq!(base64url(b"foo"), "Zm9v");
        assert_eq!(base64url(&[0xfb, 0xff, 0xbf]), "-_-_");
    }

    /// The store's rules, on keyring-core's mock store (each entry its own credential).
    #[test]
    fn a_key_is_made_once_and_never_replaced() {
        keyring_core::set_default_store(keyring_core::mock::Store::new().unwrap());
        // No key and no data: a new key, kept.
        let fresh = Entry::new("test-fresh", ACCOUNT).unwrap();
        let key = database_key(&fresh, false).unwrap();
        assert!(is_key(&key));
        assert_eq!(database_key(&fresh, true).unwrap(), key);
        // No key beside an existing data file: an error, nothing written.
        let lost = Entry::new("test-lost", ACCOUNT).unwrap();
        assert!(matches!(database_key(&lost, true), Err(KeyError::MissingForExistingData)));
        assert!(matches!(lost.get_password(), Err(Error::NoEntry)));
        // Something that is not a key: an error, left as it is.
        let odd = Entry::new("test-odd", ACCOUNT).unwrap();
        odd.set_password("not a key").unwrap();
        assert!(matches!(database_key(&odd, false), Err(KeyError::Malformed)));
        assert_eq!(odd.get_password().unwrap(), "not a key");
        keyring_core::unset_default_store();
    }

    /// The system's own store (login keychain, Credential Manager), with an item of its own, deleted after.
    /// Run by CI with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn the_system_store_keeps_the_key() {
        use_system_store().unwrap();
        let service = format!("{SERVICE}.test-{}", launch_secret().unwrap());
        let entry = key_entry(&service).unwrap();
        let key = database_key(&entry, false).unwrap();
        let again = key_entry(&service).unwrap();
        assert_eq!(database_key(&again, true).unwrap(), key);
        again.delete_credential().unwrap();
        keyring_core::unset_default_store();
    }
}
