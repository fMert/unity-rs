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
    fs,
    io::{ErrorKind, Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
};

struct ClientConn {
    stream: UnixStream,
    read_buf: Vec<u8>,
    subscribed: bool,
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
    pub fn bind(event_loop: &mut EventLoop<'static, Unity>) -> Result<Self> {
        let dir = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        let socket_path = dir.join(format!("unity-wayland-wm-{}.sock", std::process::id()));
        if socket_path.exists() {
            let _ = fs::remove_file(&socket_path);
        }
        let listener = UnixListener::bind(&socket_path)?;
        listener.set_nonblocking(true)?;
        event_loop.handle().insert_source(
            Generic::new(listener, Interest::READ, Mode::Level),
            |_, listener, state| {
                loop {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let _ = stream.set_nonblocking(true);
                            if let Some(ipc) = state.ipc.as_mut() {
                                ipc.clients.push(ClientConn {
                                    stream,
                                    read_buf: Vec::new(),
                                    subscribed: false,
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

fn find_json_str<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\"");
    let pos = line.find(&needle)?;
    let rest = line[pos + needle.len()..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(&rest[..end])
}

fn find_json_i64(line: &str, key: &str) -> Option<i64> {
    let needle = format!("\"{key}\"");
    let pos = line.find(&needle)?;
    let rest = line[pos + needle.len()..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let len = rest
        .bytes()
        .take_while(|b| b.is_ascii_digit() || *b == b'-')
        .count();
    if len == 0 {
        return None;
    }
    rest[..len].parse().ok()
}

fn find_json_bool(line: &str, key: &str) -> Option<bool> {
    let needle = format!("\"{key}\"");
    let pos = line.find(&needle)?;
    let rest = line[pos + needle.len()..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    if rest.starts_with("true") {
        Some(true)
    } else if rest.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

pub fn parse_command(line: &str) -> Option<IpcCommand> {
    let op = find_json_str(line, "op")?;
    match op {
        "ping" => Some(IpcCommand::Ping),
        "list_windows" => Some(IpcCommand::ListWindows),
        "get_workarea" => Some(IpcCommand::GetWorkArea),
        "set_workarea" => Some(IpcCommand::SetWorkArea {
            x: find_json_i64(line, "x")? as i32,
            y: find_json_i64(line, "y")? as i32,
            w: find_json_i64(line, "w")? as i32,
            h: find_json_i64(line, "h")? as i32,
        }),
        "subscribe" => Some(IpcCommand::Subscribe),
        "activate" => Some(IpcCommand::Activate(find_json_i64(line, "id")? as u64)),
        "close" => Some(IpcCommand::Close(find_json_i64(line, "id")? as u64)),
        "maximize" => Some(IpcCommand::Maximize(find_json_i64(line, "id")? as u64)),
        "unmaximize" => Some(IpcCommand::Unmaximize(find_json_i64(line, "id")? as u64)),
        "minimize" => Some(IpcCommand::Minimize(find_json_i64(line, "id")? as u64)),
        "unminimize" => Some(IpcCommand::Unminimize(find_json_i64(line, "id")? as u64)),
        "fullscreen" => Some(IpcCommand::Fullscreen(find_json_i64(line, "id")? as u64)),
        "unfullscreen" => Some(IpcCommand::Unfullscreen(find_json_i64(line, "id")? as u64)),
        "raise" => Some(IpcCommand::Raise(find_json_i64(line, "id")? as u64)),
        "lower" => Some(IpcCommand::Lower(find_json_i64(line, "id")? as u64)),
        "move_resize" => Some(IpcCommand::MoveResize {
            id: find_json_i64(line, "id")? as u64,
            x: find_json_i64(line, "x")? as i32,
            y: find_json_i64(line, "y")? as i32,
            w: find_json_i64(line, "w")? as i32,
            h: find_json_i64(line, "h")? as i32,
        }),
        "show_desktop" => Some(IpcCommand::ShowDesktop(find_json_bool(line, "enabled"))),
        "get_workspace" => Some(IpcCommand::GetWorkspace),
        "set_workspace" => Some(IpcCommand::SetWorkspace {
            col: find_json_i64(line, "col")? as u8,
            row: find_json_i64(line, "row")? as u8,
        }),
        "move_to_workspace" => Some(IpcCommand::MoveToWorkspace {
            id: find_json_i64(line, "id")? as u64,
            col: find_json_i64(line, "col")? as u8,
            row: find_json_i64(line, "row")? as u8,
        }),
        "raise_shell" => Some(IpcCommand::RaiseShell(find_json_bool(line, "raised")?)),
        "shell_action" => Some(IpcCommand::TriggerShellAction(
            find_json_str(line, "action")?.to_string(),
        )),
        _ => None,
    }
}

pub fn format_window_json(
    window: &Window,
    loc: Point<i32, Logical>,
    size: Size<i32, Logical>,
) -> String {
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
        let payload = format!(
            "{{\"event\":\"backdrop_updated\",\"w\":{w},\"h\":{h},\"gen\":{gen}}}\n"
        );
        let Some(ipc) = self.ipc.as_mut() else {
            return;
        };
        ipc.clients.retain_mut(|client| {
            if !client.subscribed {
                return true;
            }
            match client.stream.write_all(payload.as_bytes()) {
                Ok(()) => true,
                Err(e) if e.kind() == ErrorKind::WouldBlock => true,
                Err(_) => false,
            }
        });
    }

    pub fn emit_shell_action(&mut self, action: &str) {
        let payload = format!(
            "{{\"event\":\"shell_action\",\"action\":{}}}\n",
            json_escape(action)
        );
        let Some(ipc) = self.ipc.as_mut() else {
            return;
        };
        ipc.clients.retain_mut(|client| {
            if !client.subscribed {
                return true;
            }
            match client.stream.write_all(payload.as_bytes()) {
                Ok(()) => true,
                Err(e) if e.kind() == ErrorKind::WouldBlock => true,
                Err(_) => false,
            }
        });
    }

    pub fn emit_ipc_event(&mut self, event: &str, window: Option<&Window>) {
        let payload = if let Some(w) = window {
            let loc = self.space.element_location(w).unwrap_or_default();
            let size = w.geometry().size;
            format!(
                "{{\"event\":\"{event}\",\"window\":{}}}\n",
                format_window_json(w, loc, size)
            )
        } else {
            let wa = self.work_area();
            format!(
                "{{\"event\":\"{event}\",\"workarea\":{{\"x\":{},\"y\":{},\"w\":{},\"h\":{}}},\"show_desktop\":{},\"col\":{},\"row\":{}}}\n",
                wa.loc.x, wa.loc.y, wa.size.w, wa.size.h, self.show_desktop, self.workspace.0, self.workspace.1
            )
        };
        let Some(ipc) = self.ipc.as_mut() else {
            return;
        };
        ipc.clients.retain_mut(|client| {
            if !client.subscribed {
                return true;
            }
            match client.stream.write_all(payload.as_bytes()) {
                Ok(()) => true,
                Err(e) if e.kind() == ErrorKind::WouldBlock => true,
                Err(_) => false,
            }
        });
    }

    pub fn poll_ipc(&mut self) {
        let Some(mut ipc) = self.ipc.take() else {
            return;
        };
        let mut broadcast_payloads: Vec<String> = Vec::new();
        let mut i = 0;
        while i < ipc.clients.len() {
            let mut buf = [0u8; 4096];
            let mut closed = false;
            loop {
                match ipc.clients[i].stream.read(&mut buf) {
                    Ok(0) => {
                        closed = true;
                        break;
                    }
                    Ok(n) => ipc.clients[i].read_buf.extend_from_slice(&buf[..n]),
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => {
                        closed = true;
                        break;
                    }
                }
            }
            let mut responses = Vec::new();
            while let Some(pos) = ipc.clients[i].read_buf.iter().position(|&b| b == b'\n') {
                let raw: Vec<u8> = ipc.clients[i].read_buf.drain(..=pos).collect();
                let line = String::from_utf8_lossy(&raw);
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                match parse_command(line) {
                    Some(IpcCommand::Subscribe) => {
                        ipc.clients[i].subscribed = true;
                        responses.push("{\"ok\":true,\"subscribed\":true}\n".to_string());
                    }
                    Some(IpcCommand::TriggerShellAction(action)) => {
                        broadcast_payloads.push(format!(
                            "{{\"event\":\"shell_action\",\"action\":{}}}\n",
                            json_escape(&action)
                        ));
                        responses.push("{\"ok\":true}\n".to_string());
                    }
                    Some(cmd) => {
                        responses.push(self.execute_ipc_command(cmd));
                    }
                    None => {
                        responses.push("{\"ok\":false,\"error\":\"invalid_command\"}\n".to_string());
                    }
                }
            }
            for resp in responses {
                if let Err(e) = ipc.clients[i].stream.write_all(resp.as_bytes()) {
                    if e.kind() != ErrorKind::WouldBlock {
                        closed = true;
                        break;
                    }
                }
            }
            if closed {
                ipc.clients.swap_remove(i);
            } else {
                i += 1;
            }
        }
        for payload in broadcast_payloads {
            ipc.clients.retain_mut(|client| {
                if !client.subscribed {
                    return true;
                }
                match client.stream.write_all(payload.as_bytes()) {
                    Ok(()) => true,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => true,
                    Err(_) => false,
                }
            });
        }
        self.ipc = Some(ipc);
    }

    fn execute_ipc_command(&mut self, cmd: IpcCommand) -> String {
        match cmd {
            IpcCommand::Ping => "{\"ok\":true,\"pong\":true}\n".to_string(),
            IpcCommand::ListWindows => {
                let mut items = Vec::new();
                for w in self.space.elements() {
                    if window_ext::window_is_override_redirect(w) {
                        continue;
                    }
                    let loc = self.space.element_location(w).unwrap_or_default();
                    items.push(format_window_json(w, loc, w.geometry().size));
                }
                for w in &self.minimized_windows {
                    items.push(format_window_json(w, Point::default(), w.geometry().size));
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
                self.dirty = true;
                "{\"ok\":true}\n".to_string()
            }
            IpcCommand::Subscribe => "{\"ok\":true,\"subscribed\":true}\n".to_string(),
            IpcCommand::Activate(id) => {
                if self.minimized_windows.iter().any(|w| window_ext::window_id(w) == id) {
                    self.unminimize_window(id);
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
                if let Some(w) = self.find_window_by_id(id) {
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
                        .filter(|e| window_ext::window_id(e) != id)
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
            Some(IpcCommand::MoveToWorkspace { id: 9, col: 1, row: 1 })
        );
        assert_eq!(
            parse_command(r#"{"op":"raise_shell","raised":true}"#),
            Some(IpcCommand::RaiseShell(true))
        );
        assert_eq!(
            parse_command(r#"{"op":"shell_action","action":"dash"}"#),
            Some(IpcCommand::TriggerShellAction("dash".into()))
        );
        assert_eq!(parse_command(r#"{"op":"unknown"}"#), None);
    }

    #[test]
    fn escapes_json_strings_safely() {
        assert_eq!(
            json_escape("Unity \"7\"\nTürkçe\\Path"),
            "\"Unity \\\"7\\\"\\nTürkçe\\\\Path\""
        );
    }
}
