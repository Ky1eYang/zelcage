//! Indexed topology cache.
//!
//! COMPLEXITY: zellij delivers `TabUpdate` / `PaneUpdate` as *full* manifests,
//! so applying one is inherently O(T + P). Lookups used on the hot path
//! (`tab_of_pane`, `pane`) are O(1) / O(log P) via the reverse index; the
//! cache never scans to answer a targeted query.

use std::collections::{BTreeMap, HashMap};

use protocol::{Geometry, PaneId, PaneInfo, TabId, TabInfo, Topology};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabEntry {
    pub tab_id: TabId,
    pub position: u32,
    pub name: String,
    pub active: bool,
}

/// Plain-data mirror of the fields we need from zellij's `PaneInfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneEntry {
    pub pane_id: PaneId,
    pub title: String,
    pub geometry: Geometry,
    pub command: Option<String>,
    pub is_focused: bool,
    pub is_floating: bool,
    pub exited: bool,
    pub exit_status: Option<i32>,
    pub cursor: Option<(u16, u16)>,
}

#[derive(Debug, Default)]
pub struct TopologyCache {
    generation: u64,
    /// tab id -> tab metadata (ordered for deterministic output).
    tabs: BTreeMap<TabId, TabEntry>,
    /// tab position -> tab id (`PaneUpdate` is keyed by position).
    position_index: HashMap<u32, TabId>,
    /// tab id -> panes of that tab.
    panes: HashMap<TabId, BTreeMap<PaneId, PaneEntry>>,
    /// Reverse index: pane id -> owning tab id.
    pane_index: HashMap<PaneId, TabId>,
    /// Panes received before the matching `TabUpdate` (keyed by position).
    orphan_panes: HashMap<u32, Vec<PaneEntry>>,
}

impl TopologyCache {
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Replaces all tab metadata. O(T + `P_orphan`).
    pub fn apply_tabs(&mut self, tabs: impl IntoIterator<Item = TabEntry>) {
        self.tabs.clear();
        self.position_index.clear();
        for t in tabs {
            self.position_index.insert(t.position, t.tab_id);
            self.tabs.insert(t.tab_id, t);
        }
        // Drop panes of tabs that no longer exist.
        let tabs = &self.tabs;
        self.panes.retain(|id, _| tabs.contains_key(id));
        self.pane_index.retain(|_, tab| tabs.contains_key(tab));
        // Adopt panes that arrived before their tab.
        let orphans = std::mem::take(&mut self.orphan_panes);
        for (pos, panes) in orphans {
            self.set_tab_panes(pos, panes);
        }
        self.generation += 1;
    }

    /// Replaces all panes (full manifest keyed by tab position). O(P).
    pub fn apply_panes(&mut self, manifest: impl IntoIterator<Item = (u32, Vec<PaneEntry>)>) {
        self.panes.clear();
        self.pane_index.clear();
        self.orphan_panes.clear();
        for (pos, panes) in manifest {
            self.set_tab_panes(pos, panes);
        }
        self.generation += 1;
    }

    fn set_tab_panes(&mut self, position: u32, panes: Vec<PaneEntry>) {
        let Some(&tab_id) = self.position_index.get(&position) else {
            self.orphan_panes.insert(position, panes);
            return;
        };
        let slot = self.panes.entry(tab_id).or_default();
        for p in panes {
            self.pane_index.insert(p.pane_id, tab_id);
            slot.insert(p.pane_id, p);
        }
    }

    /// O(1).
    pub fn tab_of_pane(&self, pane: PaneId) -> Option<TabId> {
        self.pane_index.get(&pane).copied()
    }

    /// O(1) + O(log `P_tab`).
    pub fn pane(&self, pane: PaneId) -> Option<&PaneEntry> {
        let tab = self.pane_index.get(&pane)?;
        self.panes.get(tab)?.get(&pane)
    }

    /// Full snapshot. Output is O(T + P) by nature.
    pub fn snapshot(&self) -> Topology {
        let tabs = self
            .tabs
            .values()
            .map(|t| TabInfo {
                tab_id: t.tab_id,
                position: t.position,
                name: t.name.clone(),
                active: t.active,
                panes: self
                    .panes
                    .get(&t.tab_id)
                    .map(|ps| ps.values().map(to_pane_info).collect())
                    .unwrap_or_default(),
            })
            .collect();
        Topology {
            generation: self.generation,
            tabs,
        }
    }
}

fn to_pane_info(p: &PaneEntry) -> PaneInfo {
    PaneInfo {
        pane_id: p.pane_id,
        title: p.title.clone(),
        geometry: p.geometry,
        command: p.command.clone(),
        is_focused: p.is_focused,
        is_floating: p.is_floating,
        exited: p.exited,
        exit_status: p.exit_status,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(id: u32, pos: u32) -> TabEntry {
        TabEntry {
            tab_id: TabId(id),
            position: pos,
            name: format!("t{id}"),
            active: pos == 0,
        }
    }

    fn pane(id: u32) -> PaneEntry {
        PaneEntry {
            pane_id: PaneId(id),
            title: format!("p{id}"),
            geometry: Geometry::default(),
            command: None,
            is_focused: false,
            is_floating: false,
            exited: false,
            exit_status: None,
            cursor: None,
        }
    }

    #[test]
    fn indexes_panes_by_tab_id() {
        let mut c = TopologyCache::default();
        c.apply_tabs([tab(10, 0), tab(20, 1)]);
        c.apply_panes([(0, vec![pane(1), pane(2)]), (1, vec![pane(3)])]);
        assert_eq!(c.tab_of_pane(PaneId(3)), Some(TabId(20)));
        assert_eq!(c.pane(PaneId(2)).map(|p| p.title.as_str()), Some("p2"));
        let snap = c.snapshot();
        assert_eq!(snap.tabs.len(), 2);
        assert_eq!(snap.tabs[0].panes.len(), 2);
        assert_eq!(snap.generation, 2);
    }

    #[test]
    fn panes_before_tabs_are_adopted() {
        let mut c = TopologyCache::default();
        c.apply_panes([(0, vec![pane(7)])]);
        assert_eq!(c.tab_of_pane(PaneId(7)), None);
        c.apply_tabs([tab(5, 0)]);
        assert_eq!(c.tab_of_pane(PaneId(7)), Some(TabId(5)));
    }

    #[test]
    fn closed_tab_drops_its_panes() {
        let mut c = TopologyCache::default();
        c.apply_tabs([tab(1, 0), tab(2, 1)]);
        c.apply_panes([(0, vec![pane(1)]), (1, vec![pane(2)])]);
        c.apply_tabs([tab(1, 0)]);
        assert_eq!(c.tab_of_pane(PaneId(2)), None);
        assert!(c.pane(PaneId(1)).is_some());
    }
}
