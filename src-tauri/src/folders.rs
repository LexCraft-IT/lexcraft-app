//! The practices' folder (G-629): where the local server keeps a practice's files as plain folders, passed to it as
//! LEXCRAFT_FOLDER_DIR. Without it, folders stay off. The lawyer chooses it at first start (default Documents/LexCraft)
//! and can change it from Impostazioni; each choice shows a plain warning: the folder is not encrypted, and an AI agent
//! that reads it sends what it reads to its provider. Disk encryption is recommended and checked.

use std::path::{Path, PathBuf};

/// The setting, in the app's config folder: the chosen folder, or that the lawyer has not chosen yet.
pub fn load(config_dir: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(config_dir.join("practice-folder.json")).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value["folder"].as_str().map(PathBuf::from).filter(|p| p.is_absolute())
}

pub fn save(config_dir: &Path, folder: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(config_dir)?;
    let value = serde_json::json!({ "folder": folder.to_string_lossy() });
    std::fs::write(config_dir.join("practice-folder.json"), value.to_string())
}

/// Whether the disk that holds a folder is encrypted (FileVault, BitLocker), as far as the system says without
/// administrator rights.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Encryption {
    On,
    Off,
    Unknown,
}

#[cfg(target_os = "macos")]
pub fn disk_encryption(_folder: &Path) -> Encryption {
    // FileVault covers the startup volume, where the user's folders live.
    std::process::Command::new("/usr/bin/fdesetup")
        .arg("status")
        .output()
        .map(|out| parse_fdesetup(&String::from_utf8_lossy(&out.stdout)))
        .unwrap_or(Encryption::Unknown)
}

#[cfg(windows)]
pub fn disk_encryption(folder: &Path) -> Encryption {
    use std::os::windows::process::CommandExt;
    // The volume's BitLocker property, which the shell reads without administrator rights.
    let drive: String = folder.to_string_lossy().chars().take(2).collect();
    if drive.len() != 2 || !drive.ends_with(':') || !drive.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
        return Encryption::Unknown;
    }
    let script = format!("(New-Object -ComObject Shell.Application).NameSpace('{drive}').Self.ExtendedProperty('System.Volume.BitLockerProtection')");
    std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .creation_flags(0x0800_0000)
        .output()
        .map(|out| parse_bitlocker(&String::from_utf8_lossy(&out.stdout)))
        .unwrap_or(Encryption::Unknown)
}

#[cfg(not(any(target_os = "macos", windows)))]
pub fn disk_encryption(_folder: &Path) -> Encryption {
    Encryption::Unknown
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn parse_fdesetup(output: &str) -> Encryption {
    if output.contains("FileVault is On") {
        Encryption::On
    } else if output.contains("FileVault is Off") {
        Encryption::Off
    } else {
        Encryption::Unknown
    }
}

/// System.Volume.BitLockerProtection: 1 on, 3 encrypting; 2 off, 4 decrypting, 5 suspended; anything else unknown.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn parse_bitlocker(output: &str) -> Encryption {
    match output.trim() {
        "1" | "3" => Encryption::On,
        "2" | "4" | "5" => Encryption::Off,
        _ => Encryption::Unknown,
    }
}

/// The warning shown at each choice of the folder.
pub fn warning(folder: &Path, encryption: Encryption) -> String {
    let (name, how) = if cfg!(windows) {
        ("BitLocker", "Impostazioni di Windows → Privacy e sicurezza → Crittografia dispositivo (o BitLocker)")
    } else {
        ("FileVault", "Impostazioni di Sistema → Privacy e sicurezza → FileVault")
    };
    let state = match encryption {
        Encryption::On => format!("{name} risulta attivo su questo disco: bene."),
        Encryption::Off => format!("{name} risulta NON attivo su questo disco: ti consigliamo di attivarlo ({how})."),
        Encryption::Unknown => format!("Non è stato possibile verificare se {name} è attivo: controllalo ({how})."),
    };
    format!(
        "Le cartelle delle pratiche saranno in:\n{}\n\n\
         Attenzione: questa cartella NON è cifrata. Il database di LexCraft lo è, i file in questa cartella no.\n\n\
         Se un agente di intelligenza artificiale (per esempio un assistente sul computer) legge questa cartella, \
         ciò che legge viene inviato al fornitore di quell'agente.\n\n\
         Ti consigliamo di cifrare il disco. {state}",
        folder.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_setting_round_trips_and_ignores_what_is_not_an_absolute_folder() {
        let dir = std::env::temp_dir().join(format!("lexcraft-folders-test-{}", crate::key::launch_secret().unwrap()));
        assert_eq!(load(&dir), None);
        let folder = std::env::temp_dir().join("Pratiche LexCraft");
        save(&dir, &folder).unwrap();
        assert_eq!(load(&dir), Some(folder));
        std::fs::write(dir.join("practice-folder.json"), r#"{"folder":"relativa"}"#).unwrap();
        assert_eq!(load(&dir), None);
        std::fs::write(dir.join("practice-folder.json"), "non json").unwrap();
        assert_eq!(load(&dir), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_the_systems_answers() {
        assert_eq!(parse_fdesetup("FileVault is On.\n"), Encryption::On);
        assert_eq!(parse_fdesetup("FileVault is Off.\n"), Encryption::Off);
        assert_eq!(parse_fdesetup(""), Encryption::Unknown);
        assert_eq!(parse_bitlocker("1\r\n"), Encryption::On);
        assert_eq!(parse_bitlocker("2"), Encryption::Off);
        assert_eq!(parse_bitlocker("5"), Encryption::Off);
        assert_eq!(parse_bitlocker(""), Encryption::Unknown);
    }

    #[test]
    fn the_warning_says_the_folder_is_not_encrypted_and_what_an_ai_agent_does() {
        let text = warning(Path::new("/Users/x/Documents/LexCraft"), Encryption::Off);
        assert!(text.contains("NON è cifrata"));
        assert!(text.contains("fornitore di quell'agente"));
        assert!(text.contains("NON attivo"));
        assert!(warning(Path::new("/x"), Encryption::On).contains("attivo su questo disco: bene"));
        assert!(warning(Path::new("/x"), Encryption::Unknown).contains("Non è stato possibile verificare"));
    }
}
