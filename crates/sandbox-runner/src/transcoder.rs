//! O(1)-memory, ANSI-aware bidirectional PTY stream transcoder (`encoding_rs`).
//!
//! Sits cleanly between the inner PTY child shell/command and Zellij:
//! - [`OutputTranscoder`] converts child output (`TargetEncoding -> UTF-8`) while
//!   passing through ESC/CSI/OSC/DCS sequences intact and intercepting private
//!   `\x1b]7770;enc=<ENC>\x07` (or ST) sequences for in-place hot-switching.
//! - [`InputTranscoder`] converts terminal input (`UTF-8 -> TargetEncoding`),
//!   reassembling split UTF-8 sequences and mapping unmappable characters to `?`
//!   via `encode_from_utf8_without_replacement` (never HTML `&#...;` entities).

use encoding_rs::{CoderResult, Decoder, Encoder, EncoderResult, Encoding};
use protocol::{ValidationError, normalize_encoding_label};

/// Private OSC parameter prefix (`\x1b]7770;enc=<ENC>\x07`) used for hot-switching.
pub const OSC_ENC_PREFIX: &[u8] = b"7770;enc=";

const MAX_CSI_LEN: usize = 4096;
const MAX_OSC_LEN: usize = 8192;
const MAX_ESC_INTERMEDIATE_LEN: usize = 16;
const DECODE_SCRATCH_CAP: usize = 8192;
const ENCODE_SCRATCH_CAP: usize = 4096;

/// Validated pane terminal encoding (`utf-8` passthrough or an [`Encoding`] codec).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TerminalEncoding {
    #[default]
    Utf8,
    Legacy(&'static Encoding),
}

impl TerminalEncoding {
    /// Resolves a label or alias (via [`normalize_encoding_label`]) into a [`TerminalEncoding`].
    pub fn parse(label: &str) -> Result<Self, ValidationError> {
        let canon = normalize_encoding_label(label)?;
        if canon == "utf-8" {
            return Ok(Self::Utf8);
        }
        let enc = Encoding::for_label(canon.as_bytes()).ok_or_else(|| {
            ValidationError::new("encoding", format!("codec unavailable for `{canon}`"))
        })?;
        Ok(Self::Legacy(enc))
    }

    pub fn canonical_name(self) -> &'static str {
        match self {
            Self::Utf8 => "utf-8",
            Self::Legacy(enc) => enc.name(),
        }
    }

    pub const fn is_utf8(self) -> bool {
        matches!(self, Self::Utf8)
    }
}

#[derive(Debug, Clone)]
enum OutputState {
    Ground,
    Escape,
    EscIntermediate {
        len: usize,
    },
    Csi {
        len: usize,
    },
    OscCheck {
        buf: [u8; 16],
        len: usize,
    },
    OscCmd {
        buf: [u8; 64],
        len: usize,
        esc_seen: bool,
    },
    OscSwallow {
        len: usize,
        esc_seen: bool,
    },
    OscPassthrough {
        len: usize,
        esc_seen: bool,
    },
    StringPassthrough {
        len: usize,
        esc_seen: bool,
    },
}

/// Streaming ANSI-aware output decoder (`Target -> UTF-8`) with bounded O(1) state.
pub struct OutputTranscoder {
    encoding: TerminalEncoding,
    decoder: Option<Decoder>,
    state: OutputState,
}

impl std::fmt::Debug for OutputTranscoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutputTranscoder")
            .field("encoding", &self.encoding)
            .finish_non_exhaustive()
    }
}

impl OutputTranscoder {
    pub fn new(encoding: TerminalEncoding) -> Self {
        Self {
            encoding,
            decoder: match encoding {
                TerminalEncoding::Utf8 => None,
                TerminalEncoding::Legacy(enc) => Some(enc.new_decoder_without_bom_handling()),
            },
            state: OutputState::Ground,
        }
    }

    pub const fn encoding(&self) -> TerminalEncoding {
        self.encoding
    }

    /// Switches active decoding charset immediately, flushing any pending half-char in the old decoder.
    pub fn set_encoding(&mut self, encoding: TerminalEncoding, out: &mut Vec<u8>) {
        if self.encoding == encoding {
            return;
        }
        self.flush_decoder(out);
        self.encoding = encoding;
        self.decoder = match encoding {
            TerminalEncoding::Utf8 => None,
            TerminalEncoding::Legacy(enc) => Some(enc.new_decoder_without_bom_handling()),
        };
    }

    fn flush_decoder(&mut self, out: &mut Vec<u8>) {
        let Some(dec) = &mut self.decoder else {
            return;
        };
        let mut scratch = [0u8; 64];
        loop {
            let (res, _read, written, _rep) = dec.decode_to_utf8(b"", &mut scratch, true);
            if written > 0 {
                out.extend_from_slice(&scratch[..written]);
            }
            if matches!(res, CoderResult::InputEmpty) {
                break;
            }
        }
    }

    fn reset_legacy_decoder(&mut self, out: &mut Vec<u8>) {
        if let TerminalEncoding::Legacy(enc) = self.encoding {
            self.flush_decoder(out);
            self.decoder = Some(enc.new_decoder_without_bom_handling());
        }
    }

    /// Flushes any trailing incomplete character sequence at stream EOF (`\u{FFFD}`).
    pub fn finish(&mut self, out: &mut Vec<u8>) {
        self.flush_decoder(out);
        self.decoder = None;
    }

    fn decode_ground_span(&mut self, span: &[u8], out: &mut Vec<u8>) {
        if span.is_empty() {
            return;
        }
        let Some(dec) = &mut self.decoder else {
            out.extend_from_slice(span);
            return;
        };
        let mut scratch = [0u8; DECODE_SCRATCH_CAP];
        let mut offset = 0;
        while offset < span.len() {
            let slice = &span[offset..];
            let (res, read, written, _rep) = dec.decode_to_utf8(slice, &mut scratch, false);
            if written > 0 {
                out.extend_from_slice(&scratch[..written]);
            }
            offset += read;
            if matches!(res, CoderResult::InputEmpty) || (read == 0 && written == 0) {
                break;
            }
        }
    }

    /// Processes a chunk of child PTY bytes into `out`. Returns `Some(new_enc)` if an OSC 7770 switch applied.
    pub fn process(&mut self, input: &[u8], out: &mut Vec<u8>) -> Option<TerminalEncoding> {
        let mut switched: Option<TerminalEncoding> = None;
        let mut idx = 0;
        while idx < input.len() {
            match &mut self.state {
                OutputState::Ground => {
                    let rest = &input[idx..];
                    if let Some(esc_pos) = rest.iter().position(|&b| b == 0x1B) {
                        self.decode_ground_span(&rest[..esc_pos], out);
                        self.reset_legacy_decoder(out);
                        idx += esc_pos + 1;
                        self.state = OutputState::Escape;
                    } else {
                        self.decode_ground_span(rest, out);
                        idx = input.len();
                    }
                }
                OutputState::Escape => {
                    let b = input[idx];
                    idx += 1;
                    self.handle_escape_byte(b, out);
                }
                OutputState::EscIntermediate { len } => {
                    let b = input[idx];
                    idx += 1;
                    out.push(b);
                    *len += 1;
                    if (0x30..=0x7E).contains(&b) || *len >= MAX_ESC_INTERMEDIATE_LEN {
                        self.state = OutputState::Ground;
                    }
                }
                OutputState::Csi { len } => {
                    let b = input[idx];
                    idx += 1;
                    out.push(b);
                    *len += 1;
                    if (0x40..=0x7E).contains(&b) || *len >= MAX_CSI_LEN {
                        self.state = OutputState::Ground;
                    }
                }
                OutputState::OscCheck { .. } => {
                    let b = input[idx];
                    idx += 1;
                    self.handle_osc_check_byte(b, out);
                }
                OutputState::OscCmd { .. } => {
                    let b = input[idx];
                    idx += 1;
                    if let Some(enc) = self.handle_osc_cmd_byte(b, out) {
                        switched = Some(enc);
                    }
                }
                OutputState::OscSwallow { len, esc_seen } => {
                    let b = input[idx];
                    idx += 1;
                    *len += 1;
                    if b == 0x07 || (*esc_seen && b == b'\\') || *len >= MAX_OSC_LEN {
                        self.state = OutputState::Ground;
                    } else {
                        *esc_seen = b == 0x1B;
                    }
                }
                OutputState::OscPassthrough { len, esc_seen } => {
                    let b = input[idx];
                    idx += 1;
                    out.push(b);
                    *len += 1;
                    if b == 0x07 || (*esc_seen && b == b'\\') || *len >= MAX_OSC_LEN {
                        self.state = OutputState::Ground;
                    } else {
                        *esc_seen = b == 0x1B;
                    }
                }
                OutputState::StringPassthrough { len, esc_seen } => {
                    let b = input[idx];
                    idx += 1;
                    out.push(b);
                    *len += 1;
                    if (*esc_seen && b == b'\\') || *len >= MAX_OSC_LEN {
                        self.state = OutputState::Ground;
                    } else {
                        *esc_seen = b == 0x1B;
                    }
                }
            }
        }
        switched
    }

    fn handle_escape_byte(&mut self, b: u8, out: &mut Vec<u8>) {
        match b {
            b'[' => {
                out.extend_from_slice(b"\x1b[");
                self.state = OutputState::Csi { len: 0 };
            }
            b']' => {
                self.state = OutputState::OscCheck {
                    buf: [0u8; 16],
                    len: 0,
                };
            }
            b'P' | b'^' | b'_' | b'X' => {
                out.push(0x1B);
                out.push(b);
                self.state = OutputState::StringPassthrough {
                    len: 0,
                    esc_seen: false,
                };
            }
            0x20..=0x2F => {
                out.push(0x1B);
                out.push(b);
                self.state = OutputState::EscIntermediate { len: 1 };
            }
            0x30..=0x7E => {
                out.push(0x1B);
                out.push(b);
                self.state = OutputState::Ground;
            }
            0x1B => {
                out.push(0x1B);
                self.state = OutputState::Escape;
            }
            other => {
                out.push(0x1B);
                self.decode_ground_span(&[other], out);
                self.state = OutputState::Ground;
            }
        }
    }

    fn handle_osc_check_byte(&mut self, b: u8, out: &mut Vec<u8>) {
        let OutputState::OscCheck { buf, len } = &mut self.state else {
            return;
        };
        let expected = OSC_ENC_PREFIX.get(*len).copied();
        if expected == Some(b) {
            buf[*len] = b;
            *len += 1;
            if *len == OSC_ENC_PREFIX.len() {
                self.state = OutputState::OscCmd {
                    buf: [0u8; 64],
                    len: 0,
                    esc_seen: false,
                };
            }
            return;
        }
        out.extend_from_slice(b"\x1b]");
        out.extend_from_slice(&buf[..*len]);
        out.push(b);
        if b == 0x07 {
            self.state = OutputState::Ground;
        } else {
            self.state = OutputState::OscPassthrough {
                len: *len + 1,
                esc_seen: b == 0x1B,
            };
        }
    }

    fn handle_osc_cmd_byte(&mut self, b: u8, out: &mut Vec<u8>) -> Option<TerminalEncoding> {
        let OutputState::OscCmd { buf, len, esc_seen } = &mut self.state else {
            return None;
        };
        let done = if b == 0x07 {
            true
        } else if *esc_seen && b == b'\\' {
            *len = len.saturating_sub(1);
            true
        } else {
            false
        };
        if done {
            let parsed = std::str::from_utf8(&buf[..*len])
                .ok()
                .and_then(|s| TerminalEncoding::parse(s).ok());
            self.state = OutputState::Ground;
            if let Some(new_enc) = parsed {
                self.set_encoding(new_enc, out);
                return Some(new_enc);
            }
            return None;
        }
        *esc_seen = b == 0x1B;
        if *len < buf.len() {
            buf[*len] = b;
            *len += 1;
        } else {
            // Parameter buffer overflow: consume until BEL/ST without forwarding malformed control bytes.
            self.state = OutputState::OscSwallow {
                len: *len,
                esc_seen: *esc_seen,
            };
        }
        None
    }
}

#[derive(Debug, Clone, Copy)]
enum InputOscState {
    Ground,
    Escape,
    OscCheck {
        buf: [u8; 16],
        len: usize,
    },
    OscCmd {
        buf: [u8; 64],
        len: usize,
        esc_seen: bool,
    },
    OscSwallow {
        len: usize,
        esc_seen: bool,
    },
}

/// Streaming input encoder (`UTF-8 -> Target`) with split-UTF-8 reassembly and OSC 7770 hot-switch.
pub struct InputTranscoder {
    encoding: TerminalEncoding,
    encoder: Option<Encoder>,
    utf8_carry: [u8; 4],
    carry_len: usize,
    osc_state: InputOscState,
}

impl std::fmt::Debug for InputTranscoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InputTranscoder")
            .field("encoding", &self.encoding)
            .finish_non_exhaustive()
    }
}

impl InputTranscoder {
    pub fn new(encoding: TerminalEncoding) -> Self {
        Self {
            encoding,
            encoder: match encoding {
                TerminalEncoding::Utf8 => None,
                TerminalEncoding::Legacy(enc) => Some(enc.new_encoder()),
            },
            utf8_carry: [0u8; 4],
            carry_len: 0,
            osc_state: InputOscState::Ground,
        }
    }

    pub const fn encoding(&self) -> TerminalEncoding {
        self.encoding
    }

    pub fn set_encoding(&mut self, encoding: TerminalEncoding) {
        if self.encoding == encoding {
            return;
        }
        self.encoding = encoding;
        self.encoder = match encoding {
            TerminalEncoding::Utf8 => None,
            TerminalEncoding::Legacy(enc) => Some(enc.new_encoder()),
        };
        self.carry_len = 0;
    }

    /// Processes a chunk of UTF-8 terminal input into `out`. Returns `Some(new_enc)` on OSC 7770 switch.
    pub fn process(&mut self, input: &[u8], out: &mut Vec<u8>) -> Option<TerminalEncoding> {
        let mut switched: Option<TerminalEncoding> = None;
        let mut idx = 0;
        while idx < input.len() {
            match self.osc_state {
                InputOscState::Ground => {
                    let b = input[idx];
                    if b == 0x1B {
                        self.flush_carry_as_invalid(out);
                        idx += 1;
                        self.osc_state = InputOscState::Escape;
                    } else if b < 0x80 {
                        self.flush_carry_as_invalid(out);
                        let rest = &input[idx..];
                        let ascii_len = rest
                            .iter()
                            .position(|&x| x >= 0x80 || x == 0x1B)
                            .unwrap_or(rest.len());
                        out.extend_from_slice(&rest[..ascii_len]);
                        idx += ascii_len;
                    } else {
                        let consumed = self.process_non_ascii_span(&input[idx..], out);
                        idx += consumed;
                    }
                }
                InputOscState::Escape => {
                    let b = input[idx];
                    idx += 1;
                    if b == b']' {
                        self.osc_state = InputOscState::OscCheck {
                            buf: [0u8; 16],
                            len: 0,
                        };
                    } else {
                        out.push(0x1B);
                        out.push(b);
                        self.osc_state = InputOscState::Ground;
                    }
                }
                InputOscState::OscCheck { mut buf, mut len } => {
                    let b = input[idx];
                    idx += 1;
                    if OSC_ENC_PREFIX.get(len).copied() == Some(b) {
                        buf[len] = b;
                        len += 1;
                        if len == OSC_ENC_PREFIX.len() {
                            self.osc_state = InputOscState::OscCmd {
                                buf: [0u8; 64],
                                len: 0,
                                esc_seen: false,
                            };
                        } else {
                            self.osc_state = InputOscState::OscCheck { buf, len };
                        }
                    } else {
                        out.extend_from_slice(b"\x1b]");
                        out.extend_from_slice(&buf[..len]);
                        out.push(b);
                        self.osc_state = InputOscState::Ground;
                    }
                }
                InputOscState::OscCmd { .. } => {
                    let b = input[idx];
                    idx += 1;
                    if let Some(enc) = self.handle_osc_cmd_byte(b) {
                        switched = Some(enc);
                    }
                }
                InputOscState::OscSwallow {
                    mut len,
                    mut esc_seen,
                } => {
                    let b = input[idx];
                    idx += 1;
                    len += 1;
                    if b == 0x07 || (esc_seen && b == b'\\') || len >= MAX_OSC_LEN {
                        self.osc_state = InputOscState::Ground;
                    } else {
                        esc_seen = b == 0x1B;
                        self.osc_state = InputOscState::OscSwallow { len, esc_seen };
                    }
                }
            }
        }
        switched
    }

    fn handle_osc_cmd_byte(&mut self, b: u8) -> Option<TerminalEncoding> {
        let InputOscState::OscCmd {
            mut buf,
            mut len,
            mut esc_seen,
        } = self.osc_state
        else {
            return None;
        };
        let done = if b == 0x07 {
            true
        } else if esc_seen && b == b'\\' {
            len = len.saturating_sub(1);
            true
        } else {
            false
        };
        if done {
            let parsed = std::str::from_utf8(&buf[..len])
                .ok()
                .and_then(|s| TerminalEncoding::parse(s).ok());
            self.osc_state = InputOscState::Ground;
            if let Some(new_enc) = parsed {
                self.set_encoding(new_enc);
                return Some(new_enc);
            }
            return None;
        }
        esc_seen = b == 0x1B;
        if len < buf.len() {
            buf[len] = b;
            len += 1;
            self.osc_state = InputOscState::OscCmd { buf, len, esc_seen };
        } else {
            self.osc_state = InputOscState::OscSwallow { len, esc_seen };
        }
        None
    }

    fn flush_carry_as_invalid(&mut self, out: &mut Vec<u8>) {
        if self.carry_len > 0 {
            if self.encoder.is_none() {
                out.extend_from_slice(&self.utf8_carry[..self.carry_len]);
            } else {
                out.push(b'?');
            }
            self.carry_len = 0;
        }
    }

    fn process_non_ascii_span(&mut self, rest: &[u8], out: &mut Vec<u8>) -> usize {
        let span_len = rest.iter().position(|&x| x < 0x80).unwrap_or(rest.len());
        let span = &rest[..span_len];

        if self.encoder.is_none() {
            out.extend_from_slice(span);
            return span_len;
        }

        let mut i = 0;
        while i < span.len() {
            if self.carry_len > 0 {
                if self.carry_len >= self.utf8_carry.len() {
                    self.flush_carry_as_invalid(out);
                } else {
                    self.utf8_carry[self.carry_len] = span[i];
                    self.carry_len += 1;
                    i += 1;
                    while self.carry_len > 0 {
                        match std::str::from_utf8(&self.utf8_carry[..self.carry_len]) {
                            Ok(s) => {
                                encode_utf8_opt(self.encoder.as_mut(), s, out);
                                self.carry_len = 0;
                            }
                            Err(e) => {
                                let valid = e.valid_up_to();
                                if valid > 0 {
                                    if let Ok(s) = std::str::from_utf8(&self.utf8_carry[..valid]) {
                                        encode_utf8_opt(self.encoder.as_mut(), s, out);
                                    }
                                    let rem = self.carry_len - valid;
                                    self.utf8_carry.copy_within(valid..self.carry_len, 0);
                                    self.carry_len = rem;
                                } else if let Some(bad) = e.error_len() {
                                    out.push(b'?');
                                    let rem = self.carry_len - bad;
                                    self.utf8_carry.copy_within(bad..self.carry_len, 0);
                                    self.carry_len = rem;
                                } else {
                                    break;
                                }
                            }
                        }
                    }
                    continue;
                }
            }

            match std::str::from_utf8(&span[i..]) {
                Ok(s) => {
                    encode_utf8_opt(self.encoder.as_mut(), s, out);
                    break;
                }
                Err(e) => {
                    let valid = e.valid_up_to();
                    if valid > 0 {
                        if let Ok(s) = std::str::from_utf8(&span[i..i + valid]) {
                            encode_utf8_opt(self.encoder.as_mut(), s, out);
                        }
                        i += valid;
                    }
                    if e.error_len().is_none() {
                        let rem = span.len() - i;
                        self.utf8_carry[..rem].copy_from_slice(&span[i..]);
                        self.carry_len = rem;
                        break;
                    }
                    out.push(b'?');
                    i += e.error_len().unwrap_or(1);
                }
            }
        }
        span_len
    }
}

fn encode_utf8_opt(encoder: Option<&mut Encoder>, src: &str, out: &mut Vec<u8>) {
    let Some(enc) = encoder else {
        out.extend_from_slice(src.as_bytes());
        return;
    };
    let mut scratch = [0u8; ENCODE_SCRATCH_CAP];
    let mut offset = 0;
    while offset < src.len() {
        let (res, read, written) =
            enc.encode_from_utf8_without_replacement(&src[offset..], &mut scratch, false);
        if written > 0 {
            out.extend_from_slice(&scratch[..written]);
        }
        offset += read;
        match res {
            EncoderResult::InputEmpty => break,
            EncoderResult::OutputFull => {}
            EncoderResult::Unmappable(_) => out.push(b'?'),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gbk_bytes(text: &str) -> Vec<u8> {
        let (bytes, _, _) = encoding_rs::GBK.encode(text);
        bytes.into_owned()
    }

    #[test]
    fn decodes_split_gbk_gb18030_sjis_and_big5_across_chunk_boundaries() {
        // 1-byte chunks for GBK "中文测试_OK".
        let mut dec = OutputTranscoder::new(TerminalEncoding::parse("gbk").unwrap());
        let src = gbk_bytes("中文测试_OK");
        let mut out = Vec::new();
        for b in &src {
            assert!(dec.process(&[*b], &mut out).is_none());
        }
        assert_eq!(std::str::from_utf8(&out).unwrap(), "中文测试_OK");

        // GB18030 4-byte character (U+20000).
        let (gb18030_bytes, _, _) = encoding_rs::GB18030.encode("A\u{20000}B");
        let mut dec18 = OutputTranscoder::new(TerminalEncoding::parse("gb18030").unwrap());
        let mut out18 = Vec::new();
        for chunk in gb18030_bytes.chunks(2) {
            dec18.process(chunk, &mut out18);
        }
        assert_eq!(std::str::from_utf8(&out18).unwrap(), "A\u{20000}B");

        // Shift_JIS "日本語" in 1-byte steps.
        let (sjis_bytes, _, _) = encoding_rs::SHIFT_JIS.encode("日本語_SJIS");
        let mut dec_sjis = OutputTranscoder::new(TerminalEncoding::parse("shift_jis").unwrap());
        let mut out_sjis = Vec::new();
        for b in sjis_bytes.iter() {
            dec_sjis.process(&[*b], &mut out_sjis);
        }
        assert_eq!(std::str::from_utf8(&out_sjis).unwrap(), "日本語_SJIS");

        // Big5 "繁體中文" split arbitrarily.
        let (big5_bytes, _, _) = encoding_rs::BIG5.encode("繁體中文");
        let mut dec_big5 = OutputTranscoder::new(TerminalEncoding::parse("big5").unwrap());
        let mut out_big5 = Vec::new();
        for chunk in big5_bytes.chunks(3) {
            dec_big5.process(chunk, &mut out_big5);
        }
        assert_eq!(std::str::from_utf8(&out_big5).unwrap(), "繁體中文");
    }

    #[test]
    fn gbk_trail_bytes_matching_brackets_and_backslash_do_not_corrupt_ansi() {
        // GBK characters whose second byte is 0x5B ('['), 0x5C ('\\'), or 0x5D (']'):
        // 0x81 0x5B = "丂"-range CJK, 0x81 0x5C, 0x81 0x5D are valid GBK double-byte chars.
        let raw_gbk = [0x81, 0x5B, 0x81, 0x5C, 0x81, 0x5D];
        let (expected, _, _) = encoding_rs::GBK.decode(&raw_gbk);

        let mut payload = Vec::new();
        payload.extend_from_slice(b"\x1b[31m");
        payload.extend_from_slice(&raw_gbk);
        payload.extend_from_slice(b"\x1b]0;title\x07\x1bP1$qm\x1b\\\x1b7\x1b[0m");

        let mut dec = OutputTranscoder::new(TerminalEncoding::parse("gbk").unwrap());
        let mut out = Vec::new();
        dec.process(&payload, &mut out);
        let s = std::str::from_utf8(&out).unwrap();
        assert_eq!(
            s,
            format!("\x1b[31m{expected}\x1b]0;title\x07\x1bP1$qm\x1b\\\x1b7\x1b[0m")
        );
    }

    #[test]
    fn osc_7770_hot_switches_encoding_across_chunks_and_swallows_sequence() {
        let mut dec = OutputTranscoder::new(TerminalEncoding::Utf8);
        let mut stream = Vec::new();
        stream.extend_from_slice("UTF8前 ".as_bytes());
        stream.extend_from_slice(b"\x1b]7770;enc=gbk\x07");
        stream.extend_from_slice(&gbk_bytes("GBK中"));
        stream.extend_from_slice(b"\x1b]7770;enc=utf-8\x1b\\");
        stream.extend_from_slice(" UTF8后".as_bytes());

        let mut out = Vec::new();
        let mut switched_events = Vec::new();
        for chunk in stream.chunks(5) {
            if let Some(enc) = dec.process(chunk, &mut out) {
                switched_events.push(enc.canonical_name());
            }
        }
        assert_eq!(switched_events, vec!["GBK", "utf-8"]);
        assert_eq!(std::str::from_utf8(&out).unwrap(), "UTF8前 GBK中 UTF8后");

        // Unknown encoding inside OSC 7770 is swallowed cleanly without changing mode.
        let mut out2 = Vec::new();
        assert!(
            dec.process(b"\x1b]7770;enc=bogus\x07OK", &mut out2)
                .is_none()
        );
        assert_eq!(out2, b"OK");
    }

    #[test]
    fn input_transcoder_reassembles_split_utf8_preserves_ascii_and_no_html_entities() {
        let mut enc = InputTranscoder::new(TerminalEncoding::parse("gbk").unwrap());
        let chinese_utf8 = "中文".as_bytes();
        let mut out = Vec::new();
        // Feed 1 byte at a time (splits 3-byte UTF-8 chars) + Ctrl+C + ESC [ A + Emoji.
        for b in chinese_utf8 {
            assert!(enc.process(&[*b], &mut out).is_none());
        }
        enc.process(b"\x03\x1b[A", &mut out);
        enc.process("🚀".as_bytes(), &mut out);

        let mut expected = gbk_bytes("中文");
        expected.extend_from_slice(b"\x03\x1b[A?");
        assert_eq!(out, expected);
        assert!(!String::from_utf8_lossy(&out).contains("&#"));

        // Input-side OSC 7770 switches cleanly back to UTF-8.
        let mut out_sw = Vec::new();
        assert_eq!(
            enc.process(b"\x1b]7770;enc=utf-8\x07\xe4\xb8\xad", &mut out_sw),
            Some(TerminalEncoding::Utf8)
        );
        assert_eq!(out_sw, "中".as_bytes());
    }

    #[test]
    fn input_transcoder_handles_exact_carry_hang_oob_and_malformed_utf8_regression() {
        // Exact hang reproducer: chunk 1 ends with 0xE4 (incomplete "中"), chunk 2 has rest of "中" + "文" + incomplete 0xE6.
        let mut enc = InputTranscoder::new(TerminalEncoding::parse("gbk").unwrap());
        let mut out = Vec::new();
        enc.process(&[0xE4], &mut out);
        enc.process(&[0xB8, 0xAD, 0xE6, 0x96, 0x87], &mut out);
        assert_eq!(out, gbk_bytes("中文"));

        // Arbitrary chunk sizes 1..=5 across "中文测试" must match verbatim.
        let sample = "中文测试ABC中文";
        for chunk_sz in 1..=5 {
            let mut e = InputTranscoder::new(TerminalEncoding::parse("gbk").unwrap());
            let mut got = Vec::new();
            for chunk in sample.as_bytes().chunks(chunk_sz) {
                e.process(chunk, &mut got);
            }
            assert_eq!(got, gbk_bytes(sample), "chunk size {chunk_sz}");
        }

        // Split malformed UTF-8 (incomplete lead [0xE4] + invalid [0xFF] + valid "文") must not panic or drop "文".
        let mut bad_out = Vec::new();
        enc.process(&[0xE4], &mut bad_out);
        enc.process(&[0xFF, 0xE6, 0x96, 0x87], &mut bad_out);
        let mut exp_bad = vec![b'?', b'?'];
        exp_bad.extend_from_slice(&gbk_bytes("文"));
        assert_eq!(bad_out, exp_bad);

        // Truncated legacy lead byte before ESC flushes as U+FFFD without corrupting CSI + 'A'.
        let mut dec = OutputTranscoder::new(TerminalEncoding::parse("gbk").unwrap());
        let mut dec_out = Vec::new();
        dec.process(b"\x81\x1b[31mA", &mut dec_out);
        assert_eq!(std::str::from_utf8(&dec_out).unwrap(), "\u{FFFD}\x1b[31mA");
    }
}
