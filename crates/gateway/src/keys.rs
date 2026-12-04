//! Maps human-readable key names (used by `send_input.keys`) to terminal
//! escape / control byte sequences.

/// Encodes a slice of key names into a byte buffer. O(sum of key lengths).
pub fn encode_keys(keys: &[String]) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(keys.len() * 4);
    for key in keys {
        encode_one(key, &mut out)?;
    }
    Ok(out)
}

fn encode_one(key: &str, out: &mut Vec<u8>) -> Result<(), String> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return Err("empty key name".into());
    }
    // Check Ctrl+<ch> / Ctrl-<ch> / C-<ch>
    if let Some(rest) = strip_prefix_ci(trimmed, "ctrl+")
        .or_else(|| strip_prefix_ci(trimmed, "ctrl-"))
        .or_else(|| strip_prefix_ci(trimmed, "c-"))
    {
        return encode_ctrl(rest, out);
    }
    // Check Alt+<ch> / Alt-<ch>
    if let Some(rest) =
        strip_prefix_ci(trimmed, "alt+").or_else(|| strip_prefix_ci(trimmed, "alt-"))
    {
        out.push(0x1b);
        return encode_one(rest, out);
    }

    let lower = trimmed.to_ascii_lowercase();
    match lower.as_str() {
        "enter" | "return" | "cr" => out.push(b'\r'),
        "lf" | "newline" => out.push(b'\n'),
        "tab" => out.push(b'\t'),
        "backtab" | "shift+tab" => out.extend_from_slice(b"\x1b[Z"),
        "esc" | "escape" => out.push(0x1b),
        "backspace" | "bs" => out.push(0x7f),
        "space" => out.push(b' '),
        "up" => out.extend_from_slice(b"\x1b[A"),
        "down" => out.extend_from_slice(b"\x1b[B"),
        "right" => out.extend_from_slice(b"\x1b[C"),
        "left" => out.extend_from_slice(b"\x1b[D"),
        "home" => out.extend_from_slice(b"\x1b[H"),
        "end" => out.extend_from_slice(b"\x1b[F"),
        "insert" => out.extend_from_slice(b"\x1b[2~"),
        "delete" | "del" => out.extend_from_slice(b"\x1b[3~"),
        "pageup" | "pgup" => out.extend_from_slice(b"\x1b[5~"),
        "pagedown" | "pgdn" => out.extend_from_slice(b"\x1b[6~"),
        "f1" => out.extend_from_slice(b"\x1bOP"),
        "f2" => out.extend_from_slice(b"\x1bOQ"),
        "f3" => out.extend_from_slice(b"\x1bOR"),
        "f4" => out.extend_from_slice(b"\x1bOS"),
        "f5" => out.extend_from_slice(b"\x1b[15~"),
        "f6" => out.extend_from_slice(b"\x1b[17~"),
        "f7" => out.extend_from_slice(b"\x1b[18~"),
        "f8" => out.extend_from_slice(b"\x1b[19~"),
        "f9" => out.extend_from_slice(b"\x1b[20~"),
        "f10" => out.extend_from_slice(b"\x1b[21~"),
        "f11" => out.extend_from_slice(b"\x1b[23~"),
        "f12" => out.extend_from_slice(b"\x1b[24~"),
        _ if trimmed.chars().count() == 1 => {
            out.extend_from_slice(trimmed.as_bytes());
        }
        _ => return Err(format!("unsupported key `{key}`")),
    }
    Ok(())
}

fn encode_ctrl(arg: &str, out: &mut Vec<u8>) -> Result<(), String> {
    let mut chars = arg.chars();
    let (Some(ch), None) = (chars.next(), chars.next()) else {
        return Err(format!("unsupported Ctrl combination `Ctrl+{arg}`"));
    };
    let b = match ch.to_ascii_lowercase() {
        '@' | ' ' => 0x00,
        'a'..='z' => (ch.to_ascii_lowercase() as u8) - b'a' + 1,
        '[' => 0x1b,
        '\\' => 0x1c,
        ']' => 0x1d,
        '^' => 0x1e,
        '_' => 0x1f,
        '?' => 0x7f,
        _ => return Err(format!("unsupported Ctrl combination `Ctrl+{arg}`")),
    };
    out.push(b);
    Ok(())
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() < prefix.len() {
        return None;
    }
    let (head, tail) = s.split_at(prefix.len());
    head.eq_ignore_ascii_case(prefix).then_some(tail)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_control_and_nav_keys() {
        let b = encode_keys(&[
            "Ctrl+c".into(),
            "Enter".into(),
            "Alt+x".into(),
            "Up".into(),
            "F5".into(),
        ])
        .unwrap();
        assert_eq!(b, b"\x03\r\x1bx\x1b[A\x1b[15~");
    }

    #[test]
    fn rejects_unknown_key() {
        assert!(encode_keys(&["Hyper+Space".into()]).is_err());
    }
}
