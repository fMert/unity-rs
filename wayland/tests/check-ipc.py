# SPDX-License-Identifier: GPL-3.0-or-later
"""Smoke test for the nested session, including immediate event delivery."""
import json
import os
import socket
import subprocess
import time


def connection():
    sock = socket.socket(socket.AF_UNIX)
    sock.settimeout(3)
    sock.connect(os.environ["UNITY_WAYLAND_IPC"])
    return sock


def request(op, **args):
    command = json.dumps(dict(op=op, **args)).encode() + b"\n"
    client.sendall(command)
    response = json.loads(replies.readline())
    assert response["ok"], response
    return response


def wait_for_window(present):
    deadline = time.monotonic() + 4
    while time.monotonic() < deadline:
        windows = request("list_windows")["windows"]
        if bool(windows) == present:
            return windows[0] if windows else None
        time.sleep(0.05)
    raise AssertionError(windows)


def capture(name):
    time.sleep(0.6)
    subprocess.run(["xwd", "-display", os.environ["TEST_X_DISPLAY"], "-root", "-silent",
                    "-out", f"/run/captures/native-{name}.xwd"], check=True)


# Keep focus and the D-Bus paths unchanged while the application edits its menu.
MENU_APP = """
import gi
gi.require_version("Gtk", "3.0")
from gi.repository import Gio, GLib, Gtk

app = Gtk.Application(application_id="org.example.UnityMenuTest")
def activate(app):
    menu, sub = Gio.Menu(), Gio.Menu()
    sub.append("Open", "app.open")
    menu.append_submenu("File", sub)
    app.set_menubar(menu)
    win = Gtk.ApplicationWindow(application=app, title="Menu test")
    win.show_all()
    def update(fd, condition):
        menu.append_submenu("New live menu", sub)
        return False
    GLib.io_add_watch(0, GLib.IO_IN, update)
app.connect("activate", activate)
app.run([])
"""


with connection() as client, connection() as subscriber:
    replies = client.makefile("rb")
    events = subscriber.makefile("rb")
    subscriber.sendall(b'{"op":"subscribe"}\n')
    assert json.loads(events.readline())["subscribed"]
    client.sendall(b'{"op":"ping"}\n{"op":"get_workarea"}\n{"op":"get_workspace"}\n')
    assert json.loads(replies.readline())["pong"]
    area = json.loads(replies.readline())["workarea"]
    assert area == {"x": 64, "y": 30, "w": 1216, "h": 770}, area
    assert json.loads(replies.readline())["cols"] == 2
    capture("desktop")
    request("shell_action", action="shortcuts")
    capture("shortcuts")
    request("shell_action", action="close_overlays")
    with subprocess.Popen(["python3", "-c", MENU_APP], env=dict(os.environ, GDK_BACKEND="wayland"),
                          stdin=subprocess.PIPE) as gtk:
        try:
            wait_for_window(True)
            capture("menu")
            gtk.stdin.write(b"update\n")
            gtk.stdin.flush()
            capture("updated")
        finally:
            gtk.terminate()
    wait_for_window(False)
    assert request("set_workspace", col=1, row=0)["col"] == 1
    while True:
        event = json.loads(events.readline())
        if event["event"] == "workspace_changed":
            assert event["col"] == 1
            break
    request("set_workspace", col=0, row=0)
    with subprocess.Popen(["xclock", "-geometry", "320x200"]) as app:
        try:
            window = wait_for_window(True)
            wid = window["id"]
            request("maximize", id=wid)
            request("minimize", id=wid)
            assert wait_for_window(True)["minimized"]
            request("unminimize", id=wid)
            restored = wait_for_window(True)
            assert restored["maximized"] and not restored["minimized"]
            assert (restored["x"], restored["y"]) == (area["x"], area["y"])
            request("show_desktop", enabled=True)
            assert wait_for_window(True)["minimized"]
            request("activate", id=wid)
            assert not wait_for_window(True)["minimized"]
            assert request("show_desktop")["show_desktop"]
            request("show_desktop", enabled=False)
            request("set_workspace", col=1, row=0)
            request("activate", id=wid)
            assert request("get_workspace")["col"] == 0
            request("minimize", id=wid)
            request("close", id=wid)
            wait_for_window(False)
        finally:
            if app.poll() is None:
                app.terminate()
