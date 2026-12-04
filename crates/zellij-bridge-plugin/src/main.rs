//! wasm32-wasip1 entry point of the headless bridge plugin.
//!
//! Loaded via `load_plugins { zelcage-bridge }` in the sandbox config, so it
//! never occupies a visible pane. All writes use `write_*_to_pane_id`, which
//! target a pane by id and never move any client's focus.

#[cfg(target_family = "wasm")]
use zellij_tile::prelude::*;

#[cfg(target_family = "wasm")]
mod glue {
    use std::collections::{BTreeMap, VecDeque};

    use protocol::bridge::{BridgeErrorCode, BridgeResponse};
    use protocol::{Geometry, PaneId as PPaneId, TabId as PTabId};
    use zellij_bridge_plugin::handler::PaneContents;
    use zellij_bridge_plugin::{Host, PaneEntry, TabEntry, TopologyCache, handle_request};
    use zellij_tile::prelude::*;

    /// Requests received before permissions are granted are buffered up to this
    /// bound; beyond it they are rejected immediately (O(1) memory).
    const MAX_PENDING: usize = 64;

    #[derive(Default)]
    pub struct BridgePlugin {
        cache: TopologyCache,
        permission: Option<bool>,
        pending: VecDeque<(String, String, Option<String>)>,
    }

    struct ZellijHost;

    impl Host for ZellijHost {
        fn write_chars(&mut self, pane: PPaneId, text: &str) {
            write_chars_to_pane_id(text, PaneId::Terminal(pane.0));
        }
        fn write_bytes(&mut self, pane: PPaneId, bytes: Vec<u8>) {
            write_to_pane_id(bytes, PaneId::Terminal(pane.0));
        }
        fn scrollback(&mut self, pane: PPaneId, full: bool) -> Result<PaneContents, String> {
            let c = get_pane_scrollback(PaneId::Terminal(pane.0), full)?;
            Ok(PaneContents {
                above: c.lines_above_viewport,
                viewport: c.viewport,
                cursor: c.cursor,
            })
        }
    }

    fn to_u32(v: usize) -> u32 {
        u32::try_from(v).unwrap_or(u32::MAX)
    }

    fn denied(message: &str) -> BridgeResponse {
        BridgeResponse::Error {
            code: BridgeErrorCode::PermissionDenied,
            message: message.to_owned(),
        }
    }

    fn reply(pipe_id: &str, resp: &BridgeResponse) {
        let body = serde_json::to_string(resp).unwrap_or_else(|e| {
            format!(r#"{{"status":"error","code":"bad_request","message":"encode: {e}"}}"#)
        });
        cli_pipe_output(pipe_id, &body);
        cli_pipe_output(pipe_id, "\n");
        unblock_cli_pipe_input(pipe_id);
    }

    impl BridgePlugin {
        fn serve(&self, pipe_id: &str, name: &str, payload: Option<&str>) {
            let resp = handle_request(name, payload, &self.cache, &mut ZellijHost);
            reply(pipe_id, &resp);
        }

        fn drain_pending(&mut self) {
            while let Some((pipe_id, name, payload)) = self.pending.pop_front() {
                if self.permission == Some(true) {
                    self.serve(&pipe_id, &name, payload.as_deref());
                } else {
                    reply(&pipe_id, &denied("plugin permissions were denied"));
                }
            }
        }
    }

    impl ZellijPlugin for BridgePlugin {
        fn load(&mut self, _configuration: BTreeMap<String, String>) {
            request_permission(&[
                PermissionType::ReadApplicationState,
                PermissionType::ChangeApplicationState,
                PermissionType::WriteToStdin,
                PermissionType::ReadCliPipes,
                PermissionType::ReadPaneContents,
            ]);
            subscribe(&[
                EventType::PermissionRequestResult,
                EventType::TabUpdate,
                EventType::PaneUpdate,
            ]);
        }

        fn update(&mut self, event: Event) -> bool {
            match event {
                Event::PermissionRequestResult(status) => {
                    eprintln!("zelcage-bridge: permission result {status:?}");
                    self.permission = Some(matches!(status, PermissionStatus::Granted));
                    self.drain_pending();
                }
                Event::TabUpdate(tabs) => {
                    self.cache.apply_tabs(tabs.into_iter().map(|t| TabEntry {
                        tab_id: PTabId(to_u32(t.tab_id)),
                        position: to_u32(t.position),
                        name: t.name,
                        active: t.active,
                    }));
                }
                Event::PaneUpdate(manifest) => {
                    self.cache
                        .apply_panes(manifest.panes.into_iter().map(|(pos, panes)| {
                            let panes = panes
                                .into_iter()
                                .filter(|p| !p.is_plugin)
                                .map(|p| PaneEntry {
                                    pane_id: PPaneId(p.id),
                                    title: p.title,
                                    geometry: Geometry {
                                        x: to_u32(p.pane_content_x),
                                        y: to_u32(p.pane_content_y),
                                        cols: to_u32(p.pane_content_columns),
                                        rows: to_u32(p.pane_content_rows),
                                    },
                                    command: p.terminal_command,
                                    is_focused: p.is_focused,
                                    is_floating: p.is_floating,
                                    exited: p.exited,
                                    exit_status: p.exit_status,
                                    cursor: None,
                                })
                                .collect();
                            (to_u32(pos), panes)
                        }));
                }
                _ => {}
            }
            // Headless: never request a render.
            false
        }

        fn pipe(&mut self, msg: PipeMessage) -> bool {
            let PipeSource::Cli(pipe_id) = msg.source else {
                return false;
            };
            match self.permission {
                Some(true) => self.serve(&pipe_id, &msg.name, msg.payload.as_deref()),
                Some(false) => reply(&pipe_id, &denied("plugin permissions were denied")),
                None if self.pending.len() < MAX_PENDING => {
                    self.pending.push_back((pipe_id, msg.name, msg.payload));
                }
                None => reply(
                    &pipe_id,
                    &denied("plugin not ready (permission pending), retry later"),
                ),
            }
            false
        }

        fn render(&mut self, _rows: usize, _cols: usize) {}
    }
}

#[cfg(target_family = "wasm")]
use glue::BridgePlugin;

#[cfg(target_family = "wasm")]
register_plugin!(BridgePlugin);

#[cfg(not(target_family = "wasm"))]
fn main() {
    eprintln!("zellij-bridge-plugin is a zellij plugin; build it with `--target wasm32-wasip1`");
}
