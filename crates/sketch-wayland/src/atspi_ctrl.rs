//! AT-SPI2 accessibility tree inspection and semantic action execution using
//! `odilia-app/atspi` with full P2P direct peer sockets enabled and automatic
//! fallback to the accessibility D-Bus broker when a peer denies P2P.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::Context;
use atspi::connection::P2P;
use atspi::proxy::accessible::AccessibleProxy;
use atspi::proxy::action::ActionProxy;
use atspi::proxy::bus::BusProxy;
use atspi::proxy::component::ComponentProxy;
use atspi::proxy::editable_text::EditableTextProxy;
use atspi::proxy::text::TextProxy;
use atspi::zbus;
use atspi::{AccessibilityConnection, CoordType, ObjectRefOwned, State};
use sketch_core::{
    APP_ID, AtspiActionRequest, AtspiActionResponse, AtspiNode, AtspiTreeRequest,
    AtspiTreeResponse, MAIN_WINDOW_TITLE, OVERLAY_APP_ID, OVERLAY_WINDOW_TITLE, PermissionError,
    Rect,
};
use tokio::time::timeout;

const REGISTRY_DEST: &str = "org.a11y.atspi.Registry";
const ROOT_PATH: &str = "/org/a11y/atspi/accessible/root";
const CALL_TIMEOUT: Duration = Duration::from_millis(650);
const ACTION_TIMEOUT: Duration = Duration::from_millis(2000);

/// Optional window-pin target resolved from `niri` state.
#[derive(Debug, Clone)]
pub struct PinnedTarget {
    pub window_id: u64,
    pub pid: Option<u32>,
    pub title: Option<String>,
}

enum A11yHandle {
    WithP2p(AccessibilityConnection),
    BrokerOnly(zbus::Connection),
}

impl A11yHandle {
    async fn connect() -> anyhow::Result<Self> {
        let _ = timeout(
            Duration::from_millis(500),
            atspi::connection::set_session_accessibility(true),
        )
        .await;

        match timeout(Duration::from_secs(3), AccessibilityConnection::new()).await {
            Ok(Ok(conn)) => Ok(Self::WithP2p(conn)),
            Ok(Err(err)) => {
                let msg = err.to_string();
                if msg.contains("ServiceUnknown") {
                    anyhow::bail!(
                        "AT-SPI accessibility bus (`org.a11y.Bus`) is not active in this session; enable `services.gnome.at-spi2-core.enable = true` (enabled automatically by `services.sketch-control-panel.enable`)"
                    );
                }
                tracing::debug!(%err, "AT-SPI P2P initialization failed; falling back to broker bus");
                let bus = connect_broker_fallback().await?;
                Ok(Self::BrokerOnly(bus))
            }
            Err(_) => {
                let bus = connect_broker_fallback()
                    .await
                    .context("timed out connecting to AT-SPI accessibility bus")?;
                Ok(Self::BrokerOnly(bus))
            }
        }
    }

    fn broker(&self) -> &zbus::Connection {
        match self {
            Self::WithP2p(a11y) => a11y.connection(),
            Self::BrokerOnly(conn) => conn,
        }
    }

    fn peer_connection(&self, dest: &str) -> Option<zbus::Connection> {
        let Self::WithP2p(a11y) = self else {
            return None;
        };
        let bus_name = zbus::names::BusName::try_from(dest).ok()?;
        a11y.get_peer(&bus_name).map(|p| p.connection().clone())
    }
}

async fn connect_broker_fallback() -> anyhow::Result<zbus::Connection> {
    let session = timeout(
        Duration::from_secs(2),
        Box::pin(zbus::Connection::session()),
    )
    .await
    .context("timed out connecting to D-Bus session bus")?
    .context("cannot connect to D-Bus session bus")?;
    let bus_proxy = BusProxy::new(&session)
        .await
        .context("cannot create org.a11y.Bus proxy")?;
    let addr_str = timeout(CALL_TIMEOUT, bus_proxy.get_address())
        .await
        .context("timed out querying org.a11y.Bus.GetAddress")?
        .map_err(|err| {
            let msg = err.to_string();
            if msg.contains("ServiceUnknown") {
                anyhow::anyhow!(
                    "AT-SPI accessibility bus (`org.a11y.Bus`) is not active in this session; enable `services.gnome.at-spi2-core.enable = true` (enabled automatically by `services.sketch-control-panel.enable`)"
                )
            } else {
                anyhow::Error::new(err).context("org.a11y.Bus.GetAddress failed")
            }
        })?;
    let addr: zbus::Address = addr_str.parse().context("invalid a11y bus address")?;
    let conn = timeout(
        Duration::from_secs(2),
        Box::pin(zbus::connection::Builder::address(addr)?.build()),
    )
    .await
    .context("timed out connecting to a11y broker")?
    .context("cannot connect to a11y broker")?;
    Ok(conn)
}

struct WalkBudget {
    max_depth: u32,
    max_nodes: usize,
    nodes_emitted: usize,
    truncated: bool,
    role_filter: Option<String>,
    include_hidden: bool,
}

/// Queries AT-SPI (using direct P2P sockets when available, with broker fallback)
/// and returns a bounded semantic widget tree.
pub async fn inspect_tree(
    req: &AtspiTreeRequest,
    self_pid: u32,
    pinned: Option<&PinnedTarget>,
) -> anyhow::Result<AtspiTreeResponse> {
    let handle = A11yHandle::connect().await?;
    let broker = handle.broker();

    let root = AccessibleProxy::builder(broker)
        .destination(REGISTRY_DEST)?
        .path(ROOT_PATH)?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .context("cannot build AT-SPI root AccessibleProxy")?;

    let children: Vec<ObjectRefOwned> = timeout(CALL_TIMEOUT, root.get_children())
        .await
        .context("timed out listing AT-SPI applications")?
        .context("cannot list AT-SPI applications")?;

    let app_filter = req.app_filter.as_ref().map(|s| s.to_ascii_lowercase());
    let mut pid_cache: HashMap<String, Option<u32>> = HashMap::new();
    let mut budget = WalkBudget {
        max_depth: req.max_depth.unwrap_or(8).clamp(1, 16),
        max_nodes: (req.max_nodes.unwrap_or(250).clamp(1, 1000)) as usize,
        nodes_emitted: 0,
        truncated: false,
        role_filter: req.role_filter.as_ref().map(|s| s.to_ascii_lowercase()),
        include_hidden: req.include_hidden,
    };

    let mut trees = Vec::new();
    let mut applications_scanned = 0_usize;

    for app_ref in children {
        if budget.nodes_emitted >= budget.max_nodes {
            budget.truncated = true;
            break;
        }
        let Some((dest, path)) = object_ref_parts(&app_ref) else {
            continue;
        };

        let owner_pid = bus_owner_pid(broker, &dest, &mut pid_cache).await;
        if owner_pid == Some(self_pid) {
            continue;
        }

        let Ok(app_proxy) = make_accessible_proxy(&handle, &dest, &path).await else {
            continue;
        };
        let app_name = timeout(CALL_TIMEOUT, app_proxy.name())
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();

        if is_self_app_name(&app_name) {
            continue;
        }

        if let Some(pin) = pinned
            && !matches_pinned_app(owner_pid, &app_name, pin)
        {
            continue;
        }

        if let Some(ref needle) = app_filter
            && !app_name.to_ascii_lowercase().contains(needle)
        {
            continue;
        }

        applications_scanned += 1;
        if let Some(node) = walk_node(&handle, &dest, &path, 0, &mut budget).await {
            trees.push(node);
        }
    }

    Ok(AtspiTreeResponse {
        applications_scanned,
        nodes_returned: budget.nodes_emitted,
        truncated: budget.truncated,
        trees,
    })
}

/// Invokes a semantic action on a widget `<bus_name>|<object_path>`, trying `ActionProxy` first.
pub async fn perform_action(
    req: &AtspiActionRequest,
    self_pid: u32,
    pinned: Option<&PinnedTarget>,
) -> Result<AtspiActionResponse, PermissionError> {
    let (dest, path) = parse_node_id(&req.node_id)?;

    let handle = A11yHandle::connect()
        .await
        .map_err(|e| PermissionError::geometry(format!("{e:#}")))?;
    let broker = handle.broker();

    let mut pid_cache = HashMap::new();
    let owner_pid = bus_owner_pid(broker, &dest, &mut pid_cache).await;
    if owner_pid == Some(self_pid) {
        return Err(PermissionError::geometry(
            "refusing AT-SPI action targeting sketch-control-panel itself",
        ));
    }

    let acc = make_accessible_proxy(&handle, &dest, &path)
        .await
        .map_err(|e| PermissionError::geometry(format!("invalid AT-SPI target: {e}")))?;

    if let Ok(Ok(app_ref)) = timeout(CALL_TIMEOUT, acc.get_application()).await
        && let Some((app_dest, app_path)) = object_ref_parts(&app_ref)
        && let Ok(app_proxy) = make_accessible_proxy(&handle, &app_dest, &app_path).await
    {
        let app_name = timeout(CALL_TIMEOUT, app_proxy.name())
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        if is_self_app_name(&app_name) {
            return Err(PermissionError::geometry(
                "refusing AT-SPI action on protected sketch-control-panel window",
            ));
        }
        if let Some(pin) = pinned
            && !matches_pinned_app(owner_pid, &app_name, pin)
        {
            return Err(PermissionError::pinned_window(format!(
                "AT-SPI target belongs to `{app_name}` (pid={owner_pid:?}), outside pinned window id={}",
                pin.window_id
            )));
        }
    } else if let Some(pin) = pinned
        && pin.pid.is_some()
        && owner_pid != pin.pid
    {
        return Err(PermissionError::pinned_window(format!(
            "AT-SPI target pid={owner_pid:?} does not match pinned window id={} (pid={:?})",
            pin.window_id, pin.pid
        )));
    }

    let requested = req
        .action
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    // 1. Try `org.a11y.atspi.Action` (`ActionProxy`) first (P2P preferred, broker fallback).
    if requested != Some("set_text")
        && let Ok(proxy) = make_action_proxy(&handle, &dest, &path).await
        && let Ok(Ok(actions)) = timeout(CALL_TIMEOUT, proxy.get_actions()).await
        && !actions.is_empty()
    {
        let matched_idx = match requested {
            None => Some((0usize, actions[0].name.clone())),
            Some(want) => actions
                .iter()
                .enumerate()
                .find(|(_, a)| a.name.eq_ignore_ascii_case(want))
                .or_else(|| {
                    if matches!(
                        want.to_ascii_lowercase().as_str(),
                        "press" | "click" | "activate"
                    ) {
                        actions.iter().enumerate().find(|(_, a)| {
                            matches!(
                                a.name.to_ascii_lowercase().as_str(),
                                "press" | "click" | "activate" | "jump"
                            )
                        })
                    } else {
                        None
                    }
                })
                .map(|(i, a)| (i, a.name.clone())),
        };

        if let Some((idx, act_name)) = matched_idx {
            let ok = timeout(ACTION_TIMEOUT, proxy.do_action(idx as i32))
                .await
                .map_err(|_| PermissionError::geometry("AT-SPI do_action timed out"))?
                .map_err(|e| PermissionError::geometry(format!("AT-SPI do_action failed: {e}")))?;
            return Ok(AtspiActionResponse {
                node_id: req.node_id.clone(),
                executed_action: act_name,
                succeeded: ok,
            });
        }
    }

    // 2. Semantic `focus` via `ComponentProxy::grab_focus`.
    if matches!(requested, Some(w) if w.eq_ignore_ascii_case("focus")) {
        let comp = make_component_proxy(&handle, &dest, &path)
            .await
            .map_err(|e| PermissionError::geometry(format!("ComponentProxy failed: {e}")))?;
        let ok = timeout(ACTION_TIMEOUT, comp.grab_focus())
            .await
            .map_err(|_| PermissionError::geometry("AT-SPI grab_focus timed out"))?
            .map_err(|e| PermissionError::geometry(format!("AT-SPI grab_focus failed: {e}")))?;
        return Ok(AtspiActionResponse {
            node_id: req.node_id.clone(),
            executed_action: "focus".into(),
            succeeded: ok,
        });
    }

    // 3. Semantic `set_text` via `EditableTextProxy::set_text_contents`.
    if matches!(requested, Some(w) if w.eq_ignore_ascii_case("set_text")) {
        let contents = req.text.as_deref().ok_or_else(|| {
            PermissionError::geometry("`set_text` action requires the `text` parameter")
        })?;
        let edit = make_editable_text_proxy(&handle, &dest, &path)
            .await
            .map_err(|e| PermissionError::geometry(format!("EditableTextProxy failed: {e}")))?;
        let ok = timeout(ACTION_TIMEOUT, edit.set_text_contents(contents))
            .await
            .map_err(|_| PermissionError::geometry("AT-SPI set_text_contents timed out"))?
            .map_err(|e| {
                PermissionError::geometry(format!("AT-SPI set_text_contents failed: {e}"))
            })?;
        return Ok(AtspiActionResponse {
            node_id: req.node_id.clone(),
            executed_action: "set_text".into(),
            succeeded: ok,
        });
    }

    Err(PermissionError::geometry(format!(
        "requested AT-SPI action {:?} is not supported on `{}`",
        req.action, req.node_id
    )))
}

fn walk_node<'a>(
    handle: &'a A11yHandle,
    dest: &'a str,
    path: &'a str,
    depth: u32,
    budget: &'a mut WalkBudget,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<AtspiNode>> + Send + 'a>> {
    Box::pin(async move {
        if budget.nodes_emitted >= budget.max_nodes {
            budget.truncated = true;
            return None;
        }
        let acc = make_accessible_proxy(handle, dest, path).await.ok()?;

        let role = timeout(CALL_TIMEOUT, acc.get_role_name())
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_else(|| "unknown".into());

        let state_set = timeout(CALL_TIMEOUT, acc.get_state())
            .await
            .ok()
            .and_then(Result::ok);
        if !budget.include_hidden
            && depth > 0
            && let Some(ref ss) = state_set
            && !ss.contains(State::Showing)
            && !ss.contains(State::Visible)
        {
            return None;
        }

        let name = timeout(CALL_TIMEOUT, acc.name())
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();

        if depth == 1 && is_self_app_name(&name) {
            return None;
        }

        let description = timeout(CALL_TIMEOUT, acc.description())
            .await
            .ok()
            .and_then(Result::ok)
            .filter(|s| !s.trim().is_empty());

        let states = state_set.map(extract_states).unwrap_or_default();

        let interfaces = timeout(CALL_TIMEOUT, acc.get_interfaces())
            .await
            .ok()
            .and_then(Result::ok);

        let has_component = interfaces
            .as_ref()
            .is_none_or(|ifs| ifs.contains(atspi::Interface::Component));
        let has_action = interfaces
            .as_ref()
            .is_some_and(|ifs| ifs.contains(atspi::Interface::Action));
        let has_text = interfaces
            .as_ref()
            .is_some_and(|ifs| ifs.contains(atspi::Interface::Text));

        let bounds = if has_component {
            read_bounds(handle, dest, path).await
        } else {
            None
        };

        let actions = if has_action {
            read_actions(handle, dest, path).await
        } else {
            Vec::new()
        };

        let text_preview = if has_text {
            read_text_preview(handle, dest, path).await
        } else {
            None
        };

        let role_matches = budget
            .role_filter
            .as_ref()
            .is_none_or(|rf| role.to_ascii_lowercase().contains(rf));

        if role_matches {
            budget.nodes_emitted += 1;
        }

        let mut child_nodes = Vec::new();
        if depth < budget.max_depth
            && budget.nodes_emitted < budget.max_nodes
            && let Ok(Ok(children)) = timeout(CALL_TIMEOUT, acc.get_children()).await
        {
            for child_ref in children {
                if budget.nodes_emitted >= budget.max_nodes {
                    budget.truncated = true;
                    break;
                }
                let (mut cdest, cpath) = match object_ref_parts_allow_p2p(&child_ref, dest) {
                    Some(pair) => pair,
                    None => continue,
                };
                if cdest.is_empty() {
                    cdest = dest.to_owned();
                }
                if let Some(cnode) = walk_node(handle, &cdest, &cpath, depth + 1, budget).await {
                    child_nodes.push(cnode);
                }
            }
        }

        if !role_matches && child_nodes.is_empty() {
            return None;
        }

        Some(AtspiNode {
            node_id: format!("{dest}|{path}"),
            role,
            name,
            description,
            bounds,
            states,
            actions,
            text_preview,
            children: child_nodes,
        })
    })
}

async fn make_accessible_proxy(
    handle: &A11yHandle,
    dest: &str,
    path: &str,
) -> anyhow::Result<AccessibleProxy<'static>> {
    if let Some(p2p_conn) = handle.peer_connection(dest)
        && let Ok(proxy) = AccessibleProxy::builder(&p2p_conn)
            .path(path.to_owned())?
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await
    {
        return Ok(proxy);
    }
    Ok(AccessibleProxy::builder(handle.broker())
        .destination(dest.to_owned())?
        .path(path.to_owned())?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?)
}

async fn make_action_proxy(
    handle: &A11yHandle,
    dest: &str,
    path: &str,
) -> anyhow::Result<ActionProxy<'static>> {
    if let Some(p2p_conn) = handle.peer_connection(dest)
        && let Ok(proxy) = ActionProxy::builder(&p2p_conn)
            .path(path.to_owned())?
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await
    {
        return Ok(proxy);
    }
    Ok(ActionProxy::builder(handle.broker())
        .destination(dest.to_owned())?
        .path(path.to_owned())?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?)
}

async fn make_component_proxy(
    handle: &A11yHandle,
    dest: &str,
    path: &str,
) -> anyhow::Result<ComponentProxy<'static>> {
    if let Some(p2p_conn) = handle.peer_connection(dest)
        && let Ok(proxy) = ComponentProxy::builder(&p2p_conn)
            .path(path.to_owned())?
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await
    {
        return Ok(proxy);
    }
    Ok(ComponentProxy::builder(handle.broker())
        .destination(dest.to_owned())?
        .path(path.to_owned())?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?)
}

async fn make_editable_text_proxy(
    handle: &A11yHandle,
    dest: &str,
    path: &str,
) -> anyhow::Result<EditableTextProxy<'static>> {
    if let Some(p2p_conn) = handle.peer_connection(dest)
        && let Ok(proxy) = EditableTextProxy::builder(&p2p_conn)
            .path(path.to_owned())?
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await
    {
        return Ok(proxy);
    }
    Ok(EditableTextProxy::builder(handle.broker())
        .destination(dest.to_owned())?
        .path(path.to_owned())?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?)
}

async fn read_bounds(handle: &A11yHandle, dest: &str, path: &str) -> Option<Rect> {
    let comp = make_component_proxy(handle, dest, path).await.ok()?;
    let (x, y, w, h) = timeout(CALL_TIMEOUT, comp.get_extents(CoordType::Screen))
        .await
        .ok()?
        .ok()?;
    if w <= 0 && h <= 0 {
        return None;
    }
    Some(Rect::new(
        f64::from(x),
        f64::from(y),
        f64::from(w.max(0)),
        f64::from(h.max(0)),
    ))
}

async fn read_actions(handle: &A11yHandle, dest: &str, path: &str) -> Vec<String> {
    let Ok(proxy) = make_action_proxy(handle, dest, path).await else {
        return Vec::new();
    };
    timeout(CALL_TIMEOUT, proxy.get_actions())
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default()
        .into_iter()
        .map(|a| a.name)
        .filter(|n| !n.is_empty())
        .collect()
}

async fn read_text_preview(handle: &A11yHandle, dest: &str, path: &str) -> Option<String> {
    let proxy = if let Some(p2p_conn) = handle.peer_connection(dest)
        && let Ok(p) = TextProxy::builder(&p2p_conn)
            .path(path.to_owned())
            .ok()?
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await
    {
        p
    } else {
        TextProxy::builder(handle.broker())
            .destination(dest.to_owned())
            .ok()?
            .path(path.to_owned())
            .ok()?
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await
            .ok()?
    };
    let count = timeout(CALL_TIMEOUT, proxy.character_count())
        .await
        .ok()?
        .ok()?;
    if count <= 0 {
        return None;
    }
    let end = count.min(120);
    let text = timeout(CALL_TIMEOUT, proxy.get_text(0, end))
        .await
        .ok()?
        .ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn extract_states(ss: atspi::StateSet) -> Vec<String> {
    let checks = [
        (State::Focused, "focused"),
        (State::Focusable, "focusable"),
        (State::Checked, "checked"),
        (State::Selected, "selected"),
        (State::Expanded, "expanded"),
        (State::Editable, "editable"),
        (State::Sensitive, "sensitive"),
        (State::Showing, "showing"),
    ];
    checks
        .into_iter()
        .filter(|&(st, _)| ss.contains(st))
        .map(|(_, label)| label.to_owned())
        .collect()
}

fn object_ref_parts(obj: &ObjectRefOwned) -> Option<(String, String)> {
    if obj.is_null() {
        return None;
    }
    let dest = obj.name()?.as_str().to_owned();
    let path = obj.path().as_str().to_owned();
    if dest.is_empty() || path.is_empty() || path == "/org/a11y/atspi/null" {
        return None;
    }
    Some((dest, path))
}

/// On direct P2P connections, `get_children()` may omit `name` (empty sender)
/// because the peer is implicit; inherit `fallback_dest` in that case.
fn object_ref_parts_allow_p2p(
    obj: &ObjectRefOwned,
    fallback_dest: &str,
) -> Option<(String, String)> {
    if obj.is_null() {
        return None;
    }
    let path = obj.path().as_str().to_owned();
    if path.is_empty() || path == "/org/a11y/atspi/null" {
        return None;
    }
    let dest = obj
        .name()
        .map(|n| n.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_dest)
        .to_owned();
    Some((dest, path))
}

fn parse_node_id(node_id: &str) -> Result<(String, String), PermissionError> {
    let (dest, path) = node_id
        .split_once('|')
        .or_else(|| {
            let idx = node_id.find(":/")?;
            Some((&node_id[..idx], &node_id[idx + 1..]))
        })
        .ok_or_else(|| {
            PermissionError::geometry(format!(
                "invalid `node_id` `{node_id}`; expected `<bus_name>|<object_path>`"
            ))
        })?;
    if dest.is_empty() || !path.starts_with('/') {
        return Err(PermissionError::geometry(format!(
            "malformed AT-SPI `node_id` `{node_id}`"
        )));
    }
    Ok((dest.to_owned(), path.to_owned()))
}

async fn bus_owner_pid(
    conn: &zbus::Connection,
    dest: &str,
    cache: &mut HashMap<String, Option<u32>>,
) -> Option<u32> {
    if let Some(cached) = cache.get(dest) {
        return *cached;
    }
    let dbus = zbus::fdo::DBusProxy::new(conn).await.ok()?;
    let bus_name = zbus::names::BusName::try_from(dest).ok()?;
    let pid = timeout(CALL_TIMEOUT, dbus.get_connection_unix_process_id(bus_name))
        .await
        .ok()
        .and_then(Result::ok);
    cache.insert(dest.to_owned(), pid);
    pid
}

fn is_self_app_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        APP_ID | OVERLAY_APP_ID | "sketchctl" | "niri computer use" | "niri computer use overlay"
    ) || lower == MAIN_WINDOW_TITLE.to_ascii_lowercase()
        || lower == OVERLAY_WINDOW_TITLE.to_ascii_lowercase()
}

fn matches_pinned_app(owner_pid: Option<u32>, app_name: &str, pin: &PinnedTarget) -> bool {
    if let (Some(pid), Some(want_pid)) = (owner_pid, pin.pid) {
        return pid == want_pid;
    }
    if let Some(ref title) = pin.title {
        let al = app_name.to_ascii_lowercase();
        let tl = title.to_ascii_lowercase();
        return !al.is_empty() && (tl.contains(&al) || al.contains(&tl));
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_node_id_formats_and_detects_self_names() -> anyhow::Result<()> {
        assert_eq!(
            parse_node_id(":1.45|/org/a11y/atspi/accessible/root")?,
            (":1.45".into(), "/org/a11y/atspi/accessible/root".into())
        );
        assert_eq!(
            parse_node_id(":1.45:/org/a11y/atspi/accessible/12")?,
            (":1.45".into(), "/org/a11y/atspi/accessible/12".into())
        );
        assert!(is_self_app_name("Sketch Control Panel Overlay"));
        assert!(is_self_app_name("sketch-control-panel"));
        assert!(!is_self_app_name("WezTerm"));
        Ok(())
    }

    #[tokio::test]
    async fn live_atspi_tree_handles_bus_state_cleanly() {
        if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none()
            && !sketch_core::env::runtime_dir().join("bus").exists()
        {
            return;
        }
        let res = inspect_tree(
            &AtspiTreeRequest {
                app_filter: None,
                role_filter: None,
                max_depth: Some(2),
                max_nodes: Some(30),
                include_hidden: true,
            },
            std::process::id(),
            None,
        )
        .await;
        if let Ok(tree) = res {
            assert!(tree.nodes_returned <= 30);
        }
    }
}
