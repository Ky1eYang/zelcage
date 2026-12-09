//! Terminal character encoding labels and validation (`v0.2.0`).
//!
//! Pure string validation only (no external crates, no IO, `wasm32-wasip1` safe).

use crate::ValidationError;

/// Default pane encoding passed through with zero transcoding overhead.
pub const DEFAULT_ENCODING: &str = "utf-8";

/// Canonical lowercase WHATWG encoding labels supported by the upstream PTY transcoder.
pub const SUPPORTED_ENCODINGS: &[&str] = &[
    "utf-8",
    "gbk",
    "gb18030",
    "big5",
    "shift_jis",
    "euc-jp",
    "euc-kr",
    "iso-8859-1",
    "iso-8859-2",
    "iso-8859-5",
    "iso-8859-15",
    "windows-1250",
    "windows-1251",
    "windows-1252",
    "koi8-r",
    "koi8-u",
];

/// Normalizes common encoding aliases to canonical lowercase labels and validates support.
pub fn normalize_encoding_label(raw: &str) -> Result<&'static str, ValidationError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 32 {
        return Err(ValidationError::new(
            "encoding",
            "must be 1..=32 ASCII bytes",
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    let mapped = match lower.as_str() {
        "utf8" => "utf-8",
        "gb2312" | "cp936" | "gb_2312" => "gbk",
        "gb-18030" => "gb18030",
        "big-5" | "cp950" => "big5",
        "sjis" | "cp932" | "shift-jis" | "ms932" => "shift_jis",
        "eucjp" => "euc-jp",
        "euckr" | "cp949" => "euc-kr",
        "latin1" | "latin-1" | "iso8859-1" => "iso-8859-1",
        "cp1250" => "windows-1250",
        "cp1251" => "windows-1251",
        "cp1252" => "windows-1252",
        "koi8r" => "koi8-r",
        "koi8u" => "koi8-u",
        other => other,
    };
    SUPPORTED_ENCODINGS
        .iter()
        .copied()
        .find(|&canon| canon == mapped)
        .ok_or_else(|| {
            ValidationError::new(
                "encoding",
                format!(
                    "unsupported encoding `{trimmed}`; expected one of: {}",
                    SUPPORTED_ENCODINGS.join(", ")
                ),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_canonical_and_alias_labels() {
        assert_eq!(normalize_encoding_label("utf-8").unwrap(), "utf-8");
        assert_eq!(normalize_encoding_label(" UTF8 ").unwrap(), "utf-8");
        assert_eq!(normalize_encoding_label("GB2312").unwrap(), "gbk");
        assert_eq!(normalize_encoding_label("cp936").unwrap(), "gbk");
        assert_eq!(normalize_encoding_label("GB-18030").unwrap(), "gb18030");
        assert_eq!(normalize_encoding_label("SJIS").unwrap(), "shift_jis");
        assert_eq!(normalize_encoding_label("Latin-1").unwrap(), "iso-8859-1");
        assert_eq!(normalize_encoding_label("cp1252").unwrap(), "windows-1252");
        assert_eq!(normalize_encoding_label("KOI8R").unwrap(), "koi8-r");
    }

    #[test]
    fn rejects_empty_oversized_and_unknown_labels() {
        assert!(normalize_encoding_label("").is_err());
        assert!(normalize_encoding_label("   ").is_err());
        assert!(normalize_encoding_label("invalid-encoding-name").is_err());
        assert!(normalize_encoding_label(&"a".repeat(33)).is_err());
    }
}
