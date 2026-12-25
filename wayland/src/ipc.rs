// SPDX-License-Identifier: GPL-3.0-or-later
//! Zero-dependency Unix socket NDJSON IPC server bridging Smithay with Unity 7's
//! WindowManager and ApplicationManager abstractions.

use crate::{window_ext, Result, Unity};
use smithay::{
    desktop::Window,
    reexports::calloop::{generic::Generic, EventLoop, Interest, Mode, PostAction},
    utils::{Logical, Point, Rectangle, Size, SERIAL_COUNTER},
};
use std::{
    collections::{HashMap, VecDeque},
    fs,
    io::{ErrorKind, Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
};

struct ClientConn {
    stream: UnixStream,
    read_buf: Vec<u8>,
    subscribed: bool,
    pending: VecDeque<u8>,
    closed: bool,
}

const MAX_COMMAND: usize = 16 * 1024;
const MAX_PENDING: usize = 4 * 1024 * 1024;

impl ClientConn {
    fn enqueue(&mut self, message: &str) {
        if self.closed || self.pending.len() + message.len() > MAX_PENDING {
            self.closed = true;
            return;
        }
        self.pending.extend(message.as_bytes());
    }

    fn flush(&mut self) {
        while !self.pending.is_empty() && !self.closed {
            match self.stream.write(self.pending.as_slices().0) {
                Ok(0) => self.closed = true,
                Ok(n) => {
                    self.pending.drain(..n);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(_) => self.closed = true,
            }
        }
    }
}

pub struct IpcServer {
    socket_path: PathBuf,
    clients: Vec<ClientConn>,
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.socket_path);
    }
}

impl IpcServer {
    pub fn bind(event_loop: &mut EventLoop<'static, Unity>, dir: &Path) -> Result<Self> {
        let socket_path = dir.join(format!("unity-wayland-wm-{}.sock", std::process::id()));
        if socket_path.exists() {
            let _ = fs::remove_file(&socket_path);
        }
        let listener = UnixListener::bind(&socket_path)?;
        listener.set_nonblocking(true)?;
        event_loop.handle().insert_source(
            Generic::new(listener, Interest::READ, Mode::Level),
            |_, listener, state| {
                for _ in 0..128 {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            if stream.set_nonblocking(true).is_err() {
                                continue;
                            }
                            if let Some(ipc) = state.ipc.as_mut() {
                                if ipc.clients.len() >= 128 {
                                    continue;
                                }
                                ipc.clients.push(ClientConn {
                                    stream,
                                    read_buf: Vec::new(),
                                    subscribed: false,
                                    pending: VecDeque::new(),
                                    closed: false,
                                });
                            }
                        }
                        Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                        Err(_) => break,
                    }
                }
                Ok(PostAction::Continue)
            },
        )?;
        Ok(Self {
            socket_path,
            clients: Vec::new(),
        })
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IpcCommand {
    Ping,
    ReloadButtons,
    ReloadWallpaper,
    StartMove(u64),
    ListWindows,
    GetWorkArea,
    SetWorkArea { x: i32, y: i32, w: i32, h: i32 },
    Subscribe,
    Activate(u64),
    Close(u64),
    Maximize(u64),
    Unmaximize(u64),
    Minimize(u64),
    Unminimize(u64),
    Fullscreen(u64),
    Unfullscreen(u64),
    Raise(u64),
    Lower(u64),
    MoveResize { id: u64, x: i32, y: i32, w: i32, h: i32 },
    ShowDesktop(Option<bool>),
    GetWorkspace,
    SetWorkspace { col: u8, row: u8 },
    MoveToWorkspace { id: u64, col: u8, row: u8 },
    RaiseShell(bool),
    TriggerShellAction(String),
    InitiateSpread { all_workspaces: bool },
    ScaleWindowGroup(Vec<u64>),
    TerminateSpread,
    InitiateExpo,
    TerminateExpo,
}

pub fn json_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    out.push('"');
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

// Commands are flat objects with ASCII identifiers and scalar or flat u64-array arguments.
// Reject nested objects, nested arrays, partial tokens, duplicate keys and narrowing conversions.
fn identifier(value: &str) -> Option<&str> {
    let name = value.strip_prefix('"')?.strip_suffix('"')?;
    (!name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')).then_some(name)
}

fn split_top_level_fields(body: &str) -> Option<Vec<&str>> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut in_array = false;
    for (i, b) in body.bytes().enumerate() {
        match b {
            b'[' if !in_array => in_array = true,
            b'[' => return None,
            b']' if in_array => in_array = false,
            b']' => return None,
            b'{' | b'}' => return None,
            b',' if !in_array => {
                parts.push(&body[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    if in_array {
        return None;
    }
    parts.push(&body[start..]);
    Some(parts)
}

fn parse_id_list(raw: &str) -> Option<Vec<u64>> {
    let inner = raw.strip_prefix('[')?.strip_suffix(']')?.trim();
    if inner.is_empty() {
        return Some(Vec::new());
    }
    let mut out = Vec::new();
    for item in inner.split(',') {
        let token = item.trim();
        let val = token
            .parse::<u64>()
            .ok()
            .filter(|&id| id != 0 && token == id.to_string())?;
        if out.len() >= 256 {
            return None;
        }
        out.push(val);
    }
    Some(out)
}

pub fn parse_command(line: &str) -> Option<IpcCommand> {
    let body = line.trim().strip_prefix('{')?.strip_suffix('}')?;
    let mut fields = HashMap::new();
    for pair in split_top_level_fields(body)? {
        let (key, value) = pair.split_once(':')?;
        if fields.insert(identifier(key.trim())?, value.trim()).is_some() {
            return None;
        }
    }
    let op = identifier(fields.remove("op")?)?;
    let number = |key: &str| {
        let raw = *fields.get(key)?;
        let digits = raw.strip_prefix('-').unwrap_or(raw);
        if digits.len() > 1 && digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        raw.parse::<i32>().ok()
    };
    let id = || {
        fields
            .get("id")?
            .parse::<u64>()
            .ok()
            .filter(|&id| id != 0 && fields["id"] == id.to_string())
    };
    let coord = |key| number(key).filter(|n| i16::try_from(*n).is_ok());
    let size = |key, min| number(key).filter(|n| (min..=65535).contains(n));
    let workspace = |key| u8::try_from(number(key)?).ok();
    let expected = match op {
        "reload_wallpaper" | "reload_buttons" | "ping" | "list_windows" | "get_workarea" | "subscribe"
        | "get_workspace" | "terminate_spread" | "initiate_expo" | "terminate_expo" => 0,
        "set_workarea" => 4,
        "move_resize" => 5,
        "set_workspace" => 2,
        "move_to_workspace" => 3,
        "show_desktop" | "initiate_spread" if fields.is_empty() => 0,
        _ => 1,
    };
    if fields.len() != expected {
        return None;
    }
    match op {
        "ping" => Some(IpcCommand::Ping),
        "reload_buttons" => Some(IpcCommand::ReloadButtons),
        "reload_wallpaper" => Some(IpcCommand::ReloadWallpaper),
        "start_move" => Some(IpcCommand::StartMove(id()?)),
        "list_windows" => Some(IpcCommand::ListWindows),
        "get_workarea" => Some(IpcCommand::GetWorkArea),
        "set_workarea" => Some(IpcCommand::SetWorkArea {
            x: coord("x")?,
            y: coord("y")?,
            w: size("w", 0)?,
            h: size("h", 0)?,
        }),
        "subscribe" => Some(IpcCommand::Subscribe),
        "activate" => Some(IpcCommand::Activate(id()?)),
        "close" => Some(IpcCommand::Close(id()?)),
        "maximize" => Some(IpcCommand::Maximize(id()?)),
        "unmaximize" => Some(IpcCommand::Unmaximize(id()?)),
        "minimize" => Some(IpcCommand::Minimize(id()?)),
        "unminimize" => Some(IpcCommand::Unminimize(id()?)),
        "fullscreen" => Some(IpcCommand::Fullscreen(id()?)),
        "unfullscreen" => Some(IpcCommand::Unfullscreen(id()?)),
        "raise" => Some(IpcCommand::Raise(id()?)),
        "lower" => Some(IpcCommand::Lower(id()?)),
        "move_resize" => Some(IpcCommand::MoveResize {
            id: id()?,
            x: coord("x")?,
            y: coord("y")?,
            w: size("w", 1)?,
            h: size("h", 1)?,
        }),
        "show_desktop" => Some(IpcCommand::ShowDesktop(if fields.is_empty() {
            None
        } else {
            Some(fields.get("enabled")?.parse().ok()?)
        })),
        "get_workspace" => Some(IpcCommand::GetWorkspace),
        "set_workspace" => Some(IpcCommand::SetWorkspace {
            col: workspace("col")?,
            row: workspace("row")?,
        }),
        "move_to_workspace" => Some(IpcCommand::MoveToWorkspace {
            id: id()?,
            col: workspace("col")?,
            row: workspace("row")?,
        }),
        "raise_shell" => Some(IpcCommand::RaiseShell(fields.get("raised")?.parse().ok()?)),
        "shell_action" => Some(IpcCommand::TriggerShellAction(
            identifier(fields.get("action")?)?.to_string(),
        )),
        "initiate_spread" => Some(IpcCommand::InitiateSpread {
            all_workspaces: if fields.is_empty() {
                false
            } else {
                fields.get("all_workspaces")?.parse().ok()?
            },
        }),
        "scale_window_group" => Some(IpcCommand::ScaleWindowGroup(parse_id_list(
            fields.get("ids")?,
        )?)),
        "terminate_spread" => Some(IpcCommand::TerminateSpread),
        "initiate_expo" => Some(IpcCommand::InitiateExpo),
        "terminate_expo" => Some(IpcCommand::TerminateExpo),
        _ => None,
    }
}

pub fn format_window_json(window: &Window, loc: Point<i32, Logical>, size: Size<i32, Logical>) -> String {
    let id = window_ext::window_id(window);
    let kind = window_ext::window_kind(window);
    let title = json_escape(&window_ext::window_title(window));
    let app_id = json_escape(&window_ext::window_app_id(window));
    let active = window_ext::window_is_activated(window);
    let maximized = window_ext::window_is_maximized(window);
    let fullscreen = window_ext::window_is_fullscreen(window);
    let minimized = window_ext::window_is_minimized(window);
    let decorated = window_ext::window_is_decorated(window);
    let (ws_col, ws_row) = window_ext::window_workspace(window);
    let (am_svc, am_path) = window_ext::window_appmenu(window);
    let am_svc_json = json_escape(&am_svc);
    let am_path_json = json_escape(&am_path);
    let saved = window_ext::window_saved_geometry(window).unwrap_or_else(|| Rectangle::new(loc, size));
    format!(
        "{{\"id\":{id},\"kind\":\"{kind}\",\"app_id\":{app_id},\"title\":{title},\
        \"x\":{},\"y\":{},\"w\":{},\"h\":{},\
        \"saved_x\":{},\"saved_y\":{},\"saved_w\":{},\"saved_h\":{},\
        \"active\":{active},\"maximized\":{maximized},\"fullscreen\":{fullscreen},\
        \"minimized\":{minimized},\"decorated\":{decorated},\
        \"workspace_col\":{ws_col},\"workspace_row\":{ws_row},\
        \"appmenu_service\":{am_svc_json},\"appmenu_path\":{am_path_json}}}",
        loc.x, loc.y, size.w, size.h, saved.loc.x, saved.loc.y, saved.size.w, saved.size.h
    )
}

impl Unity {
    pub fn has_ipc_subscribers(&self) -> bool {
        self.ipc
            .as_ref()
            .is_some_and(|ipc| ipc.clients.iter().any(|c| c.subscribed))
    }

    pub fn emit_backdrop_updated(&mut self, w: i32, h: i32, gen: u32) {
        let payload = format!("{{\"event\":\"backdrop_updated\",\"w\":{w},\"h\":{h},\"gen\":{gen}}}\n");
        self.broadcast(&payload);
    }

    pub fn emit_shell_action(&mut self, action: &str) {
        self.dispatch_native_shell_action(action);
        let payload = format!(
            "{{\"event\":\"shell_action\",\"action\":{}}}\n",
            json_escape(action)
        );
        self.broadcast(&payload);
    }

    pub fn emit_spread_changed(&mut self, active: bool, for_group: bool) {
        let payload = format!(
            "{{\"event\":\"spread_changed\",\"active\":{active},\"for_group\":{for_group}}}\n"
        );
        self.broadcast(&payload);
    }

    pub fn emit_expo_changed(&mut self, active: bool) {
        let payload = format!("{{\"event\":\"expo_changed\",\"active\":{active}}}\n");
        self.broadcast(&payload);
    }

    pub fn emit_ipc_event(&mut self, event: &str, window: Option<&Window>) {
        let payload = if let Some(w) = window {
            if Self::is_shell_window(w) || window_ext::window_is_override_redirect(w) {
                return;
            }
            self.backdrop_dirty = true;
            let loc = self.window_location(w);
            let size = w.geometry().size;
            format!(
                "{{\"event\":\"{event}\",\"window\":{}}}\n",
                format_window_json(w, loc, size)
            )
        } else {
            let wa = self.work_area();
            let screen = self.output_geometry();
            format!(
                "{{\"event\":\"{event}\",\"workarea\":{{\"x\":{},\"y\":{},\"w\":{},\"h\":{}}},\"show_desktop\":{},\"col\":{},\"row\":{},\"screen_w\":{},\"screen_h\":{}}}\n",
                wa.loc.x, wa.loc.y, wa.size.w, wa.size.h, self.show_desktop, self.workspace.0, self.workspace.1, screen.size.w, screen.size.h
            )
        };
        self.broadcast(&payload);
    }

    fn broadcast(&mut self, payload: &str) {
        if let Some(ipc) = self.ipc.as_mut() {
            for client in ipc.clients.iter_mut().filter(|c| c.subscribed) {
                client.enqueue(payload);
            }
        }
    }

    pub fn poll_ipc(&mut self) {
        if self.session_locked && self.overview.is_some() {
            self.exit_overview(false);
        }
        let Some(ipc) = self.ipc.as_ref() else { return };
        // Keep subscribers attached during command execution. Commands such as
        // maximize and activate synchronously emit events back into this server.
        for i in 0..ipc.clients.len() {
            let client = &mut self.ipc.as_mut().unwrap().clients[i];
            client.flush();
            if client.closed {
                continue;
            }
            let mut buf = [0u8; 4096];
            let mut eof = false;
            match client.stream.read(&mut buf) {
                Ok(0) => eof = true,
                Ok(n) => client.read_buf.extend_from_slice(&buf[..n]),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
                Err(_) => {
                    client.closed = true;
                    continue;
                }
            }
            if client.read_buf.len() > MAX_COMMAND + buf.len() {
                client.closed = true;
                continue;
            }
            for _ in 0..64 {
                let client = &mut self.ipc.as_mut().unwrap().clients[i];
                let Some(end) = client.read_buf.iter().position(|&b| b == b'\n') else {
                    client.closed |=
                        client.read_buf.len() > MAX_COMMAND || (eof && client.pending.is_empty());
                    break;
                };
                if client.closed || end > MAX_COMMAND {
                    client.closed = true;
                    break;
                }
                let cmd = std::str::from_utf8(&client.read_buf[..end])
                    .ok()
                    .and_then(parse_command);
                client.read_buf.drain(..=end);
                if cmd == Some(IpcCommand::Subscribe) {
                    client.subscribed = true;
                }
                let response = match cmd {
                    Some(cmd) => self.execute_ipc_command(cmd),
                    None => "{\"ok\":false,\"error\":\"invalid_command\"}\n".to_string(),
                };
                self.ipc.as_mut().unwrap().clients[i].enqueue(&response);
            }
        }
        self.ipc.as_mut().unwrap().clients.retain_mut(|c| {
            c.flush();
            !c.closed
        });
    }

    fn execute_ipc_command(&mut self, cmd: IpcCommand) -> String {
        if self.session_locked
            && !matches!(
                cmd,
                IpcCommand::Ping
                    | IpcCommand::Subscribe
                    | IpcCommand::ListWindows
                    | IpcCommand::GetWorkspace
                    | IpcCommand::GetWorkArea
            )
        {
            return "{\"ok\":false,\"error\":\"session_locked\"}\n".into();
        }
        match cmd {
            IpcCommand::Ping => "{\"ok\":true,\"pong\":true}\n".to_string(),
            IpcCommand::ReloadWallpaper => {
                use smithay::backend::{allocator::Fourcc, renderer::element::memory::MemoryRenderBuffer};
                let path = self.backdrop_path.with_extension("rgba.wallpaper");
                let size = self.output_geometry().size;
                let length = (size.w as usize)
                    .saturating_mul(size.h as usize)
                    .saturating_mul(4);
                let Ok(file) = fs::File::open(&path) else {
                    return "{\"ok\":false}\n".into();
                };
                let _ = fs::remove_file(&path);
                let mut bytes = Vec::new();
                if length > 256 * 1024 * 1024
                    || file.take(length as u64 + 1).read_to_end(&mut bytes).is_err()
                    || bytes.len() != length
                {
                    return "{\"ok\":false}\n".into();
                }
                self.wallpaper = Some(MemoryRenderBuffer::from_slice(
                    &bytes,
                    Fourcc::Argb8888,
                    (size.w, size.h),
                    1,
                    smithay::utils::Transform::Normal,
                    None,
                ));
                self.backdrop_dirty = true;
                self.dirty = true;
                "{\"ok\":true}\n".into()
            }
            IpcCommand::ReloadButtons => {
                let path = self.backdrop_path.with_extension("rgba.buttons");
                let mut bytes = vec![0; crate::decorations::ATLAS_BYTES];
                if fs::File::open(path)
                    .and_then(|mut file| file.read_exact(&mut bytes))
                    .is_err()
                {
                    return "{\"ok\":false}\n".into();
                }
                self.button_atlas = bytes;
                for window in self.all_windows() {
                    window_ext::WindowMeta::get_or_init(window)
                        .inner
                        .lock()
                        .unwrap()
                        .deco_cache = None;
                }
                self.dirty = true;
                "{\"ok\":true}\n".into()
            }
            IpcCommand::StartMove(id) => {
                if let (Some(window), Some(pointer)) = (self.find_window_by_id(id), self.seat.get_pointer()) {
                    if let Some(mut start_data) = pointer.grab_start_data() {
                        if !self.session_locked
                            && start_data.button == 0x110
                            && start_data
                                .focus
                                .as_ref()
                                .and_then(|(s, _)| self.find_window_by_surface(s))
                                .is_some_and(|w| Self::is_shell_window(&w))
                        {
                            start_data.location = pointer.current_location();
                            let initial_window_location = self.window_location(&window);
                            let grab = crate::grabs::MoveSurfaceGrab {
                                start_data,
                                window,
                                initial_window_location,
                            };
                            pointer.set_grab(
                                self,
                                grab,
                                SERIAL_COUNTER.next_serial(),
                                smithay::input::pointer::Focus::Clear,
                            );
                            return "{\"ok\":true}\n".into();
                        }
                    }
                }
                "{\"ok\":false,\"error\":\"no_panel_grab\"}\n".into()
            }
            IpcCommand::ListWindows => {
                let mut items = Vec::new();
                for w in self.space.elements() {
                    if window_ext::window_is_override_redirect(w) || Self::is_shell_window(w) {
                        continue;
                    }
                    let loc = self.window_location(w);
                    items.push(format_window_json(w, loc, w.geometry().size));
                }
                for (w, loc) in &self.minimized_windows {
                    items.push(format_window_json(w, *loc, w.geometry().size));
                }
                for (w, loc) in &self.hidden_workspace_windows {
                    items.push(format_window_json(w, *loc, w.geometry().size));
                }
                format!("{{\"ok\":true,\"windows\":[{}]}}\n", items.join(","))
            }
            IpcCommand::GetWorkArea => {
                let wa = self.work_area();
                let out = self.output_geometry();
                format!(
                    "{{\"ok\":true,\"workarea\":{{\"x\":{},\"y\":{},\"w\":{},\"h\":{}}},\"screen\":{{\"x\":{},\"y\":{},\"w\":{},\"h\":{}}}}}\n",
                    wa.loc.x, wa.loc.y, wa.size.w, wa.size.h,
                    out.loc.x, out.loc.y, out.size.w, out.size.h
                )
            }
            IpcCommand::SetWorkArea { x, y, w, h } => {
                if w > 0 && h > 0 {
                    self.work_area_override = Some(Rectangle::new((x, y).into(), (w, h).into()));
                } else {
                    self.work_area_override = None;
                }
                self.reflow_windows();
                self.emit_ipc_event("workarea_changed", None);
                "{\"ok\":true}\n".to_string()
            }
            IpcCommand::Subscribe => "{\"ok\":true,\"subscribed\":true}\n".to_string(),
            IpcCommand::Activate(id) => {
                let workspace = self
                    .hidden_workspace_windows
                    .iter()
                    .find(|(w, _)| window_ext::window_id(w) == id)
                    .map(|(w, _)| window_ext::window_workspace(w));
                if let Some((col, row)) = workspace {
                    self.switch_workspace(col, row);
                }
                if self.unminimize_window(id) {
                    "{\"ok\":true}\n".to_string()
                } else if let Some(w) = self.find_window_by_id(id) {
                    let serial = SERIAL_COUNTER.next_serial();
                    self.focus_window(Some(w), serial);
                    "{\"ok\":true}\n".to_string()
                } else {
                    "{\"ok\":false,\"error\":\"not_found\"}\n".to_string()
                }
            }
            IpcCommand::Close(id) => {
                let win = self
                    .all_windows()
                    .find(|w| window_ext::window_id(w) == id && !Self::is_shell_window(w))
                    .cloned();
                if let Some(w) = win {
                    self.close_window(&w);
                    "{\"ok\":true}\n".to_string()
                } else {
                    "{\"ok\":false,\"error\":\"not_found\"}\n".to_string()
                }
            }
            IpcCommand::Maximize(id) => {
                if let Some(w) = self.find_window_by_id(id) {
                    self.maximize_window(&w);
                    "{\"ok\":true}\n".to_string()
                } else {
                    "{\"ok\":false,\"error\":\"not_found\"}\n".to_string()
                }
            }
            IpcCommand::Unmaximize(id) => {
                if let Some(w) = self.find_window_by_id(id) {
                    self.unmaximize_window(&w);
                    "{\"ok\":true}\n".to_string()
                } else {
                    "{\"ok\":false,\"error\":\"not_found\"}\n".to_string()
                }
            }
            IpcCommand::Minimize(id) => {
                if let Some(w) = self.find_window_by_id(id) {
                    self.minimize_window(&w);
                    "{\"ok\":true}\n".to_string()
                } else {
                    "{\"ok\":false,\"error\":\"not_found\"}\n".to_string()
                }
            }
            IpcCommand::Unminimize(id) => {
                if self.unminimize_window(id) {
                    "{\"ok\":true}\n".to_string()
                } else {
                    "{\"ok\":false,\"error\":\"not_found\"}\n".to_string()
                }
            }
            IpcCommand::Fullscreen(id) => {
                if let Some(w) = self.find_window_by_id(id) {
                    self.fullscreen_window(&w);
                    "{\"ok\":true}\n".to_string()
                } else {
                    "{\"ok\":false,\"error\":\"not_found\"}\n".to_string()
                }
            }
            IpcCommand::Unfullscreen(id) => {
                if let Some(w) = self.find_window_by_id(id) {
                    self.unfullscreen_window(&w);
                    "{\"ok\":true}\n".to_string()
                } else {
                    "{\"ok\":false,\"error\":\"not_found\"}\n".to_string()
                }
            }
            IpcCommand::Raise(id) => {
                if let Some(w) = self.find_window_by_id(id) {
                    self.space.raise_element(&w, false);
                    if let Some(xwm) = self.xwm.as_mut() {
                        if let Some(x11) = w.x11_surface() {
                            let _ = xwm.raise_window(x11);
                        }
                    }
                    self.dirty = true;
                    "{\"ok\":true}\n".to_string()
                } else {
                    "{\"ok\":false,\"error\":\"not_found\"}\n".to_string()
                }
            }
            IpcCommand::Lower(id) => {
                if let Some(w) = self.find_window_by_id(id) {
                    let loc = self.space.element_location(&w).unwrap_or_default();
                    let others: Vec<_> = self
                        .space
                        .elements()
                        .filter(|e| window_ext::window_id(e) != id && !Self::is_shell_window(e))
                        .cloned()
                        .collect();
                    self.space.map_element(w, loc, false);
                    for other in others {
                        self.space.raise_element(&other, false);
                    }
                    self.dirty = true;
                    "{\"ok\":true}\n".to_string()
                } else {
                    "{\"ok\":false,\"error\":\"not_found\"}\n".to_string()
                }
            }
            IpcCommand::MoveResize { id, x, y, w, h } => {
                if let Some(win) = self.find_window_by_id(id) {
                    window_ext::window_set_saved_geometry(&win, None);
                    self.move_resize_window(&win, Rectangle::new((x, y).into(), (w, h).into()));
                    "{\"ok\":true}\n".to_string()
                } else {
                    "{\"ok\":false,\"error\":\"not_found\"}\n".to_string()
                }
            }
            IpcCommand::ShowDesktop(enabled) => {
                match enabled {
                    Some(true) if !self.show_desktop => self.toggle_show_desktop(),
                    Some(false) if self.show_desktop => self.toggle_show_desktop(),
                    None => self.toggle_show_desktop(),
                    _ => {}
                }
                format!("{{\"ok\":true,\"show_desktop\":{}}}\n", self.show_desktop)
            }
            IpcCommand::GetWorkspace => {
                format!(
                    "{{\"ok\":true,\"col\":{},\"row\":{},\"cols\":{},\"rows\":{}}}\n",
                    self.workspace.0,
                    self.workspace.1,
                    crate::state::WORKSPACE_COLS,
                    crate::state::WORKSPACE_ROWS
                )
            }
            IpcCommand::SetWorkspace { col, row } => {
                self.switch_workspace(col, row);
                format!(
                    "{{\"ok\":true,\"col\":{},\"row\":{}}}\n",
                    self.workspace.0, self.workspace.1
                )
            }
            IpcCommand::MoveToWorkspace { id, col, row } => {
                if let Some(win) = self.find_window_by_id(id) {
                    self.move_window_to_workspace(&win, col, row, false);
                    "{\"ok\":true}\n".to_string()
                } else {
                    "{\"ok\":false,\"error\":\"not_found\"}\n".to_string()
                }
            }
            IpcCommand::RaiseShell(raised) => {
                self.set_shell_raised(raised);
                format!("{{\"ok\":true,\"raised\":{}}}\n", self.shell_raised)
            }
            IpcCommand::TriggerShellAction(action) => {
                self.emit_shell_action(&action);
                "{\"ok\":true}\n".to_string()
            }
            IpcCommand::InitiateSpread { all_workspaces } => {
                let active = self.enter_spread(all_workspaces, None);
                format!("{{\"ok\":true,\"active\":{active}}}\n")
            }
            IpcCommand::ScaleWindowGroup(ids) => {
                let active = self.enter_spread(true, Some(ids));
                format!("{{\"ok\":true,\"active\":{active}}}\n")
            }
            IpcCommand::TerminateSpread => {
                if matches!(
                    self.overview,
                    Some(crate::overview::OverviewState {
                        kind: crate::overview::OverviewKind::Spread { .. },
                        ..
                    })
                ) {
                    self.exit_overview(true);
                }
                "{\"ok\":true}\n".to_string()
            }
            IpcCommand::InitiateExpo => {
                self.enter_expo();
                let active = self.overview.is_some();
                format!("{{\"ok\":true,\"active\":{active}}}\n")
            }
            IpcCommand::TerminateExpo => {
                if matches!(
                    self.overview,
                    Some(crate::overview::OverviewState {
                        kind: crate::overview::OverviewKind::Expo,
                        ..
                    })
                ) {
                    self.exit_overview(true);
                }
                "{\"ok\":true}\n".to_string()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ipc_commands() {
        assert_eq!(parse_command(r#"{"op":"ping"}"#), Some(IpcCommand::Ping));
        assert_eq!(
            parse_command(r#"{"op":"list_windows"}"#),
            Some(IpcCommand::ListWindows)
        );
        assert_eq!(
            parse_command(r#"{"op":"maximize","id":42}"#),
            Some(IpcCommand::Maximize(42))
        );
        assert_eq!(
            parse_command(r#"{"op":"move_resize","id":7,"x":48,"y":30,"w":800,"h":600}"#),
            Some(IpcCommand::MoveResize {
                id: 7,
                x: 48,
                y: 30,
                w: 800,
                h: 600,
            })
        );
        assert_eq!(
            parse_command(r#"{"op":"set_workarea","x":48,"y":30,"w":1872,"h":1050}"#),
            Some(IpcCommand::SetWorkArea {
                x: 48,
                y: 30,
                w: 1872,
                h: 1050,
            })
        );
        assert_eq!(
            parse_command(r#"{"op":"show_desktop","enabled":true}"#),
            Some(IpcCommand::ShowDesktop(Some(true)))
        );
        assert_eq!(
            parse_command(r#"{"op":"set_workspace","col":1,"row":0}"#),
            Some(IpcCommand::SetWorkspace { col: 1, row: 0 })
        );
        assert_eq!(
            parse_command(r#"{"op":"move_to_workspace","id":9,"col":1,"row":1}"#),
            Some(IpcCommand::MoveToWorkspace {
                id: 9,
                col: 1,
                row: 1
            })
        );
        assert_eq!(
            parse_command(r#"{"op":"raise_shell","raised":true}"#),
            Some(IpcCommand::RaiseShell(true))
        );
        assert_eq!(
            parse_command(r#"{"op":"shell_action","action":"dash"}"#),
            Some(IpcCommand::TriggerShellAction("dash".into()))
        );
        assert_eq!(
            parse_command(r#"{"op":"initiate_spread","all_workspaces":false}"#),
            Some(IpcCommand::InitiateSpread {
                all_workspaces: false
            })
        );
        assert_eq!(
            parse_command(r#"{"op":"initiate_spread","all_workspaces":true}"#),
            Some(IpcCommand::InitiateSpread {
                all_workspaces: true
            })
        );
        assert_eq!(
            parse_command(r#"{"op":"initiate_spread"}"#),
            Some(IpcCommand::InitiateSpread {
                all_workspaces: false
            })
        );
        assert_eq!(
            parse_command(r#"{"op":"scale_window_group","ids":[10,20,30]}"#),
            Some(IpcCommand::ScaleWindowGroup(vec![10, 20, 30]))
        );
        assert_eq!(
            parse_command(r#"{"op":"scale_window_group","ids":[]}"#),
            Some(IpcCommand::ScaleWindowGroup(vec![]))
        );
        assert_eq!(
            parse_command(r#"{"op":"terminate_spread"}"#),
            Some(IpcCommand::TerminateSpread)
        );
        assert_eq!(
            parse_command(r#"{"op":"initiate_expo"}"#),
            Some(IpcCommand::InitiateExpo)
        );
        assert_eq!(
            parse_command(r#"{"op":"terminate_expo"}"#),
            Some(IpcCommand::TerminateExpo)
        );
        assert_eq!(parse_command(r#"{"op":"unknown"}"#), None);
    }

    #[test]
    fn rejects_invalid_or_ambiguous_commands() {
        for line in [
            r#"{"op":"close","id":-1}"#,
            r#"{"op":"close","id":1.5}"#,
            r#"{"op":"ping","op":"show_desktop"}"#,
            r#"{"op":"ping"}junk"#,
            r#"{"op":"set_workspace","col":256,"row":0}"#,
            r#"{"op":"show_desktop","enabled":falsehood}"#,
            r#"{"op":"move_resize","id":1,"x":2147483647,"y":0,"w":1,"h":1}"#,
            r#"{"op":"move_resize","id":1,"x":0,"y":0,"w":-1,"h":1}"#,
            r#"{"op":"scale_window_group","ids":[0]}"#,
            r#"{"op":"scale_window_group","ids":[-1]}"#,
            r#"{"op":"scale_window_group","ids":[[1]]}"#,
            r#"{"op":"scale_window_group","ids":[1,2"}"#,
            r#"{"op":"initiate_spread","all_workspaces":"yes"}"#,
            r#"{"op":"initiate_expo","extra":1}"#,
        ] {
            assert_eq!(parse_command(line), None, "{line}");
        }
    }

    #[test]
    fn preserves_frames_across_nonblocking_short_writes() {
        let (stream, mut reader) = UnixStream::pair().unwrap();
        stream.set_nonblocking(true).unwrap();
        reader.set_nonblocking(true).unwrap();
        let mut client = ClientConn {
            stream,
            read_buf: Vec::new(),
            subscribed: true,
            pending: VecDeque::new(),
            closed: false,
        };
        let body = "x".repeat(1024 * 1024) + "\n";
        client.enqueue(&body);
        client.flush();
        client.enqueue("next\n");
        let mut data = Vec::new();
        for _ in 0..1024 {
            let _ = reader.read_to_end(&mut data);
            if client.pending.is_empty() {
                break;
            }
            client.flush();
        }
        assert_eq!(data.len(), body.len() + 5);
        assert!(data.starts_with(body.as_bytes()) && data.ends_with(b"next\n"));
    }

    #[test]
    fn escapes_json_strings_safely() {
        assert_eq!(
            json_escape("Unity \"7\"\nTürkçe\\Path"),
            "\"Unity \\\"7\\\"\\nTürkçe\\\\Path\""
        );
    }
}
