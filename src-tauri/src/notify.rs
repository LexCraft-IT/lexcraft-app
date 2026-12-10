//! The local server's notices (lexcraft-core, Work in three levels): one stdout line,
//! `LEXCRAFT_NOTIFY count=<n> text=<base64>`, whose text carries no client's name. The shell shows it as a system
//! notification. The line is read strictly: anything else, or anything too long, is ignored.

/// The most characters a notification shows; a longer text is cut, with «…».
pub const MAX_CHARS: usize = 200;
/// The most base64 characters read (4 KiB of text): a longer line is not a notice. A text that fits is cut to
/// MAX_CHARS after decoding, so a long notice is shortened, never dropped.
const MAX_BASE64: usize = 5464;

#[derive(Debug, PartialEq, Eq)]
pub struct Notice {
    pub count: u32,
    pub text: String,
}

pub fn parse_notify(line: &str) -> Option<Notice> {
    let rest = line.strip_suffix('\r').unwrap_or(line).strip_prefix("LEXCRAFT_NOTIFY count=")?;
    let (count, text) = rest.split_once(" text=")?;
    if count.is_empty() || count.len() > 6 || !count.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let count: u32 = count.parse().ok()?;
    if text.is_empty() || text.len() > MAX_BASE64 {
        return None;
    }
    let bytes = decode_base64(text)?;
    let decoded = String::from_utf8(bytes).ok()?;
    let clean: String = decoded.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.is_empty() {
        return None;
    }
    let text = if clean.chars().count() > MAX_CHARS {
        format!("{}…", clean.chars().take(MAX_CHARS - 1).collect::<String>())
    } else {
        clean
    };
    Some(Notice { count, text })
}

/// Standard base64 with padding, strictly: a length that is a multiple of 4, padding only at the end.
pub(crate) fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    if bytes.len() % 4 != 0 {
        return None;
    }
    let value = |b: u8| -> Option<u32> {
        Some(match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for (i, chunk) in bytes.chunks(4).enumerate() {
        let last = i == bytes.len() / 4 - 1;
        let pad = chunk.iter().rev().take_while(|&&b| b == b'=').count();
        if pad > 2 || (pad > 0 && !last) {
            return None;
        }
        let mut n = 0u32;
        for &b in &chunk[..4 - pad] {
            n = (n << 6) | value(b)?;
        }
        n <<= 6 * pad as u32;
        let full = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
        out.extend_from_slice(&full[..3 - pad]);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_well_formed_notice() {
        // «2 scadenze domani» in base64
        assert_eq!(
            parse_notify("LEXCRAFT_NOTIFY count=2 text=MiBzY2FkZW56ZSBkb21hbmk="),
            Some(Notice { count: 2, text: "2 scadenze domani".into() })
        );
        assert_eq!(parse_notify("LEXCRAFT_NOTIFY count=1 text=w6g=\r").unwrap().text, "è");
    }

    /// The very line lexcraft-core writes (`noticeLine(3, …)` in apps/server/src/work/notice.ts, core #792, and its
    /// test «the line for the shell»): the shell reads what the core writes.
    #[test]
    fn reads_the_line_the_core_writes() {
        assert_eq!(
            parse_notify("LEXCRAFT_NOTIFY count=3 text=MiBzY2FkZW56ZSBvZ2dpLCAxIHVkaWVuemEgZG9tYW5pIOKAlCDDqCBwacO5"),
            Some(Notice { count: 3, text: "2 scadenze oggi, 1 udienza domani — è più".into() })
        );
        // With the newline the core ends it with, as the stdout reader may hand it over.
        assert_eq!(parse_notify("LEXCRAFT_NOTIFY count=3 text=MiBzY2FkZW56ZSBvZ2dpLCAxIHVkaWVuemEgZG9tYW5pIOKAlCDDqCBwacO5\n".trim_end_matches('\n')).unwrap().count, 3);
    }

    #[test]
    fn ignores_anything_malformed() {
        for line in [
            "LEXCRAFT_NOTIFY count=2",
            "LEXCRAFT_NOTIFY count= text=YQ==",
            "LEXCRAFT_NOTIFY count=-1 text=YQ==",
            "LEXCRAFT_NOTIFY count=1234567 text=YQ==",
            "LEXCRAFT_NOTIFY count=2 text=YQ",
            "LEXCRAFT_NOTIFY count=2 text=Y Q==",
            "LEXCRAFT_NOTIFY count=2 text=YQ==YQ==",
            "LEXCRAFT_NOTIFY count=2 text=/w==",
            "LEXCRAFT_NOTIFY count=2 text=ICAg",
            "lexcraft_notify count=2 text=YQ==",
            " LEXCRAFT_NOTIFY count=2 text=YQ==",
            "LEXCRAFT_NOTIFY count=2 text=YQ== extra",
        ] {
            assert_eq!(parse_notify(line), None, "{line}");
        }
        assert_eq!(parse_notify(&format!("LEXCRAFT_NOTIFY count=1 text={}", "QUFB".repeat(1400))), None);
    }

    #[test]
    fn cuts_long_text_and_blanks_control_characters() {
        let long = "QUFB".repeat(1000); // 3000 × «A», within the line's limit: cut, not dropped
        let notice = parse_notify(&format!("LEXCRAFT_NOTIFY count=1 text={long}")).unwrap();
        assert_eq!(notice.text.chars().count(), MAX_CHARS);
        assert!(notice.text.ends_with('…'));
        // «a\nb\u{7}c»
        assert_eq!(parse_notify("LEXCRAFT_NOTIFY count=1 text=YQpiB2M=").unwrap().text, "a b c");
    }
}
