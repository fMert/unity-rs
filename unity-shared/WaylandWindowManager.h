// -*- Mode: C++; indent-tabs-mode: nil; tab-width: 2 -*-
/*
 * Copyright (C) 2026 Unity-RS Contributors
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License version 3 as
 * published by the Free Software Foundation.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <http://www.gnu.org/licenses/>.
 */

#ifndef UNITYSHARED_WAYLAND_WINDOW_MANAGER_H
#define UNITYSHARED_WAYLAND_WINDOW_MANAGER_H

#include "unity-shared/WindowManager.h"

#include <glib.h>
#include <string>
#include <unordered_map>
#include <vector>

namespace unity
{

// WindowManager implementation backed by unity-wayland's Unix-socket NDJSON IPC
// ($UNITY_WAYLAND_IPC). Enables Unity 7 shell components to observe and control
// both native Wayland and rootless XWayland windows without X11/Compiz calls.
class WaylandWindowManager : public WindowManager
{
public:
  explicit WaylandWindowManager(std::string socket_path = "");
  ~WaylandWindowManager() override;

  bool IsConnected() const;
  bool Refresh();
  void SetWorkArea(nux::Geometry const& rect);
  void SetShellRaised(bool raised);
  void ReloadWallpaper() { SendRequest("{\"op\":\"reload_wallpaper\"}"); }
  void ReloadButtons() { SendRequest("{\"op\":\"reload_buttons\"}"); }

  Window GetActiveWindow() const override;
  std::vector<Window> GetWindowsInStackingOrder() const override;

  int MonitorGeometryIn(nux::Geometry const& geo) const override;
  bool IsTopWindowFullscreenOnMonitorWithMouse() const override;

  bool IsWindowMaximized(Window window_id) const override;
  bool IsWindowVerticallyMaximized(Window window_id) const override;
  bool IsWindowHorizontallyMaximized(Window window_id) const override;
  bool IsWindowFullscreen(Window window_id) const override;
  bool IsWindowDecorated(Window window_id) const override;
  bool IsWindowOnCurrentDesktop(Window window_id) const override;
  bool IsWindowObscured(Window window_id) const override;
  bool IsWindowMapped(Window window_id) const override;
  bool IsWindowVisible(Window window_id) const override;
  bool IsWindowOnTop(Window window_id) const override;
  bool IsWindowShaded(Window window_id) const override;
  bool IsWindowClosable(Window window_id) const override;
  bool IsWindowMinimized(Window window_id) const override;
  bool IsWindowMinimizable(Window window_id) const override;
  bool IsWindowMaximizable(Window window_id) const override;
  bool HasWindowDecorations(Window window_id) const override;

  void ShowDesktop() override;
  bool InShowDesktop() const override;

  void ShowActionMenu(Time, Window, unsigned button, nux::Point const&) override {}
  void Maximize(Window window_id) override;
  void VerticallyMaximize(Window window_id) override;
  void HorizontallyMaximize(Window window_id) override;
  void Restore(Window window_id) override;
  void RestoreAt(Window window_id, int x, int y) override;
  void Minimize(Window window_id) override;
  void UnMinimize(Window window_id) override;
  void Shade(Window window_id) override;
  void UnShade(Window window_id) override;
  void Close(Window window_id) override;

  void Activate(Window window_id) override;
  void Raise(Window window_id) override;
  void Lower(Window window_id) override;
  void RestackBelow(Window window_id, Window sibling_id) override;

  void TerminateScale() override;
  bool IsScaleActive() const override;
  bool IsScaleActiveForGroup() const override;

  void InitiateExpo() override;
  void TerminateExpo() override;
  bool IsExpoActive() const override;

  bool IsWallActive() const override { return false; }
  bool IsAnyWindowMoving() const override { return false; }

  void FocusWindowGroup(std::vector<Window> const& windows,
                        FocusVisibility, int monitor = -1,
                        bool only_top_win = true) override;
  bool ScaleWindowGroup(std::vector<Window> const& windows,
                        int state, bool force) override;

  bool IsScreenGrabbed() const override { return false; }
  bool IsViewPortSwitchStarted() const override { return false; }

  void MoveResizeWindow(Window window_id, nux::Geometry geometry) override;
  void StartMove(Window window_id, int x, int y) override;
  void UnGrabMousePointer(Time, int button, int x, int y) override {}

  int GetWindowMonitor(Window window_id) const override;
  nux::Geometry GetWindowGeometry(Window window_id) const override;
  nux::Geometry GetWindowSavedGeometry(Window window_id) const override;
  nux::Size GetWindowDecorationSize(Window window_id, Edge) const override;
  nux::Geometry GetScreenGeometry() const override;
  nux::Geometry GetWorkAreaGeometry(Window window_id = 0) const override;

  uint64_t GetWindowActiveNumber(Window window_id) const override;
  void SetWindowIconGeometry(Window window, nux::Geometry const& geo) override;
  void CheckWindowIntersections(nux::Geometry const& region, bool& active, bool& any) override;

  int WorkspaceCount() const override;
  nux::Point GetCurrentViewport() const override;
  void SetCurrentViewport(nux::Point const& viewport) override;
  void SetViewportSize(int horizontal, int vertical) override;
  int GetViewportHSize() const override;
  int GetViewportVSize() const override;

  bool SaveInputFocus() override;
  bool RestoreInputFocus() override;

  std::string GetWindowName(Window window_id) const override;
  std::string GetWindowAppId(Window window_id) const;
  std::string GetWindowKind(Window window_id) const;
  bool GetWindowAppMenu(Window window_id, std::string& service, std::string& path) const;
  bool IsOnscreenKeyboard(Window window_id) const override { return false; }

  std::string GetStringProperty(Window, Atom) const override { return ""; }
  void SetCardinalProperty(Window, Atom, std::vector<long> const&) override {}
  std::vector<long> GetCardinalProperty(Window, Atom) const override { return {}; }

  Cursor GetCachedCursor(unsigned int) const override { return 0; }

  sigc::signal<void, Window, std::string const&> window_title_changed;
  sigc::signal<void, Window, std::string const&> window_app_id_changed;
  sigc::signal<void, Window, std::string const&, std::string const&> window_appmenu_changed;
  sigc::signal<void, int, int, uint32_t> backdrop_updated;
  sigc::signal<void, int, int> output_resized;
  sigc::signal<void, std::string const&> shell_action_requested;

protected:
  void AddProperties(debug::IntrospectionData& introspection) override;

private:
  struct WindowInfo
  {
    Window id = 0;
    std::string kind;
    std::string app_id;
    std::string title;
    std::string appmenu_service;
    std::string appmenu_path;
    nux::Geometry geo;
    nux::Geometry saved_geo;
    bool active = false;
    bool maximized = false;
    bool fullscreen = false;
    bool minimized = false;
    bool decorated = false;
    int workspace_col = 0;
    int workspace_row = 0;
    uint64_t active_number = 0;
  };

  int ConnectSocket() const;
  std::string SendRequest(std::string const& json_line) const;
  void StartEventSubscription();
  void StopEventSubscription();
  void HandleEventLine(std::string const& line);
  bool ApplyWindowUpdate(std::string const& obj, WindowInfo& out, bool& existed, WindowInfo& prev);
  static gboolean OnEventReadable(GIOChannel* source, GIOCondition condition, gpointer user_data);

  std::string socket_path_;
  int event_fd_ = -1;
  GIOChannel* event_channel_ = nullptr;
  guint event_watch_id_ = 0;
  std::string event_read_buf_;

  std::unordered_map<Window, WindowInfo> windows_;
  std::vector<Window> stacking_order_;
  Window active_window_ = 0;
  Window saved_focus_window_ = 0;
  uint64_t active_counter_ = 0;
  bool in_show_desktop_ = false;
  bool scale_active_ = false;
  bool scale_for_group_ = false;
  bool expo_active_ = false;
  nux::Geometry screen_geo_{0, 0, 1280, 800};
  nux::Geometry workarea_geo_{0, 0, 1280, 800};
  nux::Point current_viewport_{0, 0};
  int viewport_h_size_ = 2;
  int viewport_v_size_ = 2;
};

} // namespace unity

#endif // UNITYSHARED_WAYLAND_WINDOW_MANAGER_H
