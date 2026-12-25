//! Live Neural Flow: devices → workspaces → sessions (`buildTopologyGraph`
//! in `dashboardModel.js`, `renderTopology` / `layoutTopologyLinks` in
//! `dashboard.js`, the travelling light of `topologyBeams.js`).
//!
//! The columns are laid out here rather than measured from the DOM: each
//! card has a fixed height (`.topo-node` padding, title, sub line and mini
//! bar), so the ports the rails join are known before paint.

use std::collections::{BTreeMap, BTreeSet};

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_core::session_live::ActivityState;

use super::flow_tip::{FlowTip, Source, SourceIcon};
use super::ui;
use super::work::{Accounting, Overview};
use super::{Drawer, Tip, compact, cost};
use crate::app::TokenMonitor;
use crate::i18n::t;
use crate::theme::{self, alpha, ts};
use crate::ui::tabular_nums;

/// `--topo-dur`
const FLOW_MS: f32 = 2900.;
/// `TOPOLOGY_HOP_DELAY`
const HOP_DELAY: [f32; 2] = [0.16, 0.62];
/// `TRAVEL_END` / `BEAM_END` (`topologyBeams.js`).
const TRAVEL_END: f32 = 0.22;
const BEAM_END: f32 = 0.25;
/// Card heights: `.topo-node` (8px padding, border, title, 4px gaps, sub,
/// mini bar) and the endpoint card (no bar).
const NODE_H: f32 = 57.;
const END_H: f32 = 50.;
/// The narrow view's extra line (title over value).
const NARROW_LINE: f32 = 17.;

/// A card's height in `col` (narrow cards stack the value under the title).
fn node_h(col: usize, narrow: bool) -> f32 {
    (if col == 2 { END_H } else { NODE_H }) + if narrow { NARROW_LINE } else { 0. }
}
const NODE_GAP: f32 = 8.;
const HEAD_H: f32 = 18.;
const COL_MAX: f32 = 292.;

#[derive(Debug, Clone, Default)]
struct DeviceNode {
    id: String,
    name: String,
    icon: &'static str,
    tokens: u64,
    share: f64,
    active: usize,
    stale: bool,
    sub: String,
    tool_colors: Vec<Rgba>,
    cost: f64,
    unpriced: u64,
    accounting: Accounting,
    active_workspace: String,
    /// `topClients`: canonical client and tokens, largest first.
    top_clients: Vec<(String, u64)>,
    /// `cardRateSamples[id]`: the last live reading and whether it is idle.
    rate: Option<(f64, bool)>,
}

impl DeviceNode {
    /// `liveTokPerSec`
    fn live_rate(&self) -> f64 {
        self.rate.filter(|(_, idle)| !idle).map_or(0., |(speed, _)| speed)
    }
}

#[derive(Debug, Clone, Default)]
struct HubNode {
    id: String,
    name: String,
    general: bool,
    tokens: u64,
    cost: f64,
    unpriced: u64,
    active: usize,
    marks: Vec<(String, Option<f64>)>,
    tool_colors: Vec<Rgba>,
    key: String,
    /// `activeSessionCount`: the workspace's own, else counted here.
    active_sessions: usize,
    /// `clientTokens` of a hub without a workspace rollup.
    client_tokens: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Default)]
struct EndNode {
    id: String,
    hub: String,
    title: String,
    client: String,
    state: ActivityState,
    tokens: u64,
    cost: f64,
    unpriced: u64,
    /// `sessionModelMetadataLabel`, for the tooltip.
    sub: String,
    /// The card's model, else its client (`modelOrClient`).
    model: String,
    /// `sessionReasoningEffortForRow`
    effort: String,
    context: Option<tm_core::session_live::ContextReading>,
    project: String,
    /// `deviceId`: the only device its members ran on, as an index into
    /// `Graph::devices`.
    owner: Option<usize>,
    /// `sessionGroupBadgeLabel`
    badge: String,
    /// `isAutomatedSessionGroup`: a background-review or bot group.
    automated: bool,
}

impl EndNode {
    /// `topologyEndpointSubHtml`: the model or client, the effort and the
    /// group's count, each empty when absent.
    fn sub_parts(&self) -> [&str; 3] {
        [&self.model, &self.effort, if self.automated { "" } else { &self.badge }]
    }

    /// The card's right-hand slot when it has no context reading: an
    /// automated group's run count, else the cost.
    fn right(&self) -> String {
        if self.automated { self.badge.clone() } else { cost(self.cost, self.unpriced) }
    }
}

#[derive(Debug, Clone)]
struct Edge {
    from: usize,
    to: usize,
    hop: usize,
    active: bool,
    color: Rgba,
    share: f32,
    /// `deviceIds` of a workspace -> session edge: the devices the session
    /// ran on (indexes into `Graph::devices`).
    devices: Vec<usize>,
}

#[derive(Debug, Clone, Default)]
struct Graph {
    /// `mode: 'tools'`: Devices -> Tools -> Models (no session data).
    tools: bool,
    devices: Vec<DeviceNode>,
    hubs: Vec<HubNode>,
    ends: Vec<EndNode>,
    edges: Vec<Edge>,
}

/// A device's `topClients`.
fn top_clients(m: &super::work::Machine) -> Vec<(String, u64)> {
    let mut clients: BTreeMap<String, u64> = BTreeMap::new();
    for (c, t) in &m.period.clients {
        *clients.entry(super::model::canonical_client(c).to_string()).or_default() += t;
    }
    let mut top: Vec<(String, u64)> = clients.into_iter().filter(|(_, t)| *t > 0).collect();
    top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    top.truncate(3);
    top
}

fn live(state: ActivityState) -> bool {
    matches!(state, ActivityState::Running | ActivityState::Waiting)
}

/// `buildTopologyGraph(overview)` in session mode.
/// `rates`: each device's live reading.
fn build_graph(o: &Overview, local_id: &str, rates: &BTreeMap<String, (f64, bool)>) -> Graph {
    let mut devices: Vec<DeviceNode> = o
        .machines
        .iter()
        // `overview.activeMachine`: a selected device stands alone.
        .filter(|m| o.selected_device.as_ref().is_none_or(|id| *id == m.device_id))
        .map(|m| DeviceNode {
            id: m.device_id.clone(),
            name: m.name.clone(),
            icon: m.kind.icon_path(),
            tokens: m.tokens,
            share: if o.has_shares { m.share } else { 0. },
            active: m.active_sessions,
            stale: m.stale,
            sub: m.card_project.clone(),
            tool_colors: Vec::new(),
            cost: m.cost,
            unpriced: m.period.unpriced_tokens,
            accounting: m.accounting,
            active_workspace: m.active_workspace.clone(),
            top_clients: top_clients(m),
            rate: rates.get(&m.device_id).copied(),
        })
        .collect();
    devices.sort_by(|a, b| {
        b.active
            .cmp(&a.active)
            .then(b.live_rate().total_cmp(&a.live_rate()))
            .then(b.tokens.cmp(&a.tokens))
            .then_with(|| a.name.cmp(&b.name))
    });
    devices.truncate(32);
    if devices.is_empty() && (o.tokens > 0 || !o.sessions.is_empty()) {
        devices.push(DeviceNode {
            id: "local".into(),
            name: "Local".into(),
            icon: tm_core::device::DeviceKind::Desktop.icon_path(),
            tokens: o.tokens,
            share: if o.has_shares { 1. } else { 0. },
            active: o.sessions.iter().filter(|s| live(s.activity_state)).count(),
            stale: false,
            sub: super::work::card_project(&o.sessions),
            tool_colors: Vec::new(),
            cost: o.cost,
            unpriced: o.unpriced,
            accounting: o.accounting,
            active_workspace: o.workspaces.first().map(|w| w.name.clone()).unwrap_or_default(),
            top_clients: o.tools.iter().take(3).map(|r| (r.id.clone(), r.tokens)).collect(),
            rate: rates.get(local_id).copied(),
        });
    }
    if devices.is_empty() {
        return Graph::default();
    }
    if o.sessions.is_empty() && o.workspaces.is_empty() {
        return tools_graph(o, devices);
    }
    let single_local = devices.len() == 1;
    let ids: Vec<String> = devices.iter().map(|d| d.id.clone()).collect();
    let device_of = |source: Option<&tm_core::sessions::SourceDevice>| -> Option<usize> {
        match source {
            Some(d) if d.ambiguous => None,
            Some(d) => ids.iter().position(|x| *x == d.device_id),
            None if single_local => Some(0),
            None => ids.iter().position(|x| x == local_id),
        }
    };

    // Hubs ranked by live activity, then volume.
    let ws_by_key: BTreeMap<&str, &super::work::Workspace> = o.workspaces.iter().map(|w| (w.key.as_str(), w)).collect();
    let mut hubs: BTreeMap<String, HubNode> = BTreeMap::new();
    let mut session_tokens: BTreeMap<String, u64> = BTreeMap::new();
    let mut link_colors: BTreeMap<(usize, String), BTreeSet<u32>> = BTreeMap::new();
    let mut link_tokens: BTreeMap<(usize, String), u64> = BTreeMap::new();
    let mut device_tools: BTreeMap<usize, BTreeMap<String, usize>> = BTreeMap::new();
    let to_hex = |c: Rgba| ((c.r * 255.) as u32) << 16 | ((c.g * 255.) as u32) << 8 | (c.b * 255.) as u32;
    for s in &o.sessions {
        let members: Vec<&tm_core::sessions::SessionRow> =
            if s.group_rows.is_empty() { vec![s] } else { s.group_rows.iter().collect() };
        let mut counted = BTreeSet::new();
        for m in members {
            let key = tm_core::projects::canonical_project_key(&m.project_label);
            if key.is_empty() {
                continue;
            }
            let hub_id = format!("ws:{key}");
            let ws = ws_by_key.get(key.as_str());
            let hub = hubs.entry(hub_id.clone()).or_insert_with(|| HubNode {
                id: hub_id.clone(),
                name: ws.map(|w| w.name.clone()).unwrap_or_else(|| m.project_label.trim().to_string()),
                general: false,
                tokens: ws.map(|w| w.tokens).unwrap_or(0),
                cost: ws.map(|w| w.cost).unwrap_or(0.),
                unpriced: ws.map(|w| w.unpriced).unwrap_or(0),
                active: 0,
                marks: ws.map(|w| w.marks.clone()).unwrap_or_default(),
                tool_colors: Vec::new(),
                key: key.clone(),
                active_sessions: ws.map(|w| w.active_sessions).unwrap_or(0),
                client_tokens: BTreeMap::new(),
            });
            *session_tokens.entry(hub_id.clone()).or_default() += m.value;
            if ws.is_none() {
                hub.tokens += m.value;
                hub.cost += m.cost;
                hub.unpriced += m.unpriced;
                if !m.client.is_empty() {
                    *hub.client_tokens.entry(m.client.clone()).or_default() += m.value;
                }
            }
            let dev = device_of(m.source_device.as_ref());
            if let Some(d) = dev {
                *link_tokens.entry((d, hub_id.clone())).or_default() += m.value;
            }
            if live(m.activity_state) {
                let color = ui::display_color(ui::client_color(super::model::canonical_client(&m.client)));
                if !hub.tool_colors.contains(&color) {
                    hub.tool_colors.push(color);
                }
                if let Some(d) = dev {
                    link_colors.entry((d, hub_id.clone())).or_default().insert(to_hex(color));
                    *device_tools.entry(d).or_default().entry(m.client.clone()).or_default() += 1;
                }
                if counted.insert(hub_id.clone()) {
                    hub.active += 1;
                    if ws.is_none() {
                        hub.active_sessions += 1;
                    }
                }
            }
        }
    }
    for ws in &o.workspaces {
        let id = format!("ws:{}", ws.key);
        hubs.entry(id.clone()).or_insert_with(|| HubNode {
            id,
            name: ws.name.clone(),
            general: ws.name.trim().is_empty(),
            tokens: ws.tokens,
            cost: ws.cost,
            unpriced: ws.unpriced,
            active: 0,
            marks: ws.marks.clone(),
            tool_colors: Vec::new(),
            key: ws.key.clone(),
            active_sessions: ws.active_sessions,
            client_tokens: BTreeMap::new(),
        });
    }
    let mut hubs: Vec<HubNode> = hubs.into_values().collect();
    hubs.sort_by(|a, b| {
        b.active
            .cmp(&a.active)
            .then(b.tokens.cmp(&a.tokens))
            .then(session_tokens.get(&b.id).cmp(&session_tokens.get(&a.id)))
    });
    hubs.truncate(32);
    for (i, d) in devices.iter_mut().enumerate() {
        let mut tools: Vec<(String, usize)> = device_tools.remove(&i).unwrap_or_default().into_iter().collect();
        tools.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        d.tool_colors = tools.iter().map(|(c, _)| ui::display_color(ui::client_color(c))).take(3).collect();
    }

    let ends: Vec<EndNode> = o
        .sessions
        .iter()
        .filter_map(|s| {
            let key = tm_core::projects::canonical_project_key(&s.project_label);
            let hub = format!("ws:{key}");
            let visible = !key.is_empty() && hubs.iter().any(|h| h.id == hub);
            let members = if s.group_rows.is_empty() { std::slice::from_ref(s) } else { s.group_rows.as_slice() };
            // Unknown owners disqualify the group label.
            let owners: BTreeSet<Option<usize>> = members.iter().map(|m| device_of(m.source_device.as_ref())).collect();
            let ambiguous = s.source_device.as_ref().is_some_and(|d| d.ambiguous);
            let automated = (s.background_review || s.grok_bot) && !s.group_rows.is_empty();
            let latest = s.latest_model.as_deref().unwrap_or_default();
            let model = if s.model_label.is_empty() { latest } else { &s.model_label };
            let effort = s.shown_effort().unwrap_or_default();
            (key.is_empty() || visible).then(|| EndNode {
                id: s.key.clone(),
                hub: if visible { hub } else { String::new() },
                title: s.name.clone(),
                client: s.client.clone(),
                state: s.activity_state,
                tokens: s.value,
                cost: s.cost,
                unpriced: s.unpriced,
                sub: [model, effort].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" · "),
                model: end_model(model, &s.name, if automated { "" } else { &s.client_label }),
                effort: effort.to_string(),
                context: s.context,
                project: s.project_label.clone(),
                owner: owners.first().copied().flatten().filter(|_| owners.len() == 1 && !ambiguous),
                badge: super::drawer::group_badge(s),
                automated,
            })
        })
        .take(40)
        .collect();

    // The devices of each session's members in its own workspace.
    let end_devices: BTreeMap<String, Vec<usize>> = o
        .sessions
        .iter()
        .map(|s| {
            let hub = tm_core::projects::canonical_project_key(&s.project_label);
            let members = if s.group_rows.is_empty() { std::slice::from_ref(s) } else { s.group_rows.as_slice() };
            let set: BTreeSet<usize> = members
                .iter()
                .filter(|m| tm_core::projects::canonical_project_key(&m.project_label) == hub)
                .filter_map(|m| device_of(m.source_device.as_ref()))
                .collect();
            (s.key.clone(), set.into_iter().collect())
        })
        .collect();

    let mut edges = Vec::new();
    for ((d, hub_id), tokens) in &link_tokens {
        let Some(h) = hubs.iter().position(|h| &h.id == hub_id) else {
            continue;
        };
        let colors = link_colors.get(&(*d, hub_id.clone()));
        let active = colors.is_some();
        let color = colors
            .and_then(|c| c.iter().next())
            .map(|hex| rgb(*hex))
            .unwrap_or_else(|| hubs[h].tool_colors.first().copied().unwrap_or(theme::accent()));
        let dev_tokens = devices[*d].tokens.max(1);
        edges.push(Edge {
            from: *d,
            to: h,
            hop: 1,
            active,
            color,
            share: (*tokens as f32 / dev_tokens as f32).min(1.),
            devices: Vec::new(),
        });
    }
    for (i, e) in ends.iter().enumerate() {
        let Some(h) = hubs.iter().position(|h| h.id == e.hub) else {
            continue;
        };
        let hub_tokens = hubs[h].tokens.max(1);
        edges.push(Edge {
            from: h,
            to: i,
            hop: 2,
            active: live(e.state),
            color: ui::display_color(ui::client_color(&e.client)),
            share: (e.tokens as f32 / hub_tokens as f32).min(1.),
            devices: end_devices.get(&e.id).cloned().unwrap_or_default(),
        });
    }
    Graph { tools: false, devices, hubs, ends, edges }
}

/// `buildTopologyGraph`'s fallback without workspace or session data:
/// Devices -> Tools -> Models (dashboardModel.js:2737).
fn tools_graph(o: &Overview, devices: Vec<DeviceNode>) -> Graph {
    let hubs: Vec<HubNode> = o
        .tools
        .iter()
        .filter(|r| r.tokens > 0)
        .take(32)
        .map(|r| HubNode {
            id: format!("tool:{}", r.id),
            name: r.label.clone(),
            general: false,
            tokens: r.tokens,
            cost: r.cost,
            unpriced: r.unpriced,
            active: 0,
            marks: vec![(r.id.clone(), None)],
            tool_colors: vec![ui::display_color(ui::client_color(&r.id))],
            key: r.id.clone(),
            active_sessions: 0,
            client_tokens: BTreeMap::new(),
        })
        .collect();
    let ends: Vec<EndNode> = o
        .models
        .iter()
        .filter(|m| m.tokens > 0)
        .take(40)
        .map(|m| EndNode {
            id: m.id.clone(),
            hub: String::new(),
            title: m.label.clone(),
            client: m.vendor.unwrap_or_default().to_string(),
            state: ActivityState::Idle,
            tokens: m.tokens,
            cost: m.cost,
            unpriced: m.unpriced,
            sub: String::new(),
            model: end_model(&m.id, &m.label, m.vendor.unwrap_or_default()),
            effort: String::new(),
            context: None,
            project: String::new(),
            owner: None,
            badge: String::new(),
            automated: false,
        })
        .collect();
    let mut edges = Vec::new();
    // `devToHub`: each device's top three tools; a device without its own
    // record links to every tool.
    let mut d2h: Vec<(usize, usize, u64)> = Vec::new();
    for (d, dev) in devices.iter().enumerate() {
        let machine = o.machines.iter().find(|m| m.device_id == dev.id);
        let matched: Vec<(usize, u64)> = dev
            .top_clients
            .iter()
            .filter_map(|(c, t)| hubs.iter().position(|h| &h.key == c).map(|h| (h, *t)))
            .collect();
        let list = if !matched.is_empty() {
            matched
        } else if machine.is_none() {
            hubs.iter().enumerate().map(|(h, hub)| (h, hub.tokens)).collect()
        } else {
            Vec::new()
        };
        d2h.extend(list.into_iter().map(|(h, t)| (d, h, t)));
    }
    let max = d2h.iter().map(|e| e.2).max().unwrap_or(1).max(1);
    for (d, h, t) in d2h {
        edges.push(Edge {
            from: d,
            to: h,
            hop: 1,
            active: devices[d].live_rate() > 0.,
            color: hubs[h].tool_colors[0],
            share: t as f32 / max as f32,
            devices: Vec::new(),
        });
    }
    // `hubToEnd`: each tool's models.
    for (h, tool) in o.tools.iter().filter(|r| r.tokens > 0).take(32).enumerate() {
        for (model, tokens) in &tool.models {
            let Some(e) = ends.iter().position(|e| &e.id == model) else {
                continue;
            };
            let total = ends[e].tokens.max(1);
            edges.push(Edge {
                from: h,
                to: e,
                hop: 2,
                active: false,
                color: ui::display_color(ui::model_color(model)),
                share: (*tokens as f32 / total as f32).min(1.),
                devices: Vec::new(),
            });
        }
    }
    Graph { tools: true, devices, hubs, ends, edges }
}

/// The model a session or model card names: none that repeats its title,
/// where `client` stands in.
fn end_model(model: &str, title: &str, client: &str) -> String {
    if model.is_empty() || model == title { client } else { model }.to_string()
}

/// `displayPercent`
fn context_percent(c: &tm_core::session_live::ContextReading, show_used: bool) -> u32 {
    if show_used { c.percent_used } else { c.percent_left }
}

/// `workspaceDeviceRows(workspace, machines)`: a workspace total can include
/// rollups without an owner, so the device amounts are shown only when they
/// account for all of it.
fn workspace_devices(ws: &super::work::Workspace, machines: &[super::work::Machine]) -> Vec<(SourceIcon, String, u64)> {
    let mut rows: Vec<(SourceIcon, String, u64)> = machines
        .iter()
        .filter_map(|m| {
            let tokens = ws.device_tokens.get(&m.device_id).copied().unwrap_or(0);
            (tokens > 0).then(|| (SourceIcon::Device(m.kind.icon_path()), m.name.clone(), tokens))
        })
        .collect();
    if rows.iter().map(|r| r.2).sum::<u64>() != ws.tokens {
        return Vec::new();
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.2));
    rows
}

impl Graph {
    /// A node's key: `kind:id`.
    fn key(&self, col: usize, idx: usize) -> String {
        match col {
            0 => format!("device:{}", self.devices[idx].id),
            1 => format!("hub:{}", self.hubs[idx].id),
            _ => format!("endpoint:{}", self.ends[idx].id),
        }
    }

    /// The `(column, index)` of a node's key.
    fn find(&self, key: &str) -> Option<(usize, usize)> {
        let counts = [self.devices.len(), self.hubs.len(), self.ends.len()];
        (0..3).flat_map(|c| (0..counts[c]).map(move |i| (c, i))).find(|&(c, i)| self.key(c, i) == key)
    }

    /// `showTopologyTooltip(kind, id)`: a card's tooltip, `None` when the
    /// card is gone. `show_used` is the context metric. The anchor is the
    /// caller's.
    fn tip(&self, o: &Overview, key: &str, show_used: bool) -> Option<FlowTip> {
        let swatch = |id: &str, name: String, tokens: u64| (SourceIcon::Swatch(ui::client_color(id)), name, tokens);
        let client = |id: &str, tokens: u64| swatch(id, tm_core::catalog::client_label(id), tokens);
        let mut tip = FlowTip::default();
        let mut rows: Vec<(SourceIcon, String, u64)> = Vec::new();
        let total;
        if let Some(d) = self.devices.iter().find(|d| key.strip_prefix("device:") == Some(d.id.as_str())) {
            total = d.tokens;
            tip.head = d.name.clone();
            if !d.active_workspace.is_empty() {
                tip.meta.push(d.active_workspace.clone());
            }
            let rate = d.live_rate();
            if rate > 0. {
                tip.meta.push(format!("{} tok/s", rate.round()));
            }
            if d.accounting == Accounting::Partial {
                tip.meta.push(t("dashboard.accounting.partial").to_string());
            }
            if d.accounting != Accounting::Unavailable {
                rows = d.top_clients.iter().map(|(c, n)| client(c, *n)).collect();
                tip.amounts = Some((compact(d.tokens as f64), cost(d.cost, d.unpriced)));
            }
        } else if let Some(h) = self.hubs.iter().find(|h| key.strip_prefix("hub:") == Some(h.id.as_str())) {
            total = h.tokens;
            tip.head = if h.general { t("dashboard.topology.generalWorkspace").to_string() } else { h.name.clone() };
            tip.amounts = Some((compact(h.tokens as f64), cost(h.cost, h.unpriced)));
            if self.tools {
                // `relatedBreakdown(overview, 'client', tool)`
                rows = o
                    .tools
                    .iter()
                    .filter(|r| r.id == h.key)
                    .flat_map(|r| &r.models)
                    .map(|(m, n)| (SourceIcon::Swatch(ui::model_color(m)), m.clone(), *n))
                    .collect();
            } else {
                let ws = o.workspaces.iter().find(|w| w.key == h.key);
                let devices = ws.map(|w| workspace_devices(w, &o.machines)).unwrap_or_default();
                if let [(_, name, _)] = devices.as_slice() {
                    tip.meta.push(name.clone());
                }
                rows = if devices.len() > 1 {
                    devices
                } else if let Some(w) = ws {
                    // `accordionRows`; an unattributed remainder takes the
                    // project's own colour.
                    w.tool_shares
                        .iter()
                        .map(|s| match &s.key {
                            Some(k) => swatch(k, s.name.clone(), s.value),
                            None => (SourceIcon::Swatch(rgb(0x73bdf5)), s.name.clone(), s.value),
                        })
                        .collect()
                } else {
                    let mut period = tm_core::usage::Period::default();
                    for (c, n) in &h.client_tokens {
                        period.clients.entry(c.clone()).or_default().tokens += n;
                    }
                    super::model::build_tool_rows(&period, h.tokens)
                        .into_iter()
                        .map(|r| swatch(&r.id, r.label, r.tokens))
                        .collect()
                };
                if h.active_sessions > 0 {
                    let count = h.active_sessions.to_string();
                    tip.meta
                        .push(crate::i18n::t_with("dashboard.fleet.activeAgents", &[("count", &count)]).to_string());
                }
            }
        } else {
            let e = self.ends.iter().find(|e| key.strip_prefix("endpoint:") == Some(e.id.as_str()))?;
            total = e.tokens;
            tip.head = e.title.clone();
            tip.amounts = Some((compact(e.tokens as f64), cost(e.cost, e.unpriced)));
            if self.tools {
                // `relatedBreakdown(overview, 'model', model)`
                rows = o
                    .tools
                    .iter()
                    .filter_map(|r| {
                        r.models.iter().find(|(m, _)| *m == e.id).map(|(_, n)| swatch(&r.id, r.label.clone(), *n))
                    })
                    .collect();
                rows.sort_by_key(|r| std::cmp::Reverse(r.2));
            } else {
                tip.meta.extend(e.owner.map(|d| self.devices[d].name.clone()));
                tip.meta.extend(Some(e.project.clone()).filter(|p| !p.is_empty()));
                // `flowSessionDetails`
                tip.session = [&e.sub, &e.badge].into_iter().filter(|l| !l.is_empty()).cloned().collect();
                tip.context = e.context.map(|c| (context_percent(&c, show_used), c.tone));
            }
        }
        if total > 0 {
            tip.sources = rows
                .into_iter()
                .take(3)
                .map(|(icon, name, tokens)| Source { icon, name, tokens, share: tokens as f64 / total as f64 })
                .collect();
        }
        Some(tip)
    }

    /// A card's accessible name. Upstream's cards are `role="button"`
    /// without an `aria-label`, so theirs is their text, with the client
    /// marks' and the effort's own labels.
    fn label(&self, col: usize, idx: usize, show_used: bool) -> String {
        let parts = match col {
            0 => {
                let d = &self.devices[idx];
                let active = d.active.to_string();
                [
                    d.name.clone(),
                    d.accounting.value(compact(d.tokens as f64)),
                    match d.rate.filter(|(speed, _)| *speed > 0.) {
                        Some((speed, _)) => format!("{} tok/s", speed.round()),
                        None => d.sub.clone(),
                    },
                    if d.active > 0 {
                        crate::i18n::t_with("dashboard.fleet.activeAgents", &[("count", &active)]).to_string()
                    } else {
                        String::new()
                    },
                ]
            }
            1 => {
                let h = &self.hubs[idx];
                let marks: Vec<String> = h.marks.iter().map(|(id, _)| tm_core::catalog::client_label(id)).collect();
                [
                    if h.general { t("dashboard.topology.generalWorkspace").to_string() } else { h.name.clone() },
                    compact(h.tokens as f64),
                    marks.join(", "),
                    cost(h.cost, h.unpriced),
                ]
            }
            _ => {
                let e = &self.ends[idx];
                let [model, effort, count] = e.sub_parts();
                let spoken = crate::i18n::t_with("session.reasoningEffortLabel", &[("effort", effort)]);
                let effort = if effort.is_empty() { "" } else { &*spoken };
                let sub = [model, effort, count].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" · ");
                let right = match &e.context {
                    Some(c) => format!("{}%", context_percent(c, show_used)),
                    None => e.right(),
                };
                [e.title.clone(), compact(e.tokens as f64), sub, right]
            }
        };
        parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ")
    }

    /// `topologyLineage(graph, kind, id)` (dashboard.js:2492): the nodes
    /// (`(column, index)`) and edges on the focused node's whole path. A
    /// device reaches its sessions through its workspaces, a session its
    /// devices. Both
    /// are empty when the node is gone.
    fn lineage(&self, focus: &str) -> (BTreeSet<(usize, usize)>, BTreeSet<usize>) {
        let (mut nodes, mut edges) = (BTreeSet::new(), BTreeSet::new());
        let Some((col, idx)) = self.find(focus) else {
            return (nodes, edges);
        };
        nodes.insert((col, idx));
        let hop = |n: usize| self.edges.iter().enumerate().filter(move |(_, e)| e.hop == n);
        match col {
            0 => {
                for (i, e) in hop(1).filter(|(_, e)| e.from == idx) {
                    edges.insert(i);
                    nodes.insert((1, e.to));
                }
                for (i, e) in hop(2) {
                    if nodes.contains(&(1, e.from)) && (self.tools || e.devices.contains(&idx)) {
                        edges.insert(i);
                        nodes.insert((2, e.to));
                    }
                }
            }
            1 => {
                for (i, e) in hop(1).filter(|(_, e)| e.to == idx) {
                    edges.insert(i);
                    nodes.insert((0, e.from));
                }
                for (i, e) in hop(2).filter(|(_, e)| e.from == idx) {
                    edges.insert(i);
                    nodes.insert((2, e.to));
                }
            }
            _ => {
                let mut hubs: BTreeMap<usize, &[usize]> = BTreeMap::new();
                for (i, e) in hop(2).filter(|(_, e)| e.to == idx) {
                    edges.insert(i);
                    nodes.insert((1, e.from));
                    hubs.insert(e.from, &e.devices);
                }
                for (i, e) in hop(1) {
                    if hubs.get(&e.to).is_some_and(|d| self.tools || d.contains(&e.from)) {
                        edges.insert(i);
                        nodes.insert((0, e.from));
                    }
                }
            }
        }
        (nodes, edges)
    }
}

/// Who scrolls for a wheel gesture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scroller {
    Column(usize),
    Page,
}

/// Chromium's scroll latching: the scroller that takes a gesture's first
/// movement keeps the whole gesture (momentum included), even at its end
/// or when another scroller moves under the pointer. A new gesture starts
/// with the fingers touching down, or after 500ms without a wheel.
#[derive(Debug, Default)]
pub struct ScrollLatch {
    owner: Option<Scroller>,
    last: Option<std::time::Instant>,
}

impl ScrollLatch {
    fn begin(&mut self, event: &ScrollEvent, now: std::time::Instant) {
        let idle = self.last.is_none_or(|l| now.saturating_duration_since(l).as_millis() > 500);
        if idle || event.touch_phase == TouchPhase::Started {
            self.owner = None;
        }
        self.last = Some(now);
    }

    /// The gesture's scroller for a wheel over column `col`, which can
    /// (`movable`) or cannot move that way.
    fn column(&mut self, col: usize, movable: bool, event: &ScrollEvent, now: std::time::Instant) -> Option<Scroller> {
        self.begin(event, now);
        if self.owner.is_none() && movable {
            self.owner = Some(Scroller::Column(col));
        }
        self.owner
    }

    /// A wheel reached the page.
    pub(super) fn page(&mut self, event: &ScrollEvent, now: std::time::Instant) {
        self.begin(event, now);
        if self.owner.is_none() && !event.delta.pixel_delta(px(1.)).y.is_zero() {
            self.owner = Some(Scroller::Page);
        }
    }
}

/// A rail as drawn this frame.
struct Link {
    curve: [(f32, f32); 4],
    color: Rgba,
    /// `stroke-width` and the painted alpha (`opacity` x `stroke-opacity`).
    width: f32,
    alpha: f32,
    /// The travelling light on a live rail.
    beam: Option<Beam>,
}

struct Beam {
    hop: usize,
    /// Its phase offset, its rail's own width and `vis * edgeAlpha(id)`.
    offset: f32,
    width: f32,
    alpha: f32,
}

/// `.topo-edge` / `.topo-edge-base` / `.topo-node` opacity transitions, and
/// the node's border and background.
const FOCUS_MS: f32 = 180.;
const CARD_MS: f32 = 170.;

/// Column geometry: x and width of each column, each card's top inside its
/// scroller's content, and the scroller window (top, height) in the canvas.
struct Layout {
    cols: [(f32, f32); 3],
    tops: [Vec<f32>; 3],
    windows: [(f32, f32); 3],
    /// Content height of each scroller (cards plus its 6px padding).
    content: [f32; 3],
    height: f32,
}

fn layout(width: f32, viewport: f32, counts: [usize; 3]) -> Layout {
    // `column-gap: clamp(32px, 4.2vw, 60px)`; `0.95fr 0.98fr 1.18fr`.
    // `@media (max-width: 960px) { .dash-topo-canvas { column-gap: 24px } }`;
    // the main window's width condenses it further so three columns fit.
    let gap = if viewport <= 960. { (width * 0.06).clamp(12., 24.) } else { (viewport * 0.042).clamp(32., 60.) };
    let inner = (width - 2. * gap).max(0.);
    let fr = [0.95, 0.98, 1.18];
    let total: f32 = fr.iter().sum();
    let w: Vec<f32> = fr.iter().map(|f| inner * f / total).collect();
    let cols = [(0., w[0]), (w[0] + gap, w[1]), (w[0] + w[1] + 2. * gap, w[2])];
    let narrow = viewport <= 960.;
    let heights = [node_h(0, narrow), node_h(1, narrow), node_h(2, narrow)];
    // `.dash-topo-col-scroll { max-height: 292px; padding: 6px 8px;
    // overflow-y: auto }`: every card is laid out; the window scrolls.
    let content: [f32; 3] = std::array::from_fn(|i| {
        let n = counts[i] as f32;
        n * heights[i] + (n - 1.).max(0.) * NODE_GAP + 12.
    });
    let view: [f32; 3] = std::array::from_fn(|i| content[i].min(COL_MAX));
    // `.dash-topo-canvas { min-height: 214px; align-items: center }`
    let height = view.iter().copied().fold(214f32 - HEAD_H, f32::max) + HEAD_H;
    let windows = std::array::from_fn(|i| (HEAD_H + ((height - HEAD_H) - view[i]) / 2., view[i]));
    let tops = std::array::from_fn(|i| (0..counts[i]).map(|n| 6. + n as f32 * (heights[i] + NODE_GAP)).collect());
    Layout { cols, tops, windows, content, height }
}

impl Layout {
    /// The furthest a column scrolls.
    fn max_scroll(&self, col: usize) -> f32 {
        (self.content[col] - self.windows[col].1).max(0.)
    }
}

/// A port's visibility at canvas `y` against its scroller window
/// (`layoutTopologyLinks`: hidden 16px past an edge, ramping in over 30px).
fn port_vis(y: f32, top: f32, bottom: f32) -> f32 {
    if bottom <= top {
        1.
    } else if y < top - 16. || y > bottom + 16. {
        0.
    } else if y < top + 14. {
        ((y - (top - 16.)) / 30.).clamp(0., 1.)
    } else if y > bottom - 14. {
        (((bottom + 16.) - y) / 30.).clamp(0., 1.)
    } else {
        1.
    }
}

/// The scroller's 18px edge fade (`.has-top-fade` / `.has-bottom-fade`
/// masks) as a card opacity: the share of the card outside the faded band.
fn edge_fade(top: f32, h: f32, scroll: f32, view: f32, content: f32) -> f32 {
    let overflow = content > view + 2.;
    let mut fade = 1f32;
    if overflow && scroll > 3. {
        let bottom = top + h;
        fade = fade.min(((bottom - 0.) / (h + 18.)).clamp(0., 1.).max(if top >= 18. { 1. } else { 0. }));
    }
    if overflow && scroll + view < content - 3. {
        fade = fade.min((((view) - top) / (h + 18.)).clamp(0., 1.).max(if top + h <= view - 18. { 1. } else { 0. }));
    }
    fade
}

/// A point on the cubic link at `t`.
fn bezier(p: [(f32, f32); 4], t: f32) -> (f32, f32) {
    let u = 1. - t;
    let a = u * u * u;
    let b = 3. * u * u * t;
    let c = 3. * u * t * t;
    let d = t * t * t;
    (a * p[0].0 + b * p[1].0 + c * p[2].0 + d * p[3].0, a * p[0].1 + b * p[1].1 + c * p[2].1 + d * p[3].1)
}

impl TokenMonitor {
    /// `#dashTopology`
    pub(super) fn render_dashboard_topology(
        &mut self,
        o: &Overview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let local = self.local_device_id().unwrap_or_default();
        let readings = self.desktop_live_rates(chrono::Utc::now().timestamp_millis()).dashboard.devices;
        let rates: BTreeMap<String, (f64, bool)> =
            readings.into_iter().filter_map(|(id, r)| r.sample.map(|s| (id, (s.speed, s.idle)))).collect();
        let graph = build_graph(o, &local, &rates);
        let measured = self.dashboard.topology_width.get();
        let width = if measured > 0. { measured } else { 400. };
        let narrow = self.dashboard_narrow();
        let mut l = layout(width, self.viewport_width, [graph.devices.len(), graph.hubs.len(), graph.ends.len()]);
        // `animateListSnapshot(els.topology, …)` (dashboard.js:2986): cards
        // slide to their new places and the rails follow the moving ports
        // (dashboard.js:2974); new cards fade in.
        let col_keys: [Vec<String>; 3] = [
            graph.devices.iter().map(|d| format!("device:{}", d.id)).collect(),
            graph.hubs.iter().map(|h| format!("hub:{}", h.id)).collect(),
            graph.ends.iter().map(|e| format!("endpoint:{}", e.id)).collect(),
        ];
        let col_motion: [Vec<super::motion::RowMotion>; 3] =
            std::array::from_fn(|c| super::motion::list(&format!("topo-{c}"), &col_keys[c]));
        for c in 0..3 {
            super::motion::record_tops(&format!("topo-{c}"), col_keys[c].clone(), l.tops[c].clone());
            for (top, m) in l.tops[c].iter_mut().zip(&col_motion[c]) {
                *top += m.offset;
            }
        }
        // The columns scroll natively (GPUI applies the offset at prepaint,
        // per pixel, with the trackpad's momentum); the rails, ports and edge
        // fades read the offset each frame (`layoutTopologyLinks` on the
        // scroll's next animation frame).
        self.dashboard.topology_handles.retain(|key, _| graph.find(key).is_some());
        for key in col_keys.iter().flatten() {
            if !self.dashboard.topology_handles.contains_key(key) {
                self.dashboard.topology_handles.insert(key.clone(), cx.focus_handle().tab_stop(true).tab_index(0));
            }
        }
        let handles = self.dashboard.topology_handles.clone();
        // `:focus-visible`. A press focuses its card too, but the pointer is
        // already on it and its click closes the tooltip.
        let focused = handles.iter().find(|(_, h)| h.is_focused(window)).map(|(key, _)| key.clone());
        // It stays visible when the mouse moves afterwards.
        let ring = focused
            .clone()
            .filter(|key| window.last_input_was_keyboard() || self.dashboard.topology_key_focus.as_ref() == Some(key));
        let tips = self.settings.dashboard.show_flow_tooltips;
        self.dashboard.follow_topology_focus(focused.is_some());
        self.dashboard.follow_topology_key_focus(ring.clone(), &graph, &l, narrow, tips);
        let scroll: [f32; 3] = std::array::from_fn(|i| {
            (-f32::from(self.dashboard.topology_scroll[i].offset().y)).clamp(0., l.max_scroll(i))
        });
        let icons = self.settings.show_tool_icons;
        let tools_mode = graph.tools;
        let fleet = o.fleet_mode;
        let reduced = theme::reduce_motion();
        let stagger = self.settings.dashboard.flow_mode == "stagger";
        let show_used = self.settings.home.context_shows_used();
        let focus = self.dashboard.topology_focus.clone();
        let any_active = graph.edges.iter().any(|e| e.active);
        let elapsed = self.dashboard.flow_epoch.elapsed().as_millis() as f32;
        if any_active && !reduced {
            // Keep the light moving (`requestAnimationFrame`).
            super::request_frame(cx);
        }

        // `--topo-flow-phase` per node: a hub's own phase; a device or
        // endpoint takes its hubs' phase, none when they differ
        // (`.has-split-flow`: no node animation).
        let hub_count = graph.hubs.len().max(1) as f32;
        let hub_phase = |h: usize| if stagger { h as f32 / hub_count } else { 0. };
        let node_phase = |col: usize, idx: usize| -> Option<f32> {
            if col == 1 {
                return Some(hub_phase(idx));
            }
            let mut phases = graph.edges.iter().filter_map(|e| match (col, e.hop) {
                (0, 1) if e.from == idx => Some(hub_phase(e.to)),
                (2, 2) if e.to == idx => Some(hub_phase(e.from)),
                _ => None,
            });
            let first = phases.next().unwrap_or(0.);
            phases.all(|p| (p - first).abs() < 1e-4).then_some(first)
        };
        // Position in the `--topo-dur` cycle, or `None` without motion.
        let cycle = |phase: Option<f32>| -> Option<f32> {
            if reduced {
                return None;
            }
            phase.map(|p| (elapsed / FLOW_MS - p).rem_euclid(1.))
        };

        // The hover focus (`applyTopologyFocus`): everything off the hovered
        // card's path dims, over 180ms. While a column scrolls the card
        // under the pointer keeps changing, with gaps between; the
        // transition is what keeps the other columns from flashing.
        let related = focus.as_ref().filter(|f| graph.find(f).is_some()).map(|f| graph.lineage(f));

        // Ports: device out (right edge), hub in/out, endpoint in.
        // Ports follow their scrolled card and fade out past the window.
        let port = |col: usize, idx: usize, out: bool| -> Option<(f32, f32, f32)> {
            let top = *l.tops[col].get(idx)?;
            let h = node_h(col, narrow);
            let (x, w) = l.cols[col];
            let (win_top, win_h) = l.windows[col];
            let y = win_top + top - scroll[col] + h / 2.;
            Some((if out { x + w } else { x }, y, port_vis(y, win_top, win_top + win_h)))
        };
        let mut links: Vec<Link> = Vec::new();
        // `assignTopologyFlowPhases`: staggered mode offsets each workspace's
        // connected path so separate workflows do not pulse in unison.
        for (i, e) in graph.edges.iter().enumerate() {
            let (a, b) = if e.hop == 1 { (0, 1) } else { (1, 2) };
            let (Some((x1, y1, v1)), Some((x2, y2, v2))) = (port(a, e.from, true), port(b, e.to, false)) else {
                continue;
            };
            let vis = v1.min(v2);
            let lit = related.as_ref().is_some_and(|(_, edges)| edges.contains(&i));
            let dim = if related.is_some() && !lit { 0.12 } else { 1. };
            let id = format!("topo-edge:{}->{}", graph.key(a, e.from), graph.key(b, e.to));
            // `.topo-edge { opacity: var(--edge-vis); transition: opacity
            // 180ms }`; `.topo-edge-base { transition: stroke-opacity 180ms,
            // stroke-width 180ms }`.
            let rail = 1.15 + e.share.clamp(0., 1.) * 0.85;
            let opacity = super::motion::transition(&format!("{id}/o"), vis * dim, FOCUS_MS);
            let stroke = if lit {
                0.86
            } else if e.active {
                0.22
            } else {
                0.17
            };
            let stroke = super::motion::transition(&format!("{id}/s"), stroke, FOCUS_MS);
            let width = super::motion::transition(&format!("{id}/w"), if lit { 2.1 } else { rail }, FOCUS_MS);
            // `.is-offscreen { visibility: hidden }`
            if vis <= 0.01 {
                continue;
            }
            let dx = ((x2 - x1) * 0.48).max(24.);
            let phase = hub_phase(if e.hop == 1 { e.to } else { e.from });
            links.push(Link {
                curve: [(x1, y1), (x1 + dx, y1), (x2 - dx, y2), (x2, y2)],
                color: e.color,
                width,
                alpha: opacity * stroke,
                beam: (e.active && !reduced).then_some(Beam {
                    hop: e.hop,
                    offset: phase,
                    width: rail,
                    alpha: vis * dim,
                }),
            });
        }
        self.refresh_topology_tip(o, &graph, &l, scroll, narrow);
        let width_cell = self.dashboard.topology_width.clone();
        let origin_cell = self.dashboard.topology_origin.clone();
        let rails = canvas(
            move |bounds, _, _| {
                width_cell.set(f32::from(bounds.size.width));
                origin_cell.set(bounds.origin);
            },
            move |bounds, _, window, _| {
                let o = bounds.origin;
                let at = |p: (f32, f32)| point(o.x + px(p.0), o.y + px(p.1));
                for Link { curve, color, width, alpha, beam } in &links {
                    let mut b = PathBuilder::stroke(px(*width));
                    b.move_to(at(curve[0]));
                    b.cubic_bezier_to(at(curve[3]), at(curve[1]), at(curve[2]));
                    if let Ok(path) = b.build() {
                        window.paint_path(path, Rgba { a: *alpha, ..*color });
                    }
                    let Some(beam) = beam else { continue };
                    // `topologyBeams.js`: a pulse travels the rail in the first
                    // `TRAVEL_END` of the cycle, offset by its hop.
                    let phase = (elapsed / FLOW_MS - HOP_DELAY[beam.hop - 1] - beam.offset).rem_euclid(1.);
                    if phase > BEAM_END {
                        continue;
                    }
                    let head = (phase / TRAVEL_END).min(1.);
                    let fade =
                        if phase > TRAVEL_END { 1. - (phase - TRAVEL_END) / (BEAM_END - TRAVEL_END) } else { 1. };
                    let tail = (head - 0.28).max(0.);
                    let steps = 14;
                    for i in 0..steps {
                        let t0 = tail + (head - tail) * i as f32 / steps as f32;
                        let t1 = tail + (head - tail) * (i + 1) as f32 / steps as f32;
                        let (a, b2) = (bezier(*curve, t0), bezier(*curve, t1));
                        let mut seg = PathBuilder::stroke(px(beam.width + 0.9));
                        seg.move_to(at(a));
                        seg.line_to(at(b2));
                        let mut col = *color;
                        col.a = 0.9 * fade * beam.alpha * (i + 1) as f32 / steps as f32;
                        if let Ok(path) = seg.build() {
                            window.paint_path(path, col);
                        }
                    }
                }
            },
        )
        .absolute()
        .inset_0();

        let mut nodes: [Vec<AnyElement>; 3] = Default::default();
        let max_hub = graph.hubs.iter().map(|h| h.tokens).max().unwrap_or(1).max(1);
        let node_shell = |key: String,
                          col: usize,
                          idx: usize,
                          active: bool,
                          accent: Rgba,
                          workspace: Vec<Rgba>,
                          stale: bool,
                          cx: &mut Context<Self>|
         -> Option<ui::IconButton> {
            let h = node_h(col, narrow);
            // In the scroller's content; the fade reads the scrolled place.
            let content_top = *l.tops[col].get(idx)?;
            let top = content_top - scroll[col];
            let (_, w) = l.cols[col];
            let fade = edge_fade(top, h, scroll[col], l.windows[col].1, l.content[col])
                * col_motion[col].get(idx).map_or(1., |m| m.opacity);
            let lit = related.as_ref().is_some_and(|(nodes, _)| nodes.contains(&(col, idx)));
            // `[data-focus] .topo-node:not([data-related])` over `.is-stale`.
            let opacity = if related.is_some() && !lit {
                0.24
            } else if stale {
                0.56
            } else {
                1.
            };
            let opacity = fade * super::motion::transition(&format!("topo-card:{key}/o"), opacity, FOCUS_MS);
            // `.topo-node:hover, [data-related]`: border, background, ports.
            let light = super::motion::transition(&format!("topo-card:{key}/h"), if lit { 1. } else { 0. }, CARD_MS);
            let p = if active { cycle(node_phase(col, idx)) } else { None };
            // `.topo-port.is-live` pulses at its hop's moment.
            let (in_pulse, out_pulse) = match (col, p) {
                (_, None) => (0., 0.),
                (0, Some(p)) => (0., pulse(p, 0.09, 0.16, 0.25)),
                (1, Some(p)) => (pulse(p, 0.33, 0.38, 0.46), pulse(p, 0.56, 0.62, 0.70)),
                (_, Some(p)) => (pulse(p, 0.79, 0.84, 0.92), 0.),
            };
            let hover_key = key.clone();
            Some(
                div()
                    .id(SharedString::from(format!("topo-{key}")))
                    .test_support()
                    .role(Role::Button)
                    .aria_label(graph.label(col, idx, show_used))
                    .absolute()
                    .left(px(8.))
                    .top(px(content_top))
                    .w(px(w))
                    .h(px(h))
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap(px(4.))
                    .py(px(8.))
                    .px(px(if narrow { 7. } else { 11. }))
                    .rounded(px(10.))
                    .border_1()
                    // `.topo-node.is-active`: an accent-tinted border.
                    // `.has-tool-gradient`: the workspace ring replaces it.
                    .border_color(if workspace.len() > 1 {
                        transparent_black().into()
                    } else if active {
                        alpha(accent_rgb(accent), 0.34)
                    } else {
                        mix(ui::card_border(), alpha(theme::line_rgb(), 0.22), light)
                    })
                    .bg(mix(
                        if active { alpha(theme::overlay_rgb(), 0.05) } else { ui::card_bg() },
                        alpha(theme::overlay_rgb(), 0.042),
                        light,
                    ))
                    .cursor_pointer()
                    .track_focus(&handles[&key])
                    .when(ring.as_ref() == Some(&key), |el| el.child(focus_ring(10., 1.)))
                    // A press anywhere else takes the focus away.
                    .when(focused.as_ref() == Some(&key), |el| {
                        el.on_mouse_down_out(|_: &MouseDownEvent, window, cx| window.blur(cx))
                    })
                    .when(opacity < 1., |el| el.opacity(opacity))
                    .children({
                        let s = super::sweep::NodeSweep {
                            column: [
                                super::sweep::Column::Device,
                                super::sweep::Column::Hub,
                                super::sweep::Column::Endpoint,
                            ][col],
                            phase: p,
                            accent,
                            workspace,
                        };
                        // `.topo-sweep-*` / `.topo-workspace-border`: `inset: -1px`.
                        s.visible().then(|| {
                            div()
                                .absolute()
                                .top(px(-1.))
                                .left(px(-1.))
                                .right(px(-1.))
                                .bottom(px(-1.))
                                .child(super::sweep::element(s))
                        })
                    })
                    // A key press does not take the pointer off the card.
                    .hover_listener_mode(HoverListenerMode::InputModalityIndependent)
                    .on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                        if *hovered {
                            this.enter_topology_node(&hover_key, window, cx);
                        } else {
                            this.leave_topology_node(&hover_key, cx);
                        }
                    }))
                    // `.topo-port`s
                    .when(col > 0, |el| el.child(port_dot(true, active, accent, in_pulse, light)))
                    .when(col < 2, |el| el.child(port_dot(false, active, accent, out_pulse, light))),
            )
        };
        for (i, d) in graph.devices.iter().enumerate() {
            let accent = d.tool_colors.first().copied().unwrap_or(theme::success());
            let id = d.id.clone();
            let selected = o.selected_device.as_ref() == Some(&d.id);
            let Some(shell) =
                node_shell(format!("device:{}", d.id), 0, i, d.active > 0, accent, Vec::new(), d.stale, cx)
            else {
                break;
            };
            nodes[0].push(
                shell
                    // `.topo-node.is-selected`
                    .when(selected, |el| {
                        el.border_color(alpha(theme::accent_rgb(), 0.58)).bg(linear_gradient(
                            180.,
                            linear_color_stop(alpha(theme::accent_rgb(), 0.12), 0.),
                            linear_color_stop(alpha(theme::accent_rgb(), 0.04), 1.),
                        ))
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.dashboard.clear_topology_hover();
                        // Fleet: the card toggles the device scope; one device
                        // opens its drawer (`els.topology` click).
                        if fleet {
                            let next = if this.dashboard.device == id { "all".to_string() } else { id.clone() };
                            this.select_dashboard_device(&next, cx);
                        } else if id != "local" {
                            window.blur(cx);
                            this.dashboard.drawer = Some(Drawer::Machine { id: id.clone() });
                            cx.notify();
                        }
                    }))
                    .child(top_row(
                        narrow,
                        svg()
                            .path(d.icon)
                            .size(px(12.))
                            .flex_none()
                            .text_color(theme::text())
                            .opacity(0.78)
                            .into_any_element(),
                        d.name.clone(),
                        d.accounting.value(compact(d.tokens as f64)),
                    ))
                    .child(sub_row(
                        match d.rate.filter(|(speed, _)| *speed > 0.) {
                            Some((speed, idle)) => live_rate(speed, idle).into_any_element(),
                            None => div().truncate().child(d.sub.clone()).into_any_element(),
                        },
                        if d.active > 0 {
                            crate::i18n::t_with("dashboard.fleet.activeAgents", &[("count", &d.active.to_string())])
                                .to_string()
                        } else {
                            String::new()
                        },
                    ))
                    .child(mini_bar(
                        d.share.min(1.) as f32,
                        alpha(theme::overlay_rgb(), if d.active > 0 || d.live_rate() > 0. { 0.56 } else { 0.34 }),
                    ))
                    .when(d.active > 0, |el| {
                        el.child(
                            div()
                                .absolute()
                                .top(relative(0.12))
                                .bottom(relative(0.12))
                                .right(px(-1.))
                                .w(px(2.))
                                .rounded_full()
                                .bg(accent)
                                // `topoDeviceEdgePulse`: 0.52 → 1 at 15%.
                                .opacity(
                                    cycle(node_phase(0, i)).map_or(0.7, |p| 0.52 + 0.48 * pulse(p, 0., 0.15, 0.3)),
                                ),
                        )
                    })
                    .into_any_element(),
            );
        }
        for (i, h) in graph.hubs.iter().enumerate() {
            let accent = h.tool_colors.first().copied().unwrap_or(theme::accent());
            let key = h.key.clone();
            let Some(shell) = node_shell(
                format!("hub:{}", h.id),
                1,
                i,
                h.active > 0,
                accent,
                if h.active > 0 { h.tool_colors.clone() } else { Vec::new() },
                false,
                cx,
            ) else {
                break;
            };
            let title = if h.general { t("dashboard.topology.generalWorkspace").to_string() } else { h.name.clone() };
            nodes[1].push(
                shell
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.dashboard.clear_topology_hover();
                        // The drawer's Close button takes the focus.
                        window.blur(cx);
                        // Tools mode opens the tool's attribution drawer.
                        this.dashboard.drawer = Some(if tools_mode {
                            Drawer::Attribution { kind: super::model::Axis::Client, id: key.clone() }
                        } else {
                            Drawer::workspace(key.clone())
                        });
                        cx.notify();
                    }))
                    .child(top_row(
                        narrow,
                        if tools_mode {
                            ui::client_mark(&h.key, 12., icons)
                        } else {
                            svg()
                                .path(crate::assets::ui_icon("views", "project-row"))
                                .size(px(12.))
                                .flex_none()
                                .text_color(theme::text())
                                .opacity(0.78)
                                .into_any_element()
                        },
                        title,
                        compact(h.tokens as f64),
                    ))
                    .child(sub_row(
                        super::work::client_marks(&h.marks, icons, false).into_any_element(),
                        cost(h.cost, h.unpriced),
                    ))
                    .child(mini_bar((h.tokens as f32 / max_hub as f32).clamp(0.04, 1.), accent))
                    .into_any_element(),
            );
        }
        for (i, e) in graph.ends.iter().enumerate() {
            let accent = ui::display_color(ui::client_color(&e.client));
            let key = e.id.clone();
            let Some(shell) =
                node_shell(format!("endpoint:{}", e.id), 2, i, live(e.state), accent, Vec::new(), false, cx)
            else {
                break;
            };
            let right = match &e.context {
                Some(c) => context_meter(context_percent(c, show_used), c.tone).into_any_element(),
                // `.topo-node-runs`
                None if e.automated => {
                    div().text_color(theme::text()).opacity(0.82).child(e.right()).into_any_element()
                }
                None => e.right().into_any_element(),
            };
            nodes[2].push(
                div()
                    .child(
                        shell
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.dashboard.clear_topology_hover();
                                window.blur(cx);
                                this.dashboard.drawer = Some(if tools_mode {
                                    Drawer::Attribution { kind: super::model::Axis::Model, id: key.clone() }
                                } else {
                                    Drawer::session(key.clone())
                                });
                                cx.notify();
                            }))
                            .child(top_row(
                                narrow,
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .flex_none()
                                    .child(if tools_mode {
                                        ui::model_mark(&e.id, 12., icons)
                                    } else {
                                        ui::client_mark(&e.client, 12., icons)
                                    })
                                    .when(live(e.state), |el| {
                                        el.child(
                                            svg()
                                                .path(crate::assets::ui_icon("actions", "spinner"))
                                                .size(px(9.))
                                                .text_color(theme::text())
                                                .opacity(0.8),
                                        )
                                    })
                                    .into_any_element(),
                                e.title.clone(),
                                compact(e.tokens as f64),
                            ))
                            .child(sub_row(end_sub(e.sub_parts()).into_any_element(), right)),
                    )
                    .into_any_element(),
            );
        }

        let head = |col: usize, label: &str, count: String| {
            let (x, w) = l.cols[col];
            div()
                .absolute()
                .left(px(x))
                .w(px(w))
                .top(px(l.windows[col].0 - HEAD_H))
                .h(px(HEAD_H))
                .flex()
                .justify_between()
                .px(px(3.))
                .text_size(ts(9.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::readable_muted())
                .opacity(0.72)
                .child(t(label).to_uppercase())
                .child(count)
        };
        // `.dash-topo-col-scroll { overflow-y: auto; scrollbar-width: none }`:
        // a native scroller over the column's cards (per-pixel deltas and
        // momentum, chaining to the page at its ends). Scrolling hides the
        // flow tooltip; the rails follow on the frame it draws.
        let column = |col: usize, cards: Vec<AnyElement>, cx: &mut Context<Self>| {
            let (x, w) = l.cols[col];
            let (top, h) = l.windows[col];
            let max: [f32; 3] = std::array::from_fn(|i| l.max_scroll(i));
            div()
                .id(SharedString::from(format!("dash-topo-col-wrap-{col}")))
                .absolute()
                .left(px(x - 8.))
                .w(px(w + 16.))
                .top(px(top))
                .h(px(h))
                // Runs after the scroller's own wheel handling; the page's
                // runs next unless the gesture belongs to a column.
                .on_scroll(
                    cx.listener(move |this, event: &ScrollEvent, _, cx| this.scroll_topology(col, max, event, cx)),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("dash-topo-col-{}", ["devices", "hubs", "endpoints"][col])))
                        .test_support()
                        .size_full()
                        .overflow_y_scroll()
                        .track_scroll(&self.dashboard.topology_scroll[col])
                        .child(div().relative().w_full().h(px(l.content[col])).children(cards)),
                )
        };
        let conversations = o.conversations.map(|c| c.to_string()).unwrap_or_else(|| graph.ends.len().to_string());
        let [devices, hubs, ends] = nodes;
        div()
            .id("dash-topology")
            .relative()
            .flex_1()
            .min_h(px(296.))
            .flex()
            .items_center()
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(px(l.height))
                    .child(rails)
                    .child(head(0, "dashboard.topology.colDevices", graph.devices.len().to_string()))
                    .child(head(
                        1,
                        if tools_mode { "dashboard.topology.colTools" } else { "dashboard.topology.colWorkspaces" },
                        graph.hubs.len().to_string(),
                    ))
                    .child(head(
                        2,
                        if tools_mode { "dashboard.topology.colModels" } else { "dashboard.topology.colSessions" },
                        if tools_mode { graph.ends.len().to_string() } else { conversations },
                    ))
                    .child(column(0, devices, cx))
                    .child(column(1, hubs, cx))
                    .child(column(2, ends, cx)),
            )
            .into_any_element()
    }
}

impl TokenMonitor {
    /// A wheel over topology column `col`, whose scroller has applied it.
    fn scroll_topology(&mut self, col: usize, max: [f32; 3], event: &ScrollEvent, cx: &mut Context<Self>) {
        let d = &mut self.dashboard;
        let set = |d: &super::DashboardState, i: usize, y: f32| {
            let y = y.clamp(-max[i], 0.);
            d.topology_scroll[i].set_offset(point(px(0.), px(y)));
            d.topology_scroll_seen[i].replace(y).clamp(-max[i], 0.) != y
        };
        let before = d.topology_scroll_seen[col].get().clamp(-max[col], 0.);
        let raw = f32::from(d.topology_scroll[col].offset().y);
        let movable = (raw.clamp(-max[col], 0.) - before).abs() >= 0.01;
        let moved = match d.topology_latch.column(col, movable, event, std::time::Instant::now()) {
            Some(Scroller::Column(owner)) => {
                cx.stop_propagation();
                if owner == col {
                    set(d, col, raw)
                } else {
                    // The gesture began in another column.
                    set(d, col, before);
                    let from = f32::from(d.topology_scroll[owner].offset().y);
                    set(d, owner, from + raw - before)
                }
            }
            Some(Scroller::Page) | None => {
                set(d, col, before);
                false
            }
        };
        if moved {
            // `if (activeHover?.kind === 'topo') hideTooltip()`: the focus
            // stays until the pointer is over another card or none.
            self.dashboard.hide_topology_tip();
            cx.notify();
        }
    }

    /// `showTopologyTooltip` for the open tooltip: its content follows live
    /// refreshes, and its anchor the card. Closes it with its card or when
    /// `dashboardShowFlowTooltips` is off.
    fn refresh_topology_tip(&mut self, o: &Overview, graph: &Graph, l: &Layout, scroll: [f32; 3], narrow: bool) {
        if !self.settings.dashboard.show_flow_tooltips {
            self.dashboard.drop_topology_tips();
        }
        // `clearTopologyFocus()` once the focused card is gone.
        if self.dashboard.topology_focus.as_ref().is_some_and(|key| graph.find(key).is_none()) {
            self.dashboard.clear_topology_hover();
        }
        // The delay has passed (`setTimeout(…, 350)`).
        if let Some(key) = self.dashboard.topology_focus.clone()
            && self.dashboard.topology_tip_timer.as_ref().is_some_and(|(due, _)| *due <= std::time::Instant::now())
        {
            self.dashboard.open_topology_tip(key);
        }
        let Some(key) = self.dashboard.hover.as_ref().filter(|(_, tip)| tip.flow.is_some()).map(|(key, _)| key.clone())
        else {
            return;
        };
        let tip = graph.tip(o, &key, self.settings.home.context_shows_used()).zip(graph.find(&key)).map(
            |(mut tip, (col, idx))| {
                let ((x, w), (top, _)) = (l.cols[col], l.windows[col]);
                let at = point(px(x), px(top + l.tops[col][idx] - scroll[col]));
                tip.anchor =
                    Bounds::new(self.dashboard.topology_origin.get() + at, size(px(w), px(node_h(col, narrow))));
                tip
            },
        );
        match (tip, self.dashboard.hover.as_mut()) {
            (Some(tip), Some((_, hover))) => hover.flow = Some(tip),
            _ => {
                self.dashboard.hide_topology_tip();
            }
        }
    }

    /// `previewTopologyNode` (dashboard.js:5993): focus the card's path; its
    /// tooltip opens after 350ms, or at once when one was just open.
    fn enter_topology_node(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        let warm = self.dashboard.topology_tip_warm_until.take().is_some_and(|t| t > std::time::Instant::now());
        let warm = self.dashboard.hide_topology_tip() || warm;
        self.dashboard.topology_focus = Some(key.to_string());
        self.dashboard.topology_hovered = Some(key.to_string());
        cx.notify();
        if !self.settings.dashboard.show_flow_tooltips {
            return;
        }
        if warm {
            self.dashboard.open_topology_tip(key.to_string());
            return;
        }
        // The frame after the delay opens it (`refresh_topology_tip`). The
        // task only asks for that frame: updating the window here fails, and
        // would lose the tooltip, while something else is updating it.
        const DELAY: std::time::Duration = std::time::Duration::from_millis(350);
        let due = std::time::Instant::now() + DELAY;
        let wake = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(DELAY).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        });
        self.dashboard.topology_tip_timer = Some((due, wake));
    }

    /// The `pointerout` of a card.
    fn leave_topology_node(&mut self, key: &str, cx: &mut Context<Self>) {
        self.dashboard.topology_pointer_out(key);
        cx.notify();
    }
}

impl super::DashboardState {
    /// `hideTooltip()` for the flow: the open tooltip and a pending one.
    /// Returns whether one was open.
    fn hide_topology_tip(&mut self) -> bool {
        self.topology_tip_timer = None;
        let open = self.hover.as_ref().is_some_and(|(_, tip)| tip.flow.is_some());
        if open {
            self.hover = None;
        }
        open
    }

    /// A click on a card drops the focus and the tooltip.
    fn clear_topology_hover(&mut self) {
        self.topology_focus = None;
        self.hide_topology_tip();
    }

    /// Opens a card's tooltip; the next frame of the flow fills it in.
    fn open_topology_tip(&mut self, key: String) {
        self.topology_tip_timer = None;
        self.hover = Some((key, Tip { flow: Some(FlowTip::default()), ..Tip::default() }));
    }

    /// `leaveTopologyNode` on `pointerout`: clears whatever path is lit, unless
    /// another card was entered. Only an open tooltip earns the warm window.
    fn topology_pointer_out(&mut self, key: &str) {
        if self.topology_hovered.as_deref() != Some(key) {
            return;
        }
        self.topology_hovered = None;
        self.topology_focus = None;
        if self.hide_topology_tip() {
            self.topology_tip_warm_until = Some(std::time::Instant::now() + std::time::Duration::from_millis(500));
        }
    }

    /// `leaveTopologyNode` on `focusout`, read from the frame: focus that left
    /// the cards clears whatever path is lit, a hovered card's too.
    fn follow_topology_focus(&mut self, focused: bool) {
        if std::mem::replace(&mut self.topology_focused, focused) && !focused {
            self.clear_topology_hover();
        }
    }

    /// The window's Escape (dashboard.js:6251) for the flow and the tooltips.
    pub(super) fn escape_hover(&mut self) {
        self.topology_tip_warm_until = None;
        self.clear_topology_hover();
        self.hover = None;
    }

    /// `focusin` / `focusout` of the cards, read from the frame: a card that
    /// keyboard focus reached shows its path and its tooltip at once, unless
    /// it had to scroll into view: that scroll hides the tooltip again.
    /// `tips` is `dashboardShowFlowTooltips`.
    fn follow_topology_key_focus(&mut self, now: Option<String>, graph: &Graph, l: &Layout, narrow: bool, tips: bool) {
        if self.topology_key_focus == now {
            return;
        }
        let before = std::mem::replace(&mut self.topology_key_focus, now.clone());
        if before.is_some() && self.topology_focus == before {
            self.clear_topology_hover();
        }
        let Some(key) = now else { return };
        self.hide_topology_tip();
        self.topology_tip_warm_until = None;
        self.topology_focus = Some(key.clone());
        let scrolled = self.reveal_topology_card(&key, graph, l, narrow);
        if tips && !scrolled {
            self.open_topology_tip(key);
        }
    }

    /// `els.stage`'s `scroll` listener, read from the frame: a page that moved
    /// hides any tooltip. Offsets past the end are not applied yet.
    pub(super) fn follow_stage_scroll(&mut self) {
        let y = self.stage_scroll.offset().y.clamp(-self.stage_scroll.max_offset().y, px(0.));
        if (std::mem::replace(&mut self.stage_scroll_seen, y) - y).abs() >= px(0.01) {
            self.hide_topology_tip();
            self.hover = None;
        }
    }

    /// `dashboardShowFlowTooltips` turned off: the path stays lit.
    fn drop_topology_tips(&mut self) {
        self.topology_tip_warm_until = None;
        self.hide_topology_tip();
    }

    /// Scrolls the column, then the page, to a card that took keyboard focus
    /// (Chromium's `CenterIfNeeded`). Returns whether either moved.
    fn reveal_topology_card(&mut self, key: &str, graph: &Graph, l: &Layout, narrow: bool) -> bool {
        let Some((col, idx)) = graph.find(key) else { return false };
        let h = node_h(col, narrow);
        let top = l.tops[col][idx];
        let (window_top, view) = l.windows[col];
        let at = (-f32::from(self.topology_scroll[col].offset().y)).clamp(0., l.max_scroll(col));
        let to = (at + reveal_delta(top - at, h, view)).clamp(0., l.max_scroll(col));
        self.topology_scroll[col].set_offset(point(px(0.), px(-to)));
        self.topology_scroll_seen[col].set(-to);
        let mut moved = (to - at).abs() >= 0.01;

        let stage = &self.stage_scroll;
        let y = f32::from(self.topology_origin.get().y - stage.bounds().top()) + window_top + top - to;
        let by = reveal_delta(y, h, f32::from(stage.bounds().size.height));
        if by != 0. {
            let offset = stage.offset();
            let y = (offset.y - px(by)).clamp(-stage.max_offset().y, px(0.));
            moved |= (y - offset.y).abs() >= px(0.01);
            stage.set_offset(point(offset.x, y));
            // The canvas reports its place again when it is laid out.
            let mut origin = self.topology_origin.get();
            origin.y += y - offset.y;
            self.topology_origin.set(origin);
        }
        moved
    }
}

/// How far to scroll a `view` tall window for a box `top` below its start:
/// nothing when it shows whole, to its nearer edge when it shows in part,
/// else to its middle.
fn reveal_delta(top: f32, h: f32, view: f32) -> f32 {
    let bottom = top + h;
    if top >= 0. && bottom <= view {
        0.
    } else if bottom <= 0. || top >= view {
        top - (view - h) / 2.
    } else if top < 0. {
        top
    } else {
        bottom - view
    }
}

/// `.topo-port`: a 5.5px terminal on the card edge, lit while live. `light`
/// is the hover / related share of an idle port.
fn port_dot(input: bool, live: bool, accent: Rgba, pulse: f32, light: f32) -> Div {
    // `topoPortEmit` / `HubIn` / `HubOut` / `Arrive`: scale 1.36, the fill
    // 64% towards white, and a glow at the peak.
    let size = 5.5 * (1. + 0.36 * pulse);
    let fill = mix_white(accent, 0.64 * pulse);
    let dot = div()
        .absolute()
        .top(relative(0.5))
        .mt(px(-size / 2.))
        .size(px(size))
        .rounded_full()
        .border_1()
        .border_color(if live { accent } else { alpha(theme::line_rgb(), 0.28 + 0.2 * light) })
        .bg(if live { fill } else { alpha(theme::line_rgb(), 0.14 + 0.15 * light) })
        .when(live && pulse > 0.01, |el| {
            el.shadow(vec![BoxShadow {
                color: Hsla::from(Rgba { a: 0.76 * pulse, ..accent }),
                offset: point(px(0.), px(0.)),
                blur_radius: px(10.),
                spread_radius: px(1.),
                inset: false,
            }])
        });
    let edge = -3. - (size - 5.5) / 2.;
    if input { dot.left(px(edge)) } else { dot.right(px(edge)) }
}

/// A keyframe peak: 0 outside `[start, end]`, 1 at `peak`, eased
/// (`ease-in-out` between keyframes).
fn pulse(p: f32, start: f32, peak: f32, end: f32) -> f32 {
    let smooth = |t: f32| t * t * (3. - 2. * t);
    if p <= start || p >= end {
        0.
    } else if p < peak {
        smooth((p - start) / (peak - start))
    } else {
        smooth((end - p) / (end - peak))
    }
}

/// `a` to `b` by `t`, as CSS interpolates colours (premultiplied).
fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let alpha = a.a + (b.a - a.a) * t;
    if alpha <= 0. {
        return Rgba { a: 0., ..b };
    }
    let ch = |x: f32, y: f32| (x * a.a * (1. - t) + y * b.a * t) / alpha;
    Rgba { r: ch(a.r, b.r), g: ch(a.g, b.g), b: ch(a.b, b.b), a: alpha }
}

/// `color-mix(in srgb, accent, #fff share)`
fn mix_white(c: Rgba, share: f32) -> Rgba {
    Rgba { r: c.r + (1. - c.r) * share, g: c.g + (1. - c.g) * share, b: c.b + (1. - c.b) * share, a: c.a }
}

fn accent_rgb(c: Rgba) -> u32 {
    let ch = |v: f32| ((v.clamp(0., 1.) * 255.).round() as u32) & 0xff;
    (ch(c.r) << 16) | (ch(c.g) << 8) | ch(c.b)
}

/// `.topo-node-top`
fn top_row(narrow: bool, icon: AnyElement, title: String, value: String) -> Div {
    let value = div()
        .flex_none()
        .text_size(ts(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .font_features(tabular_nums())
        .opacity(0.9)
        .child(value);
    if narrow {
        // Too narrow for title and value side by side: two lines.
        return div()
            .flex()
            .flex_col()
            .gap(px(3.))
            .min_w_0()
            .child(
                div().flex().items_center().gap(px(6.)).min_w_0().child(icon).child(
                    div().min_w_0().truncate().text_size(ts(11.5)).font_weight(FontWeight::SEMIBOLD).child(title),
                ),
            )
            .child(value);
    }
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(7.))
        .min_w_0()
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .min_w_0()
                .child(icon)
                .child(div().min_w_0().truncate().text_size(ts(11.5)).font_weight(FontWeight::SEMIBOLD).child(title)),
        )
        .child(value)
}

/// `.topo-node-sub`
fn sub_row(left: AnyElement, right: impl IntoElement) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(6.))
        .min_w_0()
        .text_size(ts(10.))
        .text_color(theme::readable_muted())
        .font_features(tabular_nums())
        .child(div().min_w_0().overflow_hidden().child(left))
        .child(div().flex_none().child(right))
}

/// `.topo-session-meta`: the model and the count give way, the effort does
/// not (`.dash-session-effort { flex: none }`).
fn end_sub([model, effort, count]: [&str; 3]) -> Div {
    let text = |text: String| div().min_w_0().truncate().child(text);
    if effort.is_empty() {
        return text([model, count].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" · "));
    }
    let effort = if model.is_empty() { effort.to_string() } else { format!(" · {effort}") };
    div()
        .flex()
        .min_w_0()
        .when(!model.is_empty(), |el| el.child(text(model.to_string())))
        .child(div().flex_none().whitespace_nowrap().child(effort))
        .when(!count.is_empty(), |el| el.child(text(format!(" · {count}"))))
}

/// `.home-session-context`
fn context_meter(percent: u32, tone: &str) -> Div {
    let tone = match tone {
        "low" => Some(theme::orange()),
        "caution" => Some(theme::yellow()),
        _ => None,
    };
    let fill = relative((percent as f32 / 100.).clamp(0., 1.));
    div()
        .flex()
        .items_center()
        .gap(px(4.))
        .text_color(tone.unwrap_or(theme::muted()))
        .child(
            div()
                .flex_none()
                .w(px(16.))
                .h(px(3.))
                .rounded(px(2.))
                .overflow_hidden()
                .bg(alpha(theme::overlay_rgb(), 0.18))
                .child(div().h_full().w(fill).bg(tone.unwrap_or(alpha(theme::overlay_rgb(), 0.5)))),
        )
        .child(div().min_w(px(18.)).text_right().child(format!("{percent}%")))
}

/// `:focus-visible { outline: 1.5px; outline-offset: 2px }` around a box
/// with corner `radius` and a `border` wide border.
pub(super) fn focus_ring(radius: f32, border: f32) -> Div {
    let out = px(-3.5 - border);
    div()
        .absolute()
        .top(out)
        .left(out)
        .right(out)
        .bottom(out)
        .rounded(px(radius + 3.5))
        .border(px(1.5))
        .border_color(alpha(theme::accent_rgb(), 0.78))
}

/// `.topo-live-rate.is-rate`
fn live_rate(speed: f64, idle: bool) -> Div {
    let color = if idle { theme::readable_muted() } else { theme::text() };
    div()
        .flex()
        .items_center()
        .gap(px(5.))
        .whitespace_nowrap()
        .font_weight(FontWeight(550.))
        .text_color(color)
        .when(!idle, |el| el.opacity(0.9))
        .child(svg().path(crate::assets::ui_icon("actions", "zap")).size(px(10.)).flex_none().text_color(color))
        .child(format!("{} tok/s", speed.round()))
}

/// `.topo-mini-bar`
fn mini_bar(fraction: f32, color: Rgba) -> Div {
    div()
        .w_full()
        .h(px(2.5))
        .rounded_full()
        .bg(alpha(theme::overlay_rgb(), 0.06))
        .overflow_hidden()
        .child(div().h_full().w(relative(fraction.clamp(0., 1.))).rounded_full().bg(color))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph() -> Graph {
        let device = |id: &str| DeviceNode {
            id: id.into(),
            name: id.into(),
            icon: "",
            tokens: 1,
            share: 1.,
            active: 0,
            stale: false,
            sub: String::new(),
            tool_colors: Vec::new(),
            ..Default::default()
        };
        let hub = |id: &str| HubNode {
            id: id.into(),
            name: id.into(),
            general: false,
            tokens: 1,
            cost: 0.,
            unpriced: 0,
            active: 0,
            marks: Vec::new(),
            tool_colors: Vec::new(),
            key: id.into(),
            ..Default::default()
        };
        let end = |id: &str| EndNode {
            id: id.into(),
            hub: String::new(),
            title: id.into(),
            client: String::new(),
            state: ActivityState::Idle,
            tokens: 1,
            cost: 0.,
            unpriced: 0,
            sub: String::new(),
            context: None,
            ..Default::default()
        };
        let edge = |hop: usize, from: usize, to: usize, devices: &[usize]| Edge {
            from,
            to,
            hop,
            active: false,
            color: rgb(0xffffff),
            share: 1.,
            devices: devices.to_vec(),
        };
        // d0 -> h0, h1; d1 -> h1; h0 -> e0 (d0); h1 -> e1 (d0), e2 (d1).
        Graph {
            tools: false,
            devices: vec![device("d0"), device("d1")],
            hubs: vec![hub("h0"), hub("h1")],
            ends: vec![end("e0"), end("e1"), end("e2")],
            edges: vec![
                edge(1, 0, 0, &[]),
                edge(1, 0, 1, &[]),
                edge(1, 1, 1, &[]),
                edge(2, 0, 0, &[0]),
                edge(2, 1, 1, &[0]),
                edge(2, 1, 2, &[1]),
            ],
        }
    }

    /// `topologyLineage`: the focus keeps the whole path lit, so hovering a
    /// device never dims its sessions nor a session its device.
    #[::core::prelude::v1::test]
    fn lineage_spans_all_three_columns() {
        let g = graph();
        let (nodes, edges) = g.lineage("device:d0");
        assert_eq!(nodes, [(0, 0), (1, 0), (1, 1), (2, 0), (2, 1)].into());
        assert_eq!(edges, [0, 1, 3, 4].into());
        let (nodes, edges) = g.lineage("hub:h1");
        assert_eq!(nodes, [(0, 0), (0, 1), (1, 1), (2, 1), (2, 2)].into());
        assert_eq!(edges, [1, 2, 4, 5].into());
        let (nodes, edges) = g.lineage("endpoint:e2");
        assert_eq!(nodes, [(0, 1), (1, 1), (2, 2)].into());
        assert_eq!(edges, [2, 5].into());
        assert!(g.lineage("hub:gone").0.is_empty());
    }

    fn wheel(phase: TouchPhase) -> ScrollEvent {
        ScrollEvent { delta: ScrollDelta::Pixels(point(px(0.), px(-6.))), touch_phase: phase, ..Default::default() }
    }

    #[::core::prelude::v1::test]
    fn a_gesture_stays_with_its_scroller() {
        let t0 = std::time::Instant::now();
        let at = |ms| t0 + std::time::Duration::from_millis(ms);
        let mut latch = ScrollLatch::default();
        // A column takes the gesture and keeps it at its end.
        assert_eq!(latch.column(1, true, &wheel(TouchPhase::Started), at(0)), Some(Scroller::Column(1)));
        assert_eq!(latch.column(1, false, &wheel(TouchPhase::Moved), at(16)), Some(Scroller::Column(1)));
        // Momentum that drifts over another column still belongs to it.
        assert_eq!(latch.column(2, true, &wheel(TouchPhase::Moved), at(32)), Some(Scroller::Column(1)));
        // The next gesture at the end chains to the page, which keeps it
        // when a column that could move passes under the pointer.
        assert_eq!(latch.column(1, false, &wheel(TouchPhase::Started), at(48)), None);
        latch.page(&wheel(TouchPhase::Started), at(48));
        assert_eq!(latch.column(2, true, &wheel(TouchPhase::Moved), at(64)), Some(Scroller::Page));
        // A mouse wheel has no phases: 500ms of rest ends its gesture.
        assert_eq!(latch.column(2, true, &wheel(TouchPhase::Moved), at(700)), Some(Scroller::Column(2)));
    }

    fn tip(graph: &Graph, o: &Overview, key: &str) -> FlowTip {
        graph.tip(o, key, true).unwrap()
    }

    fn lines(tip: &FlowTip) -> Vec<(&str, u64)> {
        tip.sources.iter().map(|s| (s.name.as_str(), s.tokens)).collect()
    }

    #[::core::prelude::v1::test]
    fn device_tip() {
        let mut g = graph();
        g.devices[0].tokens = 1000;
        g.devices[0].active_workspace = "app".into();
        g.devices[0].top_clients = vec![("claude".into(), 750), ("codex".into(), 250)];
        g.devices[1] = DeviceNode { active_workspace: String::new(), ..g.devices[0].clone() };
        g.devices[1].id = "d1".into();
        g.devices[0].rate = Some((41.6, false));
        g.devices[1].rate = Some((41.6, true));
        let o = Overview::default();
        let t0 = tip(&g, &o, "device:d0");
        assert_eq!(t0.meta, ["app", "42 tok/s"]);
        assert_eq!(t0.sources.iter().map(|s| s.share).collect::<Vec<_>>(), [0.75, 0.25]);
        assert!(t0.amounts.is_some());
        assert!(tip(&g, &o, "device:d1").meta.is_empty());
        g.devices[1].accounting = Accounting::Partial;
        assert_eq!(tip(&g, &o, "device:d1").meta.len(), 1);
        g.devices[1].accounting = Accounting::Unavailable;
        let t1 = tip(&g, &o, "device:d1");
        assert!(t1.amounts.is_none() && t1.sources.is_empty());
        assert!(g.tip(&o, "device:gone", true).is_none());
    }

    fn machine(id: &str) -> super::super::work::Machine {
        super::super::work::Machine {
            device_id: id.into(),
            name: id.to_uppercase(),
            kind: Default::default(),
            is_local: false,
            stale: false,
            tokens: 0,
            cost: 0.,
            share: 0.,
            active_sessions: 0,
            session_count: 0,
            platform_label: String::new(),
            period: Default::default(),
            accounting: Accounting::Ready,
            active_workspace: String::new(),
            card_project: format!("{id}-project"),
        }
    }

    #[::core::prelude::v1::test]
    fn device_cards_are_their_own() {
        let mut o =
            Overview { machines: vec![machine("a"), machine("b")], fleet_mode: true, tokens: 1, ..Default::default() };
        // The live device leads; an idle reading does not count.
        let rates = [("a".to_string(), (9., true)), ("b".to_string(), (5., false))].into();
        let g = build_graph(&o, "a", &rates);
        let cards: Vec<_> = g.devices.iter().map(|d| (d.sub.as_str(), d.live_rate())).collect();
        assert_eq!(cards, [("b-project", 5.), ("a-project", 0.)]);
        // A selected device stands alone.
        o.selected_device = Some("a".into());
        let g = build_graph(&o, "a", &rates);
        assert_eq!(g.devices.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(), ["a"]);
    }

    #[::core::prelude::v1::test]
    fn focus_reveals_a_card() {
        assert_eq!(reveal_delta(10., 50., 280.), 0.);
        assert_eq!(reveal_delta(-20., 50., 280.), -20.);
        assert_eq!(reveal_delta(260., 50., 280.), 30.);
        assert_eq!(reveal_delta(400., 50., 280.), 285.);
    }

    /// Which card's path is lit and which card's tooltip is open.
    fn shown(d: &super::super::DashboardState) -> (Option<&str>, Option<&str>) {
        (d.topology_focus.as_deref(), d.hover.as_ref().map(|(key, _)| key.as_str()))
    }

    #[::core::prelude::v1::test]
    fn focus_that_scrolls_shows_no_tip() {
        let mut g = graph();
        g.hubs = (0..12).map(|i| HubNode { id: format!("h{i}"), ..Default::default() }).collect();
        let l = layout(900., 1200., [2, 12, 3]);
        let mut d = super::super::DashboardState::default();
        let focus = |d: &mut super::super::DashboardState, key: Option<&str>, tips| {
            d.follow_topology_key_focus(key.map(Into::into), &g, &l, false, tips)
        };
        // In view: at once.
        focus(&mut d, Some("hub:h0"), true);
        assert_eq!(shown(&d), (Some("hub:h0"), Some("hub:h0")));
        // Below the column's window: it scrolls, the path stays lit.
        focus(&mut d, Some("hub:h11"), true);
        assert_eq!(f32::from(d.topology_scroll[1].offset().y), -l.max_scroll(1));
        assert_eq!(shown(&d), (Some("hub:h11"), None));
        // Its neighbour shows whole by now.
        focus(&mut d, Some("hub:h10"), true);
        assert_eq!(shown(&d), (Some("hub:h10"), Some("hub:h10")));
        // An offset past the end is the end: showing the last card from
        // there moves nothing.
        focus(&mut d, None, true);
        assert_eq!(shown(&d), (None, None));
        d.topology_scroll[1].set_offset(point(px(0.), px(-l.max_scroll(1) - 40.)));
        focus(&mut d, Some("hub:h11"), true);
        assert_eq!(shown(&d), (Some("hub:h11"), Some("hub:h11")));
        // The setting off: the path only.
        focus(&mut d, Some("hub:h10"), false);
        assert_eq!(shown(&d), (Some("hub:h10"), None));
    }

    #[::core::prelude::v1::test]
    fn page_scroll_and_the_setting_close_the_tip() {
        let mut d = super::super::DashboardState::default();
        let pending = || Some((std::time::Instant::now(), Task::ready(())));
        d.topology_focus = Some("hub:h0".into());
        d.open_topology_tip("hub:h0".into());
        d.topology_tip_timer = pending();
        // A page that stayed, also one asked past its end, keeps it.
        d.stage_scroll.set_offset(point(px(0.), px(-30.)));
        d.follow_stage_scroll();
        assert!(d.topology_tip_timer.is_some());
        assert_eq!(shown(&d), (Some("hub:h0"), Some("hub:h0")));
        // It moved since the last frame.
        d.stage_scroll_seen = px(-30.);
        d.follow_stage_scroll();
        assert!(d.topology_tip_timer.is_none());
        assert_eq!(shown(&d), (Some("hub:h0"), None));

        d.open_topology_tip("hub:h0".into());
        d.topology_tip_timer = pending();
        d.topology_tip_warm_until = Some(std::time::Instant::now());
        d.drop_topology_tips();
        assert!(d.topology_tip_timer.is_none() && d.topology_tip_warm_until.is_none());
        assert_eq!(shown(&d), (Some("hub:h0"), None));
    }

    #[::core::prelude::v1::test]
    fn a_session_card_says_what_its_title_does_not() {
        assert_eq!(end_model("opus", "Fix tests", "Claude"), "opus");
        assert_eq!(end_model("opus", "opus", "Claude"), "Claude");
        assert_eq!(end_model("", "Fix tests", "Claude"), "Claude");
        // An automated group has no client to fall back on.
        assert_eq!(end_model("opus", "opus", ""), "");

        let mut e =
            EndNode { model: "opus".into(), effort: "high".into(), badge: "3 runs".into(), ..Default::default() };
        assert_eq!(e.sub_parts(), ["opus", "high", "3 runs"]);
        assert_eq!(e.right(), cost(0., 0));
        e.automated = true;
        assert_eq!(e.sub_parts(), ["opus", "high", ""]);
        assert_eq!(e.right(), "3 runs");

        let mut g = graph();
        g.ends[0] = EndNode { title: "e0".into(), ..e };
        let effort = crate::i18n::t_with("session.reasoningEffortLabel", &[("effort", "high")]);
        assert_eq!(g.label(2, 0, true), format!("e0 {} opus · {effort} 3 runs", compact(0.)));
    }

    #[::core::prelude::v1::test]
    fn leaving_clears_any_path_and_only_the_pointer_warms() {
        let mut d = super::super::DashboardState::default();
        // Focus on h0, the pointer on h1: the blur clears h1's path.
        d.follow_topology_focus(true);
        d.topology_hovered = Some("hub:h1".into());
        d.topology_focus = Some("hub:h1".into());
        d.open_topology_tip("hub:h1".into());
        d.follow_topology_focus(true);
        assert_eq!(shown(&d), (Some("hub:h1"), Some("hub:h1")));
        d.follow_topology_focus(false);
        assert_eq!(shown(&d), (None, None));
        assert!(d.topology_tip_warm_until.is_none());
        // The pointer leaves h1 after h0 took keyboard focus.
        d.topology_focus = Some("hub:h0".into());
        d.open_topology_tip("hub:h0".into());
        // `h2` was not the hovered card any more: another one was entered.
        d.topology_pointer_out("hub:h2");
        assert_eq!(shown(&d), (Some("hub:h0"), Some("hub:h0")));
        d.topology_pointer_out("hub:h1");
        assert_eq!(shown(&d), (None, None));
        assert!(d.topology_tip_warm_until.is_some());

        d.topology_focus = Some("hub:h0".into());
        d.open_topology_tip("hub:h0".into());
        d.escape_hover();
        assert_eq!(shown(&d), (None, None));
        assert!(d.topology_tip_warm_until.is_none());
    }

    #[::core::prelude::v1::test]
    fn a_card_is_named_by_its_text() {
        let mut g = graph();
        (g.devices[0].tokens, g.devices[0].sub) = (1500, "app".into());
        assert_eq!(g.label(0, 0, true), format!("d0 {} app", compact(1500.)));
        g.hubs[0].marks = vec![("claude".into(), None), ("codex".into(), None)];
        let marks = ["claude", "codex"].map(tm_core::catalog::client_label).join(", ");
        assert_eq!(g.label(1, 0, true), format!("h0 {} {marks} {}", compact(1.), cost(0., 0)));
        (g.ends[0].model, g.ends[0].effort) = ("opus".into(), "high".into());
        let effort = crate::i18n::t_with("session.reasoningEffortLabel", &[("effort", "high")]);
        assert_eq!(g.label(2, 0, true), format!("e0 {} opus · {effort} {}", compact(1.), cost(0., 0)));
    }

    #[::core::prelude::v1::test]
    fn workspace_tip_lists_devices_only_when_they_add_up() {
        let mut g = graph();
        g.hubs[1].tokens = 100;
        g.hubs[1].active_sessions = 2;
        let share = |key: Option<&str>, name: &str, value| tm_core::projects::ProjectShare {
            key: key.map(Into::into),
            name: name.into(),
            value,
            percent: 0.,
        };
        let ws = super::super::work::Workspace {
            key: "h1".into(),
            name: "h1".into(),
            tokens: 100,
            cost: 0.,
            unpriced: 0,
            share: 1.,
            rel_width: 1.,
            marks: Vec::new(),
            gradient: Vec::new(),
            active_sessions: 2,
            devices: Vec::new(),
            tool_shares: vec![share(Some("claude"), "Claude", 90), share(None, "Unknown", 10)],
            model_shares: Vec::new(),
            device_tokens: [("a".to_string(), 30), ("b".to_string(), 70)].into(),
        };
        let mut o = Overview { workspaces: vec![ws], machines: vec![machine("a"), machine("b")], ..Default::default() };
        let t = tip(&g, &o, "hub:h1");
        assert_eq!(lines(&t), [("B", 70), ("A", 30)]);
        assert_eq!(t.meta.len(), 1);
        // Tokens without an owner: the tools instead.
        o.workspaces[0].device_tokens = [("a".to_string(), 30)].into();
        assert_eq!(lines(&tip(&g, &o, "hub:h1")), [("Claude", 90), ("Unknown", 10)]);
        // One device names itself in the meta.
        o.workspaces[0].device_tokens = [("a".to_string(), 100)].into();
        let t = tip(&g, &o, "hub:h1");
        assert_eq!((t.meta[0].as_str(), t.meta.len()), ("A", 2));
        assert_eq!(lines(&t).len(), 2);
        // Without a rollup the hub's own sessions give the tools.
        g.hubs[1].client_tokens = [("codex".to_string(), 100)].into();
        o.workspaces.clear();
        assert_eq!(tip(&g, &o, "hub:h1").sources[0].tokens, 100);
    }

    #[::core::prelude::v1::test]
    fn session_and_tools_mode_tips() {
        let mut g = graph();
        let e = &mut g.ends[1];
        (e.project, e.owner, e.sub, e.badge) = ("app".into(), Some(0), "opus · high".into(), "3 subagents".into());
        e.context = Some(tm_core::session_live::ContextReading {
            context_tokens: 95,
            context_window: 100,
            percent_left: 5,
            percent_used: 95,
            tone: "low",
        });
        let mut o = Overview::default();
        let t = tip(&g, &o, "endpoint:e1");
        assert_eq!(t.meta, ["d0", "app"]);
        assert_eq!(t.session, ["opus · high", "3 subagents"]);
        assert_eq!(t.context, Some((95, "low")));
        assert_eq!(g.tip(&o, "endpoint:e1", false).unwrap().context, Some((5, "low")));

        let mut period = tm_core::usage::Period::default();
        for (c, n) in [("claude", 30), ("codex", 60)] {
            period.clients.entry(c.into()).or_default().tokens = n;
            period.client_models.entry(c.into()).or_default().entry("e1".into()).or_default().tokens = n;
        }
        o.tools = super::super::model::build_tool_rows(&period, 90);
        g.tools = true;
        g.ends[1].tokens = 90;
        (g.hubs[0].key, g.hubs[0].tokens) = ("claude".into(), 30);
        let t = tip(&g, &o, "endpoint:e1");
        assert_eq!(t.sources.iter().map(|s| s.tokens).collect::<Vec<_>>(), [60, 30]);
        assert!(t.meta.is_empty() && t.session.is_empty() && t.context.is_none());
        assert_eq!(lines(&tip(&g, &o, "hub:h0")), [("e1", 30)]);
    }
}
