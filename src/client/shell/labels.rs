//! Workspace and tab labels composed from snapshot facts.
//!
//! One rule serves the spaces panel, the agent panel, the tab bar, and the
//! mobile chrome: a manual label is shown only while an agent is detected in
//! the tab (for a workspace: in its first tab); otherwise the automatic label
//! `<symbol> <place> · <app>` is shown. A server that predates these facts
//! sends no place and no app, and the existing label is kept.

use std::borrow::Cow;

pub(crate) use crate::auto_label::LabelFacts;
use crate::auto_label::{compose_label_with_id, display_label, non_empty};
use crate::protocol::{ClientShellSnapshot, ClientShellTab, ClientShellWorkspace};

/// Workspace metadata token holding the workspace symbol.
pub(crate) const SYMBOL_TOKEN: &str = "symbol";

/// Facts of `tab`; the symbol belongs to the tab's workspace.
pub(crate) fn tab_facts<'a>(symbol: Option<&'a str>, tab: &'a ClientShellTab) -> LabelFacts<'a> {
    LabelFacts::new(
        symbol,
        tab.place.as_deref(),
        tab.agent_label.as_deref(),
        tab.foreground_process.as_deref(),
    )
}

/// Application of a tab: the detected agent while there is one, otherwise the
/// foreground process of the tab's focused pane.
pub(crate) fn tab_app(tab: &ClientShellTab) -> Option<&str> {
    tab_facts(None, tab).app
}

/// Whether an agent is detected in `tab`.
pub(crate) fn tab_has_agent(tab: &ClientShellTab) -> bool {
    non_empty(tab.agent_label.as_deref()).is_some()
}

pub(crate) fn workspace_symbol(workspace: &ClientShellWorkspace) -> Option<&str> {
    workspace
        .tokens
        .iter()
        .find(|(key, _)| key == SYMBOL_TOKEN)
        .and_then(|(_, value)| non_empty(Some(value.as_str())))
}

/// Label of `tab` by the shared rule; `symbol` is the workspace symbol.
pub(crate) fn tab_label<'a>(symbol: Option<&str>, tab: &'a ClientShellTab) -> Cow<'a, str> {
    display_label(
        tab.custom_label.then_some(tab.label.as_str()),
        tab_has_agent(tab),
        tab_facts(symbol, tab).auto_label().map(Cow::Owned),
        &tab.label,
    )
}

/// Whether `tab` carries the facts of the automatic label, i.e. the server
/// sends them.
pub(crate) fn tab_has_facts(tab: &ClientShellTab) -> bool {
    tab.place.is_some() || tab_app(tab).is_some()
}

/// Whether the `tab` token names `tab` at all: a lone tab without a manual
/// label repeats its workspace and is left out.
pub(crate) fn tab_token_shown(tab: &ClientShellTab, workspace_tab_count: usize) -> bool {
    tab.custom_label || workspace_tab_count > 1
}

fn space_target_tab(tabs: &WorkspaceTabs) -> Option<usize> {
    if tabs.count < 2 {
        tabs.first
    } else {
        tabs.active_later.or(tabs.first)
    }
}

fn space_row_id(
    workspace_handle: Option<&str>,
    tab_handle: Option<&str>,
    pane_handle: Option<&str>,
    tab_count: usize,
) -> Option<String> {
    if let (Some(workspace), Some(tab), Some(pane)) = (workspace_handle, tab_handle, pane_handle) {
        return Some(format!("{workspace}:{tab}:{pane}"));
    }
    if tab_count < 2 {
        workspace_handle.map(str::to_owned)
    } else {
        workspace_handle
            .zip(tab_handle)
            .map(|(workspace, tab)| format!("{workspace}:{tab}"))
    }
}

fn space_auto_label_text(
    auto: Option<&str>,
    symbol: Option<&str>,
    row_id: Option<&str>,
) -> Option<String> {
    let auto = auto?;
    Some(match row_id {
        Some(id) => compose_label_with_id(auto, symbol, id),
        None => auto.to_owned(),
    })
}

fn scan_focused_pane_handle<'a>(
    snapshot: &'a ClientShellSnapshot,
    tab: &'a ClientShellTab,
) -> Option<&'a str> {
    if snapshot.focused_tab_id.as_deref() != Some(tab.tab_id.as_str()) {
        return None;
    }
    let focused = snapshot.focused_pane_id.as_deref()?;
    let mut count = 0;
    let mut found = false;
    for pane in &snapshot.panes {
        if pane.tab_id == tab.tab_id {
            count += 1;
            if pane.pane_id == focused {
                found = true;
            }
        }
    }
    if count > 1 && found {
        crate::workspace::public_pane_handle(&tab.workspace_id, focused)
    } else {
        None
    }
}

fn tab_pair_id(workspace_handle: Option<&str>, tab: &ClientShellTab) -> Option<String> {
    let workspace_handle = workspace_handle?;
    let tab_handle = crate::workspace::public_tab_handle(&tab.workspace_id, &tab.tab_id)?;
    Some(format!("{workspace_handle}:{tab_handle}"))
}

fn target_label(
    manual: Option<&str>,
    agent_alive: bool,
    auto: Option<&str>,
    symbol: Option<&str>,
    id: Option<&str>,
) -> Option<String> {
    let id = id?;
    if let (Some(manual), true) = (manual, agent_alive) {
        return Some(compose_label_with_id(manual, None, id));
    }
    let auto = auto?;
    Some(compose_label_with_id(auto, symbol, id))
}

fn tab_bar_id_with_pane(pair: Option<String>, pane_handle: Option<&str>) -> Option<String> {
    let pair = pair?;
    Some(match pane_handle {
        Some(handle) => format!("{pair}:{handle}"),
        None => pair,
    })
}

/// Tabs of one workspace as positions in `ClientShellSnapshot::tabs`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct WorkspaceTabs {
    first: Option<usize>,
    /// The active tab when it is not the first one.
    active_later: Option<usize>,
    count: usize,
}

impl WorkspaceTabs {
    fn scan(snapshot: &ClientShellSnapshot, workspace: &ClientShellWorkspace) -> Self {
        let mut tabs = Self::default();
        for (index, tab) in snapshot.tabs.iter().enumerate() {
            if tab.workspace_id == workspace.workspace_id {
                tabs.add(index, tab, workspace);
            }
        }
        tabs
    }

    fn add(&mut self, index: usize, tab: &ClientShellTab, workspace: &ClientShellWorkspace) {
        self.count += 1;
        if self.first.is_none() {
            self.first = Some(index);
        } else if tab.tab_id == workspace.active_tab_id {
            self.active_later = Some(index);
        }
    }
}

/// Tabs indexed by workspace and the automatic tab labels of one snapshot.
/// Built once when the snapshot is received, so render paths borrow labels
/// instead of scanning tabs and formatting per frame.
#[derive(Clone, Debug, Default)]
pub(crate) struct SnapshotLabels {
    boot_id: String,
    revision: u64,
    /// Parallel to `ClientShellSnapshot::workspaces`.
    workspaces: Vec<WorkspaceTabs>,
    /// Parallel to `ClientShellSnapshot::tabs`; the symbol is the workspace's.
    tab_auto_labels: Vec<Option<String>>,
    /// Parallel to `ClientShellSnapshot::workspaces`: ready Spaces workspace
    /// label with the workspace identifier, `None` means the base label.
    workspace_space_labels: Vec<Option<String>>,
    /// Parallel to `ClientShellSnapshot::workspaces`: ready Spaces
    /// `auto_label` of the row's tab with its identifier when applicable.
    workspace_space_auto_labels: Vec<Option<String>>,
    /// Parallel to `ClientShellSnapshot::workspaces`: identifier of the
    /// Spaces row (`7M`, `7M:2` or `7M:2:3`), `None` when no ID is shown.
    workspace_row_ids: Vec<Option<String>>,
    /// Parallel to `ClientShellSnapshot::workspaces`: canonical public handle.
    workspace_handles: Vec<Option<String>>,
    /// Parallel to `ClientShellSnapshot::tabs`: ready tab bar label with the
    /// workspace/tab pair and the focused pane when applicable.
    tab_bar_labels: Vec<Option<String>>,
}

impl SnapshotLabels {
    pub(crate) fn new(snapshot: &ClientShellSnapshot) -> Self {
        let workspace_index = snapshot
            .workspaces
            .iter()
            .enumerate()
            .map(|(index, workspace)| (workspace.workspace_id.as_str(), index))
            .collect::<std::collections::HashMap<_, _>>();
        let workspace_handles = snapshot
            .workspaces
            .iter()
            .map(|workspace| {
                crate::workspace::public_workspace_handle(&workspace.workspace_id)
                    .map(str::to_owned)
            })
            .collect::<Vec<_>>();
        let tab_index = snapshot
            .tabs
            .iter()
            .enumerate()
            .map(|(index, tab)| (tab.tab_id.as_str(), index))
            .collect::<std::collections::HashMap<_, _>>();
        let mut tab_pane_counts = vec![0usize; snapshot.tabs.len()];
        let mut focused_pane_tab = None;
        let focused_pane_id = snapshot.focused_pane_id.as_deref();
        for pane in &snapshot.panes {
            if let Some(&index) = tab_index.get(pane.tab_id.as_str()) {
                tab_pane_counts[index] += 1;
                if focused_pane_id == Some(pane.pane_id.as_str()) {
                    focused_pane_tab = Some(index);
                }
            }
        }

        let mut workspaces = vec![WorkspaceTabs::default(); snapshot.workspaces.len()];
        let mut tab_auto_labels = Vec::with_capacity(snapshot.tabs.len());
        let mut tab_pane_handles = Vec::with_capacity(snapshot.tabs.len());
        let mut tab_bar_labels = Vec::with_capacity(snapshot.tabs.len());
        for (index, tab) in snapshot.tabs.iter().enumerate() {
            let workspace_index_for_tab = workspace_index.get(tab.workspace_id.as_str()).copied();
            let workspace = workspace_index_for_tab.map(|workspace_index| {
                let workspace = &snapshot.workspaces[workspace_index];
                workspaces[workspace_index].add(index, tab, workspace);
                workspace
            });
            let symbol = workspace.and_then(workspace_symbol);
            let auto = tab_facts(symbol, tab).auto_label();
            let pair = tab_pair_id(
                workspace_index_for_tab
                    .and_then(|index| workspace_handles.get(index))
                    .and_then(|handle| handle.as_deref()),
                tab,
            );
            let manual = tab.custom_label.then_some(tab.label.as_str());
            let agent_alive = tab_has_agent(tab);
            let pane_handle = if focused_pane_tab == Some(index)
                && snapshot.focused_tab_id.as_deref() == Some(tab.tab_id.as_str())
                && tab_pane_counts.get(index).copied().unwrap_or(0) > 1
            {
                focused_pane_id
                    .and_then(|id| crate::workspace::public_pane_handle(&tab.workspace_id, id))
            } else {
                None
            };
            tab_pane_handles.push(pane_handle);
            let bar_id = tab_bar_id_with_pane(pair, pane_handle);
            tab_bar_labels.push(target_label(
                manual,
                agent_alive,
                auto.as_deref(),
                symbol,
                bar_id.as_deref(),
            ));
            tab_auto_labels.push(auto);
        }

        let workspace_row_ids = workspaces
            .iter()
            .enumerate()
            .map(|(index, tabs)| {
                let workspace_handle = workspace_handles
                    .get(index)
                    .and_then(|handle| handle.as_deref());
                let target = space_target_tab(tabs);
                let tab_handle = target
                    .and_then(|tab_index| snapshot.tabs.get(tab_index))
                    .and_then(|tab| {
                        crate::workspace::public_tab_handle(&tab.workspace_id, &tab.tab_id)
                    });
                let pane_handle = target
                    .and_then(|tab_index| tab_pane_handles.get(tab_index))
                    .copied()
                    .flatten();
                space_row_id(workspace_handle, tab_handle, pane_handle, tabs.count)
            })
            .collect::<Vec<_>>();
        let workspace_space_auto_labels = snapshot
            .workspaces
            .iter()
            .enumerate()
            .map(|(index, workspace)| {
                let tabs = workspaces[index];
                let target = space_target_tab(&tabs);
                let auto = target
                    .and_then(|tab_index| tab_auto_labels.get(tab_index))
                    .and_then(|label| label.as_deref());
                space_auto_label_text(
                    auto,
                    workspace_symbol(workspace),
                    workspace_row_ids.get(index).and_then(|id| id.as_deref()),
                )
            })
            .collect::<Vec<_>>();
        let workspace_space_labels = snapshot
            .workspaces
            .iter()
            .enumerate()
            .map(|(index, workspace)| {
                let tabs = workspaces[index];
                let target = space_target_tab(&tabs);
                let tab = target.and_then(|tab_index| snapshot.tabs.get(tab_index));
                let manual = if tabs.count < 2 {
                    workspace.custom_label.then_some(workspace.label.as_str())
                } else {
                    tab.and_then(|tab| tab.custom_label.then_some(tab.label.as_str()))
                };
                let auto = target
                    .and_then(|tab_index| tab_auto_labels.get(tab_index))
                    .and_then(|label| label.as_deref());
                let agent_alive = tab.is_some_and(tab_has_agent);
                target_label(
                    manual,
                    agent_alive,
                    auto,
                    workspace_symbol(workspace),
                    workspace_row_ids.get(index).and_then(|id| id.as_deref()),
                )
            })
            .collect::<Vec<_>>();
        Self {
            boot_id: snapshot.boot_id.clone(),
            revision: snapshot.revision,
            workspaces,
            tab_auto_labels,
            workspace_space_labels,
            workspace_space_auto_labels,
            workspace_row_ids,
            workspace_handles,
            tab_bar_labels,
        }
    }

    fn describes(&self, snapshot: &ClientShellSnapshot) -> bool {
        self.revision == snapshot.revision
            && self.workspaces.len() == snapshot.workspaces.len()
            && self.workspace_space_labels.len() == snapshot.workspaces.len()
            && self.workspace_space_auto_labels.len() == snapshot.workspaces.len()
            && self.workspace_row_ids.len() == snapshot.workspaces.len()
            && self.workspace_handles.len() == snapshot.workspaces.len()
            && self.tab_auto_labels.len() == snapshot.tabs.len()
            && self.tab_bar_labels.len() == snapshot.tabs.len()
            && self.boot_id == snapshot.boot_id
    }
}

/// A snapshot with its [`SnapshotLabels`] when they describe it; without them
/// every lookup falls back to scanning the snapshot.
#[derive(Clone, Copy)]
pub(crate) struct LabeledSnapshot<'a> {
    pub(crate) snapshot: &'a ClientShellSnapshot,
    labels: Option<&'a SnapshotLabels>,
}

impl<'a> LabeledSnapshot<'a> {
    pub(crate) fn new(
        snapshot: &'a ClientShellSnapshot,
        labels: Option<&'a SnapshotLabels>,
    ) -> Self {
        Self {
            snapshot,
            labels: labels.filter(|labels| labels.describes(snapshot)),
        }
    }

    /// The snapshot with the labels its endpoint cached for it, if any.
    pub(crate) fn of_endpoint(
        snapshot: &'a ClientShellSnapshot,
        endpoints: &'a [super::ClientShellEndpoint],
        endpoint_id: &super::ClientEndpointId,
    ) -> Self {
        Self::new(
            snapshot,
            endpoints
                .iter()
                .find(|endpoint| &endpoint.endpoint_id == endpoint_id)
                .map(|endpoint| &endpoint.labels),
        )
    }

    fn workspace_tabs(self, workspace_index: usize) -> WorkspaceTabs {
        match self.labels {
            Some(labels) => labels
                .workspaces
                .get(workspace_index)
                .copied()
                .unwrap_or_default(),
            None => self
                .snapshot
                .workspaces
                .get(workspace_index)
                .map(|workspace| WorkspaceTabs::scan(self.snapshot, workspace))
                .unwrap_or_default(),
        }
    }

    pub(crate) fn tab_count(self, workspace_index: usize) -> usize {
        self.workspace_tabs(workspace_index).count
    }

    /// Index in `ClientShellSnapshot::tabs` of the tab shown in the Spaces row.
    fn space_target_tab_index(self, workspace_index: usize) -> Option<usize> {
        let tabs = self.workspace_tabs(workspace_index);
        space_target_tab(&tabs)
    }

    fn tab_auto_label(self, tab_index: usize) -> Option<Cow<'a, str>> {
        match self.labels {
            Some(labels) => labels
                .tab_auto_labels
                .get(tab_index)?
                .as_deref()
                .map(Cow::Borrowed),
            None => {
                let tab = self.snapshot.tabs.get(tab_index)?;
                let symbol = self
                    .snapshot
                    .workspaces
                    .iter()
                    .find(|workspace| workspace.workspace_id == tab.workspace_id)
                    .and_then(workspace_symbol);
                tab_facts(symbol, tab).auto_label().map(Cow::Owned)
            }
        }
    }

    /// Label of the tab at `tab_index` by the shared rule.
    pub(crate) fn tab_label(self, tab_index: usize) -> Cow<'a, str> {
        let Some(tab) = self.snapshot.tabs.get(tab_index) else {
            return Cow::Borrowed("");
        };
        display_label(
            tab.custom_label.then_some(tab.label.as_str()),
            tab_has_agent(tab),
            self.tab_auto_label(tab_index),
            &tab.label,
        )
    }

    /// Facts of the workspace, taken from its first tab.
    pub(crate) fn workspace_facts(self, workspace_index: usize) -> LabelFacts<'a> {
        let Some(workspace) = self.snapshot.workspaces.get(workspace_index) else {
            return LabelFacts::default();
        };
        let symbol = workspace_symbol(workspace);
        match self
            .workspace_tabs(workspace_index)
            .first
            .and_then(|index| self.snapshot.tabs.get(index))
        {
            Some(tab) => tab_facts(symbol, tab),
            None => LabelFacts {
                symbol,
                ..LabelFacts::default()
            },
        }
    }

    /// The `workspace` token: the manual label while an agent is alive in the
    /// first tab, otherwise the automatic label of the first tab, otherwise
    /// `fallback`.
    pub(crate) fn workspace_label(self, workspace_index: usize, fallback: &'a str) -> Cow<'a, str> {
        let Some(workspace) = self.snapshot.workspaces.get(workspace_index) else {
            return Cow::Borrowed(fallback);
        };
        let first = self.workspace_tabs(workspace_index).first;
        display_label(
            workspace.custom_label.then_some(workspace.label.as_str()),
            first
                .and_then(|index| self.snapshot.tabs.get(index))
                .is_some_and(tab_has_agent),
            first.and_then(|index| self.tab_auto_label(index)),
            fallback,
        )
    }

    fn scan_tab_pair(self, tab: &ClientShellTab) -> Option<String> {
        let workspace = self
            .snapshot
            .workspaces
            .iter()
            .find(|workspace| workspace.workspace_id == tab.workspace_id)?;
        let handle = crate::workspace::public_workspace_handle(&workspace.workspace_id);
        tab_pair_id(handle, tab)
    }

    fn scan_space_row_id(self, workspace_index: usize) -> Option<String> {
        let workspace = self.snapshot.workspaces.get(workspace_index)?;
        let tabs = self.workspace_tabs(workspace_index);
        let target = space_target_tab(&tabs);
        let tab = target.and_then(|index| self.snapshot.tabs.get(index));
        let ws_handle = crate::workspace::public_workspace_handle(&workspace.workspace_id);
        let tab_handle =
            tab.and_then(|tab| crate::workspace::public_tab_handle(&tab.workspace_id, &tab.tab_id));
        let pane_handle = tab.and_then(|tab| scan_focused_pane_handle(self.snapshot, tab));
        space_row_id(ws_handle, tab_handle, pane_handle, tabs.count)
    }

    fn scan_space_workspace_label(self, workspace_index: usize) -> Option<String> {
        let workspace = self.snapshot.workspaces.get(workspace_index)?;
        let tabs = self.workspace_tabs(workspace_index);
        let target = space_target_tab(&tabs);
        let tab = target.and_then(|index| self.snapshot.tabs.get(index));
        let row_id = self.scan_space_row_id(workspace_index);
        let manual = if tabs.count < 2 {
            workspace.custom_label.then_some(workspace.label.as_str())
        } else {
            tab.and_then(|tab| tab.custom_label.then_some(tab.label.as_str()))
        };
        let auto = target.and_then(|index| self.tab_auto_label(index));
        target_label(
            manual,
            tab.is_some_and(tab_has_agent),
            auto.as_deref(),
            workspace_symbol(workspace),
            row_id.as_deref(),
        )
    }

    fn scan_tab_bar_label(self, tab_index: usize) -> Option<String> {
        let tab = self.snapshot.tabs.get(tab_index)?;
        let workspace = self
            .snapshot
            .workspaces
            .iter()
            .find(|workspace| workspace.workspace_id == tab.workspace_id)?;
        let symbol = workspace_symbol(workspace);
        let auto = self.tab_auto_label(tab_index);
        let pair = self.scan_tab_pair(tab);
        let focused_pane_id = self.snapshot.focused_pane_id.as_deref();
        let pane_handle = if self.snapshot.focused_tab_id.as_deref() == Some(tab.tab_id.as_str())
            && self
                .snapshot
                .panes
                .iter()
                .filter(|pane| pane.tab_id == tab.tab_id)
                .count()
                > 1
        {
            focused_pane_id
                .filter(|id| {
                    self.snapshot
                        .panes
                        .iter()
                        .any(|pane| pane.pane_id == *id && pane.tab_id == tab.tab_id)
                })
                .and_then(|id| crate::workspace::public_pane_handle(&tab.workspace_id, id))
        } else {
            None
        };
        let id = tab_bar_id_with_pane(pair, pane_handle);
        let manual = tab.custom_label.then_some(tab.label.as_str());
        target_label(
            manual,
            tab_has_agent(tab),
            auto.as_deref(),
            symbol,
            id.as_deref(),
        )
    }

    /// Facts of the tab described by the Spaces row: first tab for a
    /// single-tab workspace, active tab for a multi-tab workspace; symbol is
    /// the workspace's symbol.
    pub(crate) fn space_row_facts(self, workspace_index: usize) -> LabelFacts<'a> {
        let Some(workspace) = self.snapshot.workspaces.get(workspace_index) else {
            return LabelFacts::default();
        };
        if self.tab_count(workspace_index) < 2 {
            return self.workspace_facts(workspace_index);
        }
        let symbol = workspace_symbol(workspace);
        match self
            .space_target_tab_index(workspace_index)
            .and_then(|index| self.snapshot.tabs.get(index))
        {
            Some(tab) => tab_facts(symbol, tab),
            None => LabelFacts {
                symbol,
                ..LabelFacts::default()
            },
        }
    }

    /// Identifier shown in the Spaces row (`7M`, `7M:2`, `7M:2:3`).
    pub(crate) fn space_row_identifier(self, workspace_index: usize) -> Option<Cow<'a, str>> {
        if let Some(labels) = self.labels {
            return labels
                .workspace_row_ids
                .get(workspace_index)
                .and_then(|id| id.as_deref())
                .map(Cow::Borrowed);
        }
        self.scan_space_row_id(workspace_index).map(Cow::Owned)
    }

    fn space_row_base_label(self, workspace_index: usize, fallback: &'a str) -> Cow<'a, str> {
        if self.tab_count(workspace_index) < 2 {
            return self.workspace_label(workspace_index, fallback);
        }
        match self.space_target_tab_index(workspace_index) {
            Some(index) => self.tab_label(index),
            None => self.workspace_label(workspace_index, fallback),
        }
    }

    /// Ready label of the workspace row in Spaces with its identifier; the
    /// flag tells whether the identifier was applied.
    pub(crate) fn space_workspace_label(
        self,
        workspace_index: usize,
        fallback: &'a str,
    ) -> (Cow<'a, str>, bool) {
        if let Some(labels) = self.labels {
            if let Some(label) = labels
                .workspace_space_labels
                .get(workspace_index)
                .and_then(|label| label.as_deref())
            {
                return (Cow::Borrowed(label), true);
            }
            return (self.space_row_base_label(workspace_index, fallback), false);
        }
        if let Some(label) = self.scan_space_workspace_label(workspace_index) {
            return (Cow::Owned(label), true);
        }
        (self.space_row_base_label(workspace_index, fallback), false)
    }

    /// Automatic label of the tab shown in the Spaces row with the row
    /// identifier for the `auto_label` token of Spaces.
    pub(crate) fn space_auto_label(self, workspace_index: usize) -> Option<Cow<'a, str>> {
        if let Some(labels) = self.labels {
            return labels
                .workspace_space_auto_labels
                .get(workspace_index)
                .and_then(|label| label.as_deref())
                .map(Cow::Borrowed);
        }
        let workspace = self.snapshot.workspaces.get(workspace_index)?;
        let auto = self
            .space_target_tab_index(workspace_index)
            .and_then(|index| self.tab_auto_label(index))?;
        let row_id = self.scan_space_row_id(workspace_index);
        Some(match row_id {
            Some(id) => Cow::Owned(compose_label_with_id(
                &auto,
                workspace_symbol(workspace),
                &id,
            )),
            None => auto,
        })
    }

    /// Ready label of a tab in the tab bar: the workspace/tab pair and, for a
    /// current tab with several panes, the focused pane number.
    pub(crate) fn tab_bar_label(self, tab_index: usize) -> Cow<'a, str> {
        if let Some(labels) = self.labels {
            if let Some(label) = labels
                .tab_bar_labels
                .get(tab_index)
                .and_then(|label| label.as_deref())
            {
                return Cow::Borrowed(label);
            }
            return self.tab_label(tab_index);
        }
        if let Some(label) = self.scan_tab_bar_label(tab_index) {
            return Cow::Owned(label);
        }
        self.tab_label(tab_index)
    }
}

/// Label of `workspace` for chrome outside the spaces panel.
pub(crate) fn workspace_label<'a>(
    snapshot: &'a ClientShellSnapshot,
    workspace: &'a ClientShellWorkspace,
) -> Cow<'a, str> {
    let labeled = LabeledSnapshot::new(snapshot, None);
    snapshot
        .workspaces
        .iter()
        .position(|candidate| std::ptr::eq(candidate, workspace))
        .map(|index| labeled.workspace_label(index, &workspace.label))
        .unwrap_or_else(|| Cow::Borrowed(&workspace.label))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::schema::AgentStatus;

    fn tab(id: &str, custom: Option<&str>) -> ClientShellTab {
        ClientShellTab {
            tab_id: id.into(),
            workspace_id: "w1".into(),
            number: 1,
            label: custom.unwrap_or("2").into(),
            custom_label: custom.is_some(),
            zoomed: false,
            focused: false,
            agent_status: AgentStatus::Unknown,
            place: None,
            agent_label: None,
            foreground_process: None,
        }
    }

    #[test]
    fn tab_app_prefers_detected_agent_over_foreground_process() {
        let mut tab = tab("t", None);
        tab.foreground_process = Some("nvim".into());
        assert_eq!(tab_app(&tab), Some("nvim"));
        assert!(!tab_has_agent(&tab));
        tab.agent_label = Some("claude".into());
        assert_eq!(tab_app(&tab), Some("claude"));
        assert!(tab_has_agent(&tab));
        tab.agent_label = Some(String::new());
        assert_eq!(tab_app(&tab), Some("nvim"));
    }

    #[test]
    fn tab_label_follows_the_shared_rule() {
        let mut tab = tab("t", Some("review"));
        tab.place = Some("herdr".into());
        tab.foreground_process = Some("nvim".into());
        assert_eq!(tab_label(Some("🦦"), &tab), "🦦 herdr · nvim");
        tab.agent_label = Some("claude".into());
        assert_eq!(tab_label(Some("🦦"), &tab), "review");
        tab.custom_label = false;
        tab.label = "2".into();
        assert_eq!(tab_label(None, &tab), "herdr · claude");
        // A server without label facts keeps the existing label.
        let old = self::tab("t", None);
        assert_eq!(tab_label(Some("🦦"), &old), "2");
        assert!(!tab_has_facts(&old));
    }
}
