// The release workflow's check (G-673, docs/plans/updater.md §2): each update archive's signature against the public
// key in tauri.conf.json, with the crate the updater itself uses, and the version the signature was made for against
// the release's. The CLI only warns when the private key does not match the public one; this fails.
//
//   cargo run --example verify_update -- <tauri.conf.json> <version> <archive> [<archive>…]
//
// Each archive's signature is read from `<archive>.sig`. Exit 0 only if every one verifies.
use base64::Engine;
use minisign_verify::{PublicKey, Signature};

fn decode(b64: &str) -> Result<String, String> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64.trim()).map_err(|e| format!("not base64: {e}"))?;
    String::from_utf8(bytes).map_err(|_| "not UTF-8".to_string())
}

fn check(public_key: &PublicKey, version: &str, archive: &str) -> Result<(), String> {
    let data = std::fs::read(archive).map_err(|e| format!("cannot read: {e}"))?;
    let sig_text = std::fs::read_to_string(format!("{archive}.sig")).map_err(|e| format!("cannot read the .sig: {e}"))?;
    let signature = Signature::decode(&decode(&sig_text)?).map_err(|e| format!("not a signature: {e}"))?;
    public_key.verify(&data, &signature, true).map_err(|e| format!("does not verify: {e}"))?;
    let signed = signature
        .trusted_comment()
        .split('\t')
        .find_map(|field| field.strip_prefix("version:"))
        .ok_or("the signature names no version")?;
    if signed != version {
        return Err(format!("signed for {signed}, released as {version}"));
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 3 {
        eprintln!("usage: verify_update <tauri.conf.json> <version> <archive>…");
        std::process::exit(2);
    }
    let config: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&args[0]).expect("read the config"))
        .expect("the config is JSON");
    let pubkey = config["plugins"]["updater"]["pubkey"].as_str().unwrap_or_default();
    if pubkey.is_empty() {
        eprintln!("NOT OK: tauri.conf.json has no updater public key");
        std::process::exit(1);
    }
    let public_key = decode(pubkey).and_then(|text| PublicKey::decode(&text).map_err(|e| format!("not a public key: {e}")));
    let public_key = match public_key {
        Ok(key) => key,
        Err(why) => {
            eprintln!("NOT OK: the public key: {why}");
            std::process::exit(1);
        }
    };
    let mut failed = false;
    for archive in &args[2..] {
        match check(&public_key, &args[1], archive) {
            Ok(()) => println!("ok {archive}"),
            Err(why) => {
                eprintln!("NOT OK {archive}: {why}");
                failed = true;
            }
        }
    }
    std::process::exit(i32::from(failed));
}
