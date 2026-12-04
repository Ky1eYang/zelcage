//! Pipe request dispatcher. Every request is answered with exactly one
//! [`BridgeResponse`]; per-request work is O(payload) and bounded by
//! [`MAX_WRITE_BYTES`] / [`MAX_SCROLLBACK_LINES`].

use protocol::bridge::{
    BridgeData, BridgeErrorCode, BridgeResponse, MAX_SCROLLBACK_LINES, MAX_WRITE_BYTES,
    WriteRequest, op,
};
use protocol::{Cursor, PaneId};
use serde::de::DeserializeOwned;

pub use protocol::bridge::ScrollbackRequest;

use crate::cache::TopologyCache;

/// Raw pane contents as returned by the host.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PaneContents {
    pub above: Vec<String>,
    pub viewport: Vec<String>,
    pub cursor: Option<(usize, usize)>,
}

/// Side effects the handler needs from zellij. Implementations must never
/// change focus.
pub trait Host {
    /// Focus-free write of UTF-8 text to a terminal pane.
    fn write_chars(&mut self, pane: PaneId, text: &str);
    /// Focus-free write of raw bytes to a terminal pane.
    fn write_bytes(&mut self, pane: PaneId, bytes: Vec<u8>);
    /// Read-only pane contents.
    fn scrollback(&mut self, pane: PaneId, full: bool) -> Result<PaneContents, String>;
}

fn err(code: BridgeErrorCode, message: impl Into<String>) -> BridgeResponse {
    BridgeResponse::Error {
        code,
        message: message.into(),
    }
}

fn parse<T: DeserializeOwned>(payload: Option<&str>) -> Result<T, BridgeResponse> {
    let raw = payload.unwrap_or("");
    serde_json::from_str(raw).map_err(|e| err(BridgeErrorCode::BadRequest, e.to_string()))
}

/// Dispatches one pipe request.
pub fn handle_request(
    name: &str,
    payload: Option<&str>,
    cache: &TopologyCache,
    host: &mut impl Host,
) -> BridgeResponse {
    let result = match name {
        op::PING => Ok(BridgeData::Pong {
            plugin_version: env!("CARGO_PKG_VERSION").to_owned(),
        }),
        op::TOPOLOGY => Ok(BridgeData::Topology(cache.snapshot())),
        op::WRITE => write(payload, cache, host),
        op::SCROLLBACK => scrollback(payload, cache, host),
        other => Err(err(
            BridgeErrorCode::UnknownOp,
            format!("unknown op `{other}`"),
        )),
    };
    match result {
        Ok(data) => BridgeResponse::Ok { data },
        Err(e) => e,
    }
}

fn write(
    payload: Option<&str>,
    cache: &TopologyCache,
    host: &mut impl Host,
) -> Result<BridgeData, BridgeResponse> {
    if payload.is_some_and(|p| p.len() > MAX_WRITE_BYTES * 4) {
        return Err(err(BridgeErrorCode::PayloadTooLarge, "payload too large"));
    }
    let req: WriteRequest = parse(payload)?;
    let len = req.len();
    if len > MAX_WRITE_BYTES {
        return Err(err(
            BridgeErrorCode::PayloadTooLarge,
            format!("write exceeds {MAX_WRITE_BYTES} bytes"),
        ));
    }
    if cache.pane(req.pane_id).is_none() {
        return Err(err(
            BridgeErrorCode::PaneNotFound,
            format!("terminal pane {} not found", req.pane_id),
        ));
    }
    if let Some(text) = req.text.as_deref() {
        host.write_chars(req.pane_id, text);
    }
    if let Some(bytes) = req.bytes {
        host.write_bytes(req.pane_id, bytes);
    }
    Ok(BridgeData::Written {
        pane_id: req.pane_id,
        bytes: len,
    })
}

fn scrollback(
    payload: Option<&str>,
    cache: &TopologyCache,
    host: &mut impl Host,
) -> Result<BridgeData, BridgeResponse> {
    let req: ScrollbackRequest = parse(payload)?;
    let Some(pane) = cache.pane(req.pane_id) else {
        return Err(err(
            BridgeErrorCode::PaneNotFound,
            format!("terminal pane {} not found", req.pane_id),
        ));
    };
    let (cols, rows) = (
        u16::try_from(pane.geometry.cols).unwrap_or(u16::MAX),
        u16::try_from(pane.geometry.rows).unwrap_or(u16::MAX),
    );
    let contents = host
        .scrollback(req.pane_id, req.full)
        .map_err(|e| err(BridgeErrorCode::PaneNotFound, e))?;
    let max = req
        .max_lines
        .unwrap_or(MAX_SCROLLBACK_LINES)
        .min(MAX_SCROLLBACK_LINES) as usize;
    let mut above = contents.above;
    if above.len() > max {
        above.drain(..above.len() - max);
    }
    let cursor = contents.cursor.map(|(x, y)| Cursor {
        x: u16::try_from(x).unwrap_or(u16::MAX),
        y: u16::try_from(y).unwrap_or(u16::MAX),
    });
    Ok(BridgeData::Scrollback {
        pane_id: req.pane_id,
        cols,
        rows,
        above,
        viewport: contents.viewport,
        cursor,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::{PaneEntry, TabEntry};
    use protocol::{Geometry, TabId};

    #[derive(Default)]
    struct FakeHost {
        writes: Vec<(PaneId, String)>,
    }

    impl Host for FakeHost {
        fn write_chars(&mut self, pane: PaneId, text: &str) {
            self.writes.push((pane, text.to_owned()));
        }
        fn write_bytes(&mut self, pane: PaneId, bytes: Vec<u8>) {
            self.writes
                .push((pane, String::from_utf8_lossy(&bytes).into_owned()));
        }
        fn scrollback(&mut self, _pane: PaneId, _full: bool) -> Result<PaneContents, String> {
            Ok(PaneContents {
                above: (0..5000).map(|i| i.to_string()).collect(),
                viewport: vec!["$ ".into()],
                cursor: Some((2, 0)),
            })
        }
    }

    fn cache() -> TopologyCache {
        let mut c = TopologyCache::default();
        c.apply_tabs([TabEntry {
            tab_id: TabId(0),
            position: 0,
            name: "t".into(),
            active: true,
        }]);
        c.apply_panes([(
            0,
            vec![PaneEntry {
                pane_id: PaneId(1),
                title: "sh".into(),
                geometry: Geometry {
                    x: 0,
                    y: 0,
                    cols: 120,
                    rows: 40,
                },
                command: None,
                is_focused: true,
                is_floating: false,
                exited: false,
                exit_status: None,
                cursor: None,
            }],
        )]);
        c
    }

    #[test]
    fn write_targets_pane_without_focus_change() {
        let mut h = FakeHost::default();
        let r = handle_request(
            op::WRITE,
            Some(r#"{"pane_id":1,"text":"ls\n"}"#),
            &cache(),
            &mut h,
        );
        assert!(matches!(r, BridgeResponse::Ok { .. }));
        assert_eq!(h.writes, vec![(PaneId(1), "ls\n".to_owned())]);
    }

    #[test]
    fn write_unknown_pane_is_rejected() {
        let mut h = FakeHost::default();
        let r = handle_request(
            op::WRITE,
            Some(r#"{"pane_id":9,"text":"x"}"#),
            &cache(),
            &mut h,
        );
        assert!(matches!(
            r,
            BridgeResponse::Error {
                code: BridgeErrorCode::PaneNotFound,
                ..
            }
        ));
        assert_eq!(h.writes, Vec::new());
    }

    #[test]
    fn scrollback_is_truncated() {
        let mut h = FakeHost::default();
        let r = handle_request(
            op::SCROLLBACK,
            Some(r#"{"pane_id":1,"full":true,"max_lines":10}"#),
            &cache(),
            &mut h,
        );
        let BridgeResponse::Ok {
            data: BridgeData::Scrollback { above, cols, .. },
        } = r
        else {
            panic!("unexpected {r:?}");
        };
        assert_eq!(above.len(), 10);
        assert_eq!(above.last().map(String::as_str), Some("4999"));
        assert_eq!(cols, 120);
    }

    #[test]
    fn unknown_op() {
        let mut h = FakeHost::default();
        let r = handle_request("nope", None, &cache(), &mut h);
        assert!(matches!(
            r,
            BridgeResponse::Error {
                code: BridgeErrorCode::UnknownOp,
                ..
            }
        ));
    }
}
