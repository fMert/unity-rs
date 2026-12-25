// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure Rust native D-Bus Global Menu (`com.canonical.dbusmenu` + GTK 3/4 `org.gtk.Menus` /
//! `org.gtk.Actions`) and Unity 7 Top Panel system indicators on a non-blocking worker thread.

use futures_lite::StreamExt;
use std::{
    collections::{HashMap, HashSet},
    fs,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError, Sender},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use zbus::{
    blocking::Connection,
    zvariant::{OwnedValue, Value},
};

const STATUS_POLL_INTERVAL: Duration = Duration::from_secs(5);
const MAX_MENU_DEPTH: usize = 8;

#[derive(Debug, Clone)]
pub struct MenuEntry {
    pub id: String,
    pub label: String,
    pub enabled: bool,
    pub is_separator: bool,
    pub action: Option<String>,
    pub dbusmenu_id: Option<i32>,
    pub children: Vec<MenuEntry>,
}

#[derive(Debug, Clone)]
pub struct HudCommand {
    pub title: String,
    pub breadcrumb: String,
    pub action: Option<String>,
    pub dbusmenu_id: Option<i32>,
    pub service: String,
    pub path: String,
    pub is_gtk: bool,
}

#[derive(Debug, Clone)]
pub struct WindowMenuData {
    pub window_id: u64,
    pub top_items: Vec<MenuEntry>,
    pub flat_commands: Vec<HudCommand>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemStatus {
    pub clock_text: String,
    pub date_text: String,
    pub battery_pct: Option<u8>,
    pub battery_charging: bool,
    pub volume_pct: Option<u8>,
    pub muted: bool,
    pub network_online: bool,
}

#[derive(Debug, Clone)]
struct MenuTarget {
    service: String,
    menu_path: String,
    gtk_app_path: String,
    gtk_window_path: String,
    is_gtk: bool,
}

#[derive(Clone)]
enum WorkerCmd {
    ClearMenu,
    FetchMenu {
        window_id: u64,
        app_id: String,
        appmenu_service: String,
        appmenu_path: String,
        gtk_bus_name: String,
        gtk_menubar_path: String,
        gtk_appmenu_path: String,
        gtk_window_path: String,
    },
    ActivateEntry {
        window_id: u64,
        action: Option<String>,
        dbusmenu_id: Option<i32>,
    },
    ActivateCommand {
        cmd: HudCommand,
    },
    PowerAction {
        action: String,
    },
}

struct SharedState {
    menus: HashMap<u64, WindowMenuData>,
    targets: HashMap<u64, MenuTarget>,
    status: SystemStatus,
}

pub struct SystemServices {
    tx: Sender<WorkerCmd>,
    shared: Arc<Mutex<SharedState>>,
    dirty: Arc<AtomicBool>,
}

impl SystemServices {
    /// Spawn the background D-Bus + system status worker thread.
    pub fn start() -> Self {
        let (tx, rx) = mpsc::channel();
        let initial_status = poll_system_status();
        let shared = Arc::new(Mutex::new(SharedState {
            menus: HashMap::new(),
            targets: HashMap::new(),
            status: initial_status,
        }));
        let dirty = Arc::new(AtomicBool::new(true));

        let shared_bg = Arc::clone(&shared);
        let dirty_bg = Arc::clone(&dirty);

        let _ = thread::Builder::new()
            .name("unity-system-services".into())
            .spawn(move || {
                worker_loop(rx, shared_bg, dirty_bg);
            });

        Self { tx, shared, dirty }
    }

    /// Asynchronously fetch a window's Global Menu via `com.canonical.dbusmenu` or `org.gtk.Menus`.
    #[allow(clippy::too_many_arguments)]
    pub fn request_window_menu(
        &self,
        window_id: u64,
        app_id: String,
        appmenu_service: String,
        appmenu_path: String,
        gtk_bus_name: String,
        gtk_menubar_path: String,
        gtk_appmenu_path: String,
        gtk_window_path: String,
    ) {
        let _ = self.tx.send(WorkerCmd::FetchMenu {
            window_id,
            app_id,
            appmenu_service,
            appmenu_path,
            gtk_bus_name,
            gtk_menubar_path,
            gtk_appmenu_path,
            gtk_window_path,
        });
    }

    pub fn clear_menu(&self) {
        let _ = self.tx.send(WorkerCmd::ClearMenu);
    }

    /// Asynchronously activate a clicked menu entry on the owning application over D-Bus.
    pub fn activate_menu_item(&self, window_id: u64, entry: &MenuEntry) {
        if !entry.enabled || entry.is_separator {
            return;
        }
        let _ = self.tx.send(WorkerCmd::ActivateEntry {
            window_id,
            action: entry.action.clone(),
            dbusmenu_id: entry.dbusmenu_id,
        });
    }

    /// Asynchronously activate a flattened HUD command directly over D-Bus.
    pub fn activate_hud_command(&self, cmd: &HudCommand) {
        let _ = self.tx.send(WorkerCmd::ActivateCommand { cmd: cmd.clone() });
    }

    /// Return the latest cached menu tree and HUD command list for `window_id`.
    pub fn menu_for_window(&self, window_id: u64) -> Option<WindowMenuData> {
        self.shared
            .lock()
            .ok()
            .and_then(|s| s.menus.get(&window_id).cloned())
    }

    /// Return the latest polled Top Panel system status snapshot.
    pub fn status(&self) -> SystemStatus {
        self.shared
            .lock()
            .map(|s| s.status.clone())
            .unwrap_or_default()
    }

    /// Trigger a session/system power action (`"lock"`, `"suspend"`, `"reboot"`, `"shutdown"`).
    pub fn trigger_power_action(&self, action: &str) {
        let _ = self.tx.send(WorkerCmd::PowerAction {
            action: action.to_string(),
        });
    }

    /// Return `true` once whenever menus or system indicators have changed.
    pub fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::AcqRel)
    }
}

/// Strip GTK/Unity mnemonic underscores (`_File` -> `File`, `__` -> `_`).
pub fn strip_menu_mnemonic(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '_' {
            if let Some(&'_') = chars.peek() {
                chars.next();
                out.push('_');
            }
        } else {
            out.push(ch);
        }
    }
    out.trim().to_string()
}

// Keep subscriptions on the D-Bus worker, never on the compositor thread.
// Dropping the watch cancels the signal streams and balances GTK Start/End.
#[derive(Default)]
struct MenuWatch {
    changed: Arc<AtomicBool>,
    streams: Vec<zbus::Task<()>>,
    gtk: Vec<(Connection, String, String, Vec<u32>)>,
}

impl MenuWatch {
    fn subscribe(&mut self, conn: &Connection, service: &str, path: &str, iface: &str) -> zbus::Result<()> {
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(service)?.path(path)?.interface(iface)?.build();
        let mut stream = zbus::blocking::MessageIterator::for_match_rule(rule, conn, None)?.into_inner();
        let changed = self.changed.clone();
        self.streams.push(conn.inner().executor().spawn(async move {
            while let Some(Ok(msg)) = stream.next().await {
                if matches!(msg.header().member().map(|m| m.as_str()),
                    Some("Changed" | "LayoutUpdated" | "ItemsPropertiesUpdated")) {
                    changed.store(true, Ordering::Release);
                }
            }
        }, "unity-menu-signals"));
        Ok(())
    }
}

impl Drop for MenuWatch {
    fn drop(&mut self) {
        self.streams.clear();
        for (conn, bus, path, groups) in self.gtk.drain(..) {
            let _ = conn.call_method(Some(bus.as_str()), path.as_str(), Some("org.gtk.Menus"), "End", &(groups,));
        }
    }
}

fn worker_loop(
    rx: mpsc::Receiver<WorkerCmd>,
    shared: Arc<Mutex<SharedState>>,
    dirty: Arc<AtomicBool>,
) {
    let mut session_bus = Connection::session().ok();
    let mut system_bus: Option<Connection> = None;
    let mut next_poll = Instant::now() + STATUS_POLL_INTERVAL;

    let mut active = None;
    let mut watch = MenuWatch::default();
    loop {
        let mut wait = next_poll.saturating_duration_since(Instant::now());
        if !watch.streams.is_empty() {
            wait = wait.min(Duration::from_millis(50));
        }
        let cmd = match rx.recv_timeout(wait) {
            Ok(cmd) => Some(cmd),
            Err(RecvTimeoutError::Timeout) if watch.changed.swap(false, Ordering::AcqRel) => active.clone(),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        if let Some(cmd) = cmd {
            if session_bus.is_none() {
                session_bus = Connection::session().ok();
            }
            match cmd {
                WorkerCmd::FetchMenu { .. } => active = Some(cmd.clone()),
                WorkerCmd::ClearMenu => active = None,
                _ => {}
            }
            handle_worker_cmd(cmd, &mut session_bus, &mut system_bus, &shared, &dirty, &mut watch);
        }
        if Instant::now() >= next_poll {
            let latest = poll_system_status();
            if let Ok(mut guard) = shared.lock() {
                if guard.status != latest {
                    guard.status = latest;
                    dirty.store(true, Ordering::Release);
                }
            }
            next_poll = Instant::now() + STATUS_POLL_INTERVAL;
        }
    }
}

fn handle_worker_cmd(
    cmd: WorkerCmd,
    session_bus: &mut Option<Connection>,
    system_bus: &mut Option<Connection>,
    shared: &Arc<Mutex<SharedState>>,
    dirty: &Arc<AtomicBool>,
    watch: &mut MenuWatch,
) {
    match cmd {
        WorkerCmd::ClearMenu => {
            *watch = MenuWatch::default();
            if let Ok(mut guard) = shared.lock() {
                guard.menus.clear();
                guard.targets.clear();
            }
        }
        WorkerCmd::FetchMenu {
            window_id,
            app_id,
            appmenu_service,
            appmenu_path,
            gtk_bus_name,
            gtk_menubar_path,
            gtk_appmenu_path,
            gtk_window_path,
        } => {
            let Some(conn) = session_bus.as_ref() else {
                return;
            };
            let mut next = MenuWatch::default();
            let fetched = fetch_window_menu(
                &mut next, conn,
                window_id,
                &app_id,
                &appmenu_service,
                &appmenu_path,
                &gtk_bus_name,
                &gtk_menubar_path,
                &gtk_appmenu_path,
                &gtk_window_path,
            );
            // Install the new listener before retiring the previous one so
            // a change during GetLayout/Start is picked up on the next tick.
            *watch = next;
            if let Ok(mut guard) = shared.lock() {
                guard.menus.clear();
                guard.targets.clear();
                if let Some((menu_data, target)) = fetched {
                    guard.menus.insert(window_id, menu_data);
                    guard.targets.insert(window_id, target);
                }
                dirty.store(true, Ordering::Release);
            }
        }
        WorkerCmd::ActivateEntry {
            window_id,
            action,
            dbusmenu_id,
        } => {
            let Some(conn) = session_bus.as_ref() else {
                return;
            };
            let target = shared
                .lock()
                .ok()
                .and_then(|g| g.targets.get(&window_id).cloned());
            let Some(target) = target else {
                return;
            };
            if target.is_gtk {
                if let Some(act) = action {
                    activate_gtk_action(
                        conn,
                        &target.service,
                        &target.gtk_app_path,
                        &target.gtk_window_path,
                        &act,
                    );
                }
            } else if let Some(id) = dbusmenu_id {
                activate_dbusmenu_item(conn, &target.service, &target.menu_path, id);
            }
        }
        WorkerCmd::ActivateCommand { cmd } => {
            let Some(conn) = session_bus.as_ref() else {
                return;
            };
            if cmd.is_gtk {
                if let Some(act) = cmd.action {
                    activate_gtk_action(conn, &cmd.service, &cmd.path, &cmd.path, &act);
                }
            } else if let Some(id) = cmd.dbusmenu_id {
                activate_dbusmenu_item(conn, &cmd.service, &cmd.path, id);
            }
        }
        WorkerCmd::PowerAction { action } => {
            if system_bus.is_none() {
                *system_bus = Connection::system().ok();
            }
            execute_power_action(system_bus.as_ref(), &action);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn fetch_window_menu(
    watch: &mut MenuWatch,
    conn: &Connection,
    window_id: u64,
    app_id: &str,
    appmenu_service: &str,
    appmenu_path: &str,
    gtk_bus_name: &str,
    gtk_menubar_path: &str,
    gtk_appmenu_path: &str,
    gtk_window_path: &str,
) -> Option<(WindowMenuData, MenuTarget)> {
    // Path A: Canonical `com.canonical.dbusmenu` (Qt5/Qt6, Electron, GTK appmenu-gtk-module).
    if !appmenu_service.is_empty() && !appmenu_path.is_empty() {
        let _ = watch.subscribe(conn, appmenu_service, appmenu_path, "com.canonical.dbusmenu");
        if let Some(top_items) = fetch_dbusmenu_layout(conn, appmenu_service, appmenu_path) {
            let mut flat_commands = Vec::new();
            collect_hud_commands(
                &top_items,
                &[],
                appmenu_service,
                appmenu_path,
                false,
                &mut flat_commands,
            );
            let target = MenuTarget {
                service: appmenu_service.to_string(),
                menu_path: appmenu_path.to_string(),
                gtk_app_path: String::new(),
                gtk_window_path: String::new(),
                is_gtk: false,
            };
            return Some((
                WindowMenuData {
                    window_id,
                    top_items,
                    flat_commands,
                },
                target,
            ));
        }
    }

    // Path B: Native GTK 3/4 `org.gtk.Menus` + `org.gtk.Actions`.
    let (bus, menubar_path, appmenu_path_resolved, app_path, win_path) = resolve_gtk_endpoints(
        conn,
        app_id,
        gtk_bus_name,
        gtk_menubar_path,
        gtk_appmenu_path,
        gtk_window_path,
    )?;

    let mut top_items = Vec::new();
    let mut active_menu_path = String::new();

    if !menubar_path.is_empty() {
        if let Some(items) = fetch_gtk_menu(watch, conn, &bus, &menubar_path) {
            if !items.is_empty() {
                top_items = items;
                active_menu_path = menubar_path.clone();
            }
        }
    }
    if top_items.is_empty() && !appmenu_path_resolved.is_empty() {
        if let Some(items) = fetch_gtk_menu(watch, conn, &bus, &appmenu_path_resolved) {
            if !items.is_empty() {
                top_items = items;
                active_menu_path = appmenu_path_resolved.clone();
            }
        }
    }

    if top_items.is_empty() {
        return None;
    }

    let action_default_path = if !win_path.is_empty() {
        win_path.clone()
    } else {
        app_path.clone()
    };

    let mut flat_commands = Vec::new();
    collect_hud_commands_gtk(&top_items, &[], &bus, &app_path, &win_path, &mut flat_commands);

    let target = MenuTarget {
        service: bus,
        menu_path: if active_menu_path.is_empty() {
            action_default_path
        } else {
            active_menu_path
        },
        gtk_app_path: app_path,
        gtk_window_path: win_path,
        is_gtk: true,
    };

    Some((
        WindowMenuData {
            window_id,
            top_items,
            flat_commands,
        },
        target,
    ))
}

// ---------------------------------------------------------------------------
// Path A: com.canonical.dbusmenu
// ---------------------------------------------------------------------------

type DbusMenuNodeTuple = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);
type DbusMenuLayoutReply = (u32, DbusMenuNodeTuple);

fn fetch_dbusmenu_layout(conn: &Connection, service: &str, path: &str) -> Option<Vec<MenuEntry>> {
    let props: Vec<&str> = vec!["label", "enabled", "visible", "type", "children-display"];
    let reply = conn
        .call_method(
            Some(service),
            path,
            Some("com.canonical.dbusmenu"),
            "GetLayout",
            &(0i32, -1i32, props),
        )
        .ok()?;

    let (_revision, root): DbusMenuLayoutReply = reply.body().deserialize().ok()?;

    let mut top = Vec::new();
    for child in &root.2 {
        if let Some(entry) = parse_dbusmenu_node(child, 0) {
            top.push(entry);
        }
    }
    Some(top)
}

fn parse_dbusmenu_node(val: &OwnedValue, depth: usize) -> Option<MenuEntry> {
    if depth > MAX_MENU_DEPTH {
        return None;
    }
    let inner = unwrap_value(val);
    let Value::Structure(structure) = inner else {
        return None;
    };
    let fields = structure.fields();
    if fields.len() < 3 {
        return None;
    }

    let id = value_as_i32(&fields[0])?;
    let props = value_as_prop_map(&fields[1]);

    if props.get("visible").copied().and_then(value_as_bool) == Some(false) {
        return None;
    }

    let is_separator = props
        .get("type")
        .copied()
        .and_then(value_as_str)
        .is_some_and(|t| t == "separator");
    let enabled = props
        .get("enabled")
        .copied()
        .and_then(value_as_bool)
        .unwrap_or(true);
    let raw_label = props
        .get("label")
        .copied()
        .and_then(value_as_str)
        .unwrap_or_default();
    let label = strip_menu_mnemonic(&raw_label);

    let mut children = Vec::new();
    if let Value::Array(arr) = unwrap_value(&fields[2]) {
        for item in arr.iter() {
            if let Ok(owned) = item.try_to_owned() {
                if let Some(child_entry) = parse_dbusmenu_node(&owned, depth + 1) {
                    children.push(child_entry);
                }
            }
        }
    }

    if !is_separator && label.is_empty() && children.is_empty() {
        return None;
    }

    Some(MenuEntry {
        id: format!("dbusmenu:{id}"),
        label,
        enabled,
        is_separator,
        action: None,
        dbusmenu_id: Some(id),
        children,
    })
}

fn activate_dbusmenu_item(conn: &Connection, service: &str, path: &str, id: i32) {
    let empty_data = Value::from("");
    let _ = conn.call_method(
        Some(service),
        path,
        Some("com.canonical.dbusmenu"),
        "Event",
        &(id, "clicked", empty_data, 0u32),
    );
}

// ---------------------------------------------------------------------------
// Path B: Native GTK 3/4 org.gtk.Menus & org.gtk.Actions
// ---------------------------------------------------------------------------

fn resolve_gtk_endpoints(
    conn: &Connection,
    app_id: &str,
    gtk_bus_name: &str,
    gtk_menubar_path: &str,
    gtk_appmenu_path: &str,
    gtk_window_path: &str,
) -> Option<(String, String, String, String, String)> {
    let bus = if !gtk_bus_name.is_empty() {
        gtk_bus_name.to_string()
    } else {
        resolve_gtk_bus_from_app_id(conn, app_id)?
    };

    let base_path = derive_gtk_base_path(&bus, app_id, gtk_menubar_path, gtk_appmenu_path, gtk_window_path);
    let menubar_path = if !gtk_menubar_path.is_empty() {
        gtk_menubar_path.to_string()
    } else if !base_path.is_empty() {
        format!("{base_path}/menus/menubar")
    } else {
        String::new()
    };
    let appmenu_path = if !gtk_appmenu_path.is_empty() {
        gtk_appmenu_path.to_string()
    } else if !base_path.is_empty() {
        format!("{base_path}/menus/appmenu")
    } else {
        String::new()
    };
    let window_path = if !gtk_window_path.is_empty() {
        gtk_window_path.to_string()
    } else if !base_path.is_empty() {
        format!("{base_path}/window/1")
    } else {
        String::new()
    };

    if menubar_path.is_empty() && appmenu_path.is_empty() {
        return None;
    }

    Some((bus, menubar_path, appmenu_path, base_path, window_path))
}

fn resolve_gtk_bus_from_app_id(conn: &Connection, app_id: &str) -> Option<String> {
    let cleaned = app_id.trim().strip_suffix(".desktop").unwrap_or(app_id.trim());
    if cleaned.is_empty() {
        return None;
    }

    let reply = conn
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "ListNames",
            &(),
        )
        .ok()?;
    let names: Vec<String> = reply.body().deserialize().ok()?;

    // 1. Exact match (case-insensitive).
    if let Some(exact) = names.iter().find(|n| n.eq_ignore_ascii_case(cleaned)) {
        return Some(exact.clone());
    }

    // 2. Suffix match (e.g. `gedit` -> `org.gnome.gedit`, `nautilus` -> `org.gnome.Nautilus`).
    let suffix = format!(".{}", cleaned.to_ascii_lowercase());
    if let Some(matched) = names
        .iter()
        .find(|n| !n.starts_with(':') && n.to_ascii_lowercase().ends_with(&suffix))
    {
        return Some(matched.clone());
    }

    // 3. If app_id itself looks like a well-known D-Bus name, try it directly.
    if cleaned.contains('.') {
        return Some(cleaned.to_string());
    }
    None
}

fn derive_gtk_base_path(
    bus: &str,
    app_id: &str,
    menubar_path: &str,
    appmenu_path: &str,
    window_path: &str,
) -> String {
    for p in [menubar_path, appmenu_path] {
        if let Some(prefix) = p.strip_suffix("/menus/menubar").or_else(|| p.strip_suffix("/menus/appmenu")) {
            if !prefix.is_empty() {
                return prefix.to_string();
            }
        }
    }
    if let Some((prefix, _)) = window_path.rsplit_once("/window/") {
        if !prefix.is_empty() {
            return prefix.to_string();
        }
    }
    let name = if !bus.starts_with(':') && bus.contains('.') {
        bus
    } else {
        app_id.trim().strip_suffix(".desktop").unwrap_or(app_id.trim())
    };
    if name.is_empty() || name.starts_with(':') {
        return String::new();
    }
    format!("/{}", name.replace('.', "/").replace('-', "_"))
}

type GtkMenuGroupItem = (u32, u32, Vec<HashMap<String, OwnedValue>>);
type GtkMenuGroups = HashMap<(u32, u32), Vec<HashMap<String, OwnedValue>>>;

fn fetch_gtk_menu(watch: &mut MenuWatch, conn: &Connection, bus: &str, path: &str) -> Option<Vec<MenuEntry>> {
    let _ = watch.subscribe(conn, bus, path, "org.gtk.Menus");
    let initial_groups: Vec<u32> = (0..10).collect();
    let reply = conn
        .call_method(
            Some(bus),
            path,
            Some("org.gtk.Menus"),
            "Start",
            &(initial_groups.clone(),),
        )
        .ok()?;

    watch.gtk.push((conn.clone(), bus.into(), path.into(), initial_groups.clone()));
    let raw_groups: Vec<GtkMenuGroupItem> = reply.body().deserialize().ok()?;

    let mut started_groups: HashSet<u32> = initial_groups.into_iter().collect();
    let mut map: GtkMenuGroups = HashMap::new();
    for (group, menu_id, items) in raw_groups {
        map.insert((group, menu_id), items);
    }

    // Fetch any referenced submenu/section subscription groups beyond 0..10 (up to 2 hops).
    for _ in 0..2 {
        let missing: Vec<u32> = find_missing_gtk_groups(&map, &started_groups);
        if missing.is_empty() {
            break;
        }
        if let Ok(extra_reply) = conn.call_method(
            Some(bus),
            path,
            Some("org.gtk.Menus"),
            "Start",
            &(missing.clone(),),
        ) {
            watch.gtk.last_mut()?.3.extend_from_slice(&missing);
            if let Ok(extra_groups) = extra_reply.body().deserialize::<Vec<GtkMenuGroupItem>>() {
                for (group, menu_id, items) in extra_groups {
                    map.insert((group, menu_id), items);
                }
            }
        }
        started_groups.extend(missing);
    }

    let mut visited = HashSet::new();
    let entries = build_gtk_entries(&map, (0, 0), 0, &mut visited);
    Some(entries)
}

fn find_missing_gtk_groups(map: &GtkMenuGroups, started: &HashSet<u32>) -> Vec<u32> {
    let mut missing = HashSet::new();
    for items in map.values() {
        for item in items {
            for key in [":submenu", ":section"] {
                if let Some((group, _)) = item.get(key).and_then(value_as_u32_pair) {
                    if !started.contains(&group) {
                        missing.insert(group);
                    }
                }
            }
        }
    }
    missing.into_iter().collect()
}

fn build_gtk_entries(
    map: &GtkMenuGroups,
    key: (u32, u32),
    depth: usize,
    visited: &mut HashSet<(u32, u32)>,
) -> Vec<MenuEntry> {
    if depth > MAX_MENU_DEPTH || !visited.insert(key) {
        return Vec::new();
    }
    let Some(items) = map.get(&key) else {
        visited.remove(&key);
        return Vec::new();
    };

    let mut out = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        if let Some(section_ref) = item.get(":section").and_then(value_as_u32_pair) {
            let section_entries = build_gtk_entries(map, section_ref, depth + 1, visited);
            if !section_entries.is_empty() {
                if !out.is_empty() && !out.last().is_some_and(|e: &MenuEntry| e.is_separator) {
                    out.push(MenuEntry {
                        id: format!("sep:{}:{}:{idx}", key.0, key.1),
                        label: String::new(),
                        enabled: false,
                        is_separator: true,
                        action: None,
                        dbusmenu_id: None,
                        children: Vec::new(),
                    });
                }
                out.extend(section_entries);
            }
            continue;
        }

        let raw_label = item
            .get("label")
            .and_then(|v| value_as_str(v))
            .unwrap_or_default();
        let label = strip_menu_mnemonic(&raw_label);
        let action = item.get("action").and_then(|v| value_as_str(v));
        let children = item
            .get(":submenu")
            .and_then(value_as_u32_pair)
            .map(|sub_ref| build_gtk_entries(map, sub_ref, depth + 1, visited))
            .unwrap_or_default();

        if label.is_empty() && children.is_empty() {
            continue;
        }

        out.push(MenuEntry {
            id: action
                .clone()
                .unwrap_or_else(|| format!("gtk:{}:{}:{idx}", key.0, key.1)),
            label,
            enabled: true,
            is_separator: false,
            action,
            dbusmenu_id: None,
            children,
        });
    }

    visited.remove(&key);
    out
}

fn activate_gtk_action(
    conn: &Connection,
    service: &str,
    app_path: &str,
    window_path: &str,
    full_action: &str,
) {
    let (primary_path, fallback_path, action_name) =
        if let Some(rest) = full_action.strip_prefix("app.") {
            (app_path, window_path, rest)
        } else if let Some(rest) = full_action.strip_prefix("win.") {
            (window_path, app_path, rest)
        } else {
            (window_path, app_path, full_action)
        };

    let params: Vec<Value<'_>> = Vec::new();
    let platform_data: HashMap<&str, Value<'_>> = HashMap::new();

    for path in [primary_path, fallback_path] {
        if path.is_empty() {
            continue;
        }
        if conn
            .call_method(
                Some(service),
                path,
                Some("org.gtk.Actions"),
                "Activate",
                &(action_name, &params, &platform_data),
            )
            .is_ok()
        {
            return;
        }
    }
}

fn collect_hud_commands(
    entries: &[MenuEntry],
    trail: &[String],
    service: &str,
    path: &str,
    is_gtk: bool,
    out: &mut Vec<HudCommand>,
) {
    for entry in entries {
        if entry.is_separator || !entry.enabled {
            continue;
        }
        if !entry.children.is_empty() {
            let mut next_trail = trail.to_vec();
            if !entry.label.is_empty() {
                next_trail.push(entry.label.clone());
            }
            collect_hud_commands(&entry.children, &next_trail, service, path, is_gtk, out);
        } else if !entry.label.is_empty() {
            let breadcrumb = if trail.is_empty() {
                entry.label.clone()
            } else {
                format!("{} > {}", trail.join(" > "), entry.label)
            };
            out.push(HudCommand {
                title: entry.label.clone(),
                breadcrumb,
                action: entry.action.clone(),
                dbusmenu_id: entry.dbusmenu_id,
                service: service.to_string(),
                path: path.to_string(),
                is_gtk,
            });
        }
    }
}

fn collect_hud_commands_gtk(
    entries: &[MenuEntry],
    trail: &[String],
    service: &str,
    app_path: &str,
    win_path: &str,
    out: &mut Vec<HudCommand>,
) {
    for entry in entries {
        if entry.is_separator || !entry.enabled {
            continue;
        }
        if !entry.children.is_empty() {
            let mut next_trail = trail.to_vec();
            if !entry.label.is_empty() {
                next_trail.push(entry.label.clone());
            }
            collect_hud_commands_gtk(&entry.children, &next_trail, service, app_path, win_path, out);
        } else if !entry.label.is_empty() {
            let target_path = match entry.action.as_deref() {
                Some(a) if a.starts_with("app.") && !app_path.is_empty() => app_path,
                Some(a) if a.starts_with("win.") && !win_path.is_empty() => win_path,
                _ if !win_path.is_empty() => win_path,
                _ => app_path,
            };
            let breadcrumb = if trail.is_empty() {
                entry.label.clone()
            } else {
                format!("{} > {}", trail.join(" > "), entry.label)
            };
            out.push(HudCommand {
                title: entry.label.clone(),
                breadcrumb,
                action: entry.action.clone(),
                dbusmenu_id: None,
                service: service.to_string(),
                path: target_path.to_string(),
                is_gtk: true,
            });
        }
    }
}

// ---------------------------------------------------------------------------
// zvariant extraction helpers
// ---------------------------------------------------------------------------

fn unwrap_value<'a>(mut val: &'a Value<'a>) -> &'a Value<'a> {
    while let Value::Value(inner) = val {
        val = inner.as_ref();
    }
    val
}

fn value_as_str(val: &Value<'_>) -> Option<String> {
    match unwrap_value(val) {
        Value::Str(s) => Some(s.as_str().to_string()),
        _ => None,
    }
}

fn value_as_bool(val: &Value<'_>) -> Option<bool> {
    match unwrap_value(val) {
        Value::Bool(b) => Some(*b),
        _ => None,
    }
}

fn value_as_i32(val: &Value<'_>) -> Option<i32> {
    match unwrap_value(val) {
        Value::I32(v) => Some(*v),
        Value::U32(v) => i32::try_from(*v).ok(),
        Value::I16(v) => Some(i32::from(*v)),
        Value::U16(v) => Some(i32::from(*v)),
        _ => None,
    }
}

fn value_as_u32(val: &Value<'_>) -> Option<u32> {
    match unwrap_value(val) {
        Value::U32(v) => Some(*v),
        Value::I32(v) => u32::try_from(*v).ok(),
        Value::U16(v) => Some(u32::from(*v)),
        Value::U8(v) => Some(u32::from(*v)),
        _ => None,
    }
}

fn value_as_u32_pair(val: &OwnedValue) -> Option<(u32, u32)> {
    let Value::Structure(s) = unwrap_value(val) else {
        return None;
    };
    let fields = s.fields();
    if fields.len() < 2 {
        return None;
    }
    Some((value_as_u32(&fields[0])?, value_as_u32(&fields[1])?))
}

fn value_as_prop_map<'a>(val: &'a Value<'a>) -> HashMap<String, &'a Value<'a>> {
    let mut out = HashMap::new();
    let Value::Dict(dict) = unwrap_value(val) else {
        return out;
    };
    for (k, v) in dict.iter() {
        if let Some(key) = value_as_str(k) {
            out.insert(key, v);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// System status polling & power actions
// ---------------------------------------------------------------------------

fn poll_system_status() -> SystemStatus {
    let (clock_text, date_text) = read_clock_and_date();
    let (battery_pct, battery_charging) = read_battery_status();
    let (volume_pct, muted) = read_audio_status();
    let network_online = read_network_online();

    SystemStatus {
        clock_text,
        date_text,
        battery_pct,
        battery_charging,
        volume_pct,
        muted,
        network_online,
    }
}

fn read_clock_and_date() -> (String, String) {
    if let Ok(output) = Command::new("date")
        .arg("+%H:%M\n%a %d %b")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    {
        if output.status.success() {
            if let Ok(text) = String::from_utf8(output.stdout) {
                let mut lines = text.lines();
                let clock = lines.next().unwrap_or("").trim().to_string();
                let date = lines.next().unwrap_or("").trim().to_string();
                if !clock.is_empty() {
                    return (clock, date);
                }
            }
        }
    }
    ("--:--".to_string(), String::new())
}

fn read_battery_status() -> (Option<u8>, bool) {
    let Ok(entries) = fs::read_dir("/sys/class/power_supply") else {
        return (None, false);
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with("BAT") {
            continue;
        }
        let path = entry.path();
        let pct = fs::read_to_string(path.join("capacity"))
            .ok()
            .and_then(|s| s.trim().parse::<u8>().ok())
            .map(|v| v.min(100));
        let status = fs::read_to_string(path.join("status")).unwrap_or_default();
        let charging = status.trim().eq_ignore_ascii_case("Charging");
        if pct.is_some() {
            return (pct, charging);
        }
    }
    (None, false)
}

fn read_audio_status() -> (Option<u8>, bool) {
    // Prefer PipeWire's `wpctl`, then fall back to `pactl`.
    if let Ok(out) = Command::new("wpctl")
        .args(["get-volume", "@DEFAULT_AUDIO_SINK@"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    {
        if out.status.success() {
            if let Ok(text) = String::from_utf8(out.stdout) {
                if let Some(parsed) = parse_wpctl_volume(&text) {
                    return parsed;
                }
            }
        }
    }

    let vol = Command::new("pactl")
        .args(["get-sink-volume", "@DEFAULT_SINK@"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|t| parse_pactl_volume(&t));

    let muted = Command::new("pactl")
        .args(["get-sink-mute", "@DEFAULT_SINK@"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .is_some_and(|t| t.to_ascii_lowercase().contains("yes"));

    (vol, muted)
}

fn parse_wpctl_volume(output: &str) -> Option<(Option<u8>, bool)> {
    let muted = output.contains("[MUTED]");
    let num = output
        .split_whitespace()
        .find_map(|tok| tok.parse::<f32>().ok())?;
    let pct = (num * 100.0).round().clamp(0.0, 100.0) as u8;
    Some((Some(pct), muted))
}

fn parse_pactl_volume(output: &str) -> Option<u8> {
    for tok in output.split_whitespace() {
        if let Some(num) = tok.strip_suffix('%') {
            if let Ok(v) = num.parse::<u16>() {
                return Some(v.min(100) as u8);
            }
        }
    }
    None
}

fn read_network_online() -> bool {
    let Ok(entries) = fs::read_dir("/sys/class/net") else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name == "lo" {
            continue;
        }
        let operstate = fs::read_to_string(entry.path().join("operstate")).unwrap_or_default();
        if operstate.trim().eq_ignore_ascii_case("up") {
            return true;
        }
    }
    false
}

fn execute_power_action(system_bus: Option<&Connection>, action: &str) {
    let (dbus_method, loginctl_arg) = match action {
        "lock" => ("LockSessions", "lock-session"),
        "suspend" => ("Suspend", "suspend"),
        "reboot" => ("Reboot", "reboot"),
        "shutdown" => ("PowerOff", "poweroff"),
        _ => return,
    };

    if let Some(conn) = system_bus {
        let res = if action == "lock" {
            conn.call_method(
                Some("org.freedesktop.login1"),
                "/org/freedesktop/login1",
                Some("org.freedesktop.login1.Manager"),
                dbus_method,
                &(),
            )
        } else {
            conn.call_method(
                Some("org.freedesktop.login1"),
                "/org/freedesktop/login1",
                Some("org.freedesktop.login1.Manager"),
                dbus_method,
                &(true,),
            )
        };
        if res.is_ok() {
            return;
        }
    }

    let _ = Command::new("loginctl")
        .arg(loginctl_arg)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_menu_mnemonic_handles_single_and_escaped_underscores() {
        assert_eq!(strip_menu_mnemonic("_File"), "File");
        assert_eq!(strip_menu_mnemonic("Save _As…"), "Save As…");
        assert_eq!(strip_menu_mnemonic("foo__bar"), "foo_bar");
        assert_eq!(strip_menu_mnemonic("_Edit __Preferences"), "Edit _Preferences");
        assert_eq!(strip_menu_mnemonic("  _Quit  "), "Quit");
    }

    #[test]
    fn volume_parsers_handle_wpctl_and_pactl() {
        assert_eq!(parse_wpctl_volume("Volume: 0.65\n"), Some((Some(65), false)));
        assert_eq!(
            parse_wpctl_volume("Volume: 0.42 [MUTED]\n"),
            Some((Some(42), true))
        );
        assert_eq!(
            parse_pactl_volume("Volume: front-left: 52428 /  80% / -5.81 dB"),
            Some(80)
        );
    }

    #[test]
    fn hud_command_flattening_builds_breadcrumbs_and_skips_disabled_or_separators() {
        let tree = vec![MenuEntry {
            id: "file".into(),
            label: "File".into(),
            enabled: true,
            is_separator: false,
            action: None,
            dbusmenu_id: Some(1),
            children: vec![
                MenuEntry {
                    id: "open".into(),
                    label: "Open".into(),
                    enabled: true,
                    is_separator: false,
                    action: Some("win.open".into()),
                    dbusmenu_id: None,
                    children: vec![],
                },
                MenuEntry {
                    id: "sep".into(),
                    label: String::new(),
                    enabled: false,
                    is_separator: true,
                    action: None,
                    dbusmenu_id: None,
                    children: vec![],
                },
                MenuEntry {
                    id: "disabled".into(),
                    label: "Revert".into(),
                    enabled: false,
                    is_separator: false,
                    action: Some("win.revert".into()),
                    dbusmenu_id: None,
                    children: vec![],
                },
                MenuEntry {
                    id: "export".into(),
                    label: "Export".into(),
                    enabled: true,
                    is_separator: false,
                    action: None,
                    dbusmenu_id: None,
                    children: vec![MenuEntry {
                        id: "pdf".into(),
                        label: "PDF".into(),
                        enabled: true,
                        is_separator: false,
                        action: Some("app.export-pdf".into()),
                        dbusmenu_id: None,
                        children: vec![],
                    }],
                },
            ],
        }];

        let mut cmds = Vec::new();
        collect_hud_commands_gtk(
            &tree,
            &[],
            "org.gnome.App",
            "/org/gnome/App",
            "/org/gnome/App/window/1",
            &mut cmds,
        );
        assert_eq!(cmds.len(), 2);
        assert_eq!(cmds[0].title, "Open");
        assert_eq!(cmds[0].breadcrumb, "File > Open");
        assert_eq!(cmds[0].path, "/org/gnome/App/window/1");
        assert_eq!(cmds[1].title, "PDF");
        assert_eq!(cmds[1].breadcrumb, "File > Export > PDF");
        assert_eq!(cmds[1].path, "/org/gnome/App");
    }

    #[test]
    fn derive_gtk_base_path_prefers_declared_paths_then_bus_name() {
        assert_eq!(
            derive_gtk_base_path(":1.99", "gedit", "/org/gnome/gedit/menus/menubar", "", ""),
            "/org/gnome/gedit"
        );
        assert_eq!(
            derive_gtk_base_path("org.gnome.Nautilus", "", "", "", ""),
            "/org/gnome/Nautilus"
        );
        assert_eq!(
            derive_gtk_base_path(":1.42", "org.gtk.Demo4.desktop", "", "", ""),
            "/org/gtk/Demo4"
        );
    }
}
