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

#ifndef UNITYSHARED_WAYLAND_APPLICATION_MANAGER_H
#define UNITYSHARED_WAYLAND_APPLICATION_MANAGER_H

#include <cstdint>
#include <memory>
#include <string>
#include <unordered_map>
#include <vector>

#include <UnityCore/ConnectionManager.h>
#include "unity-shared/ApplicationManager.h"
#include "unity-shared/WaylandWindowManager.h"

namespace unity
{
namespace wayland
{

class Application;
class Manager;

// Native Wayland / rootless XWayland window tracked via WaylandWindowManager IPC
// without BAMF or X11 dependencies.
class ApplicationWindow : public ::unity::ApplicationWindow
{
public:
  ApplicationWindow(Manager const& manager,
                    WindowManager& wm,
                    Window window_id,
                    std::string app_id,
                    std::string kind,
                    std::string title,
                    std::string icon,
                    int monitor,
                    bool visible,
                    bool active,
                    bool maximized);

  WindowType type() const override;
  Window window_id() const override;
  ApplicationPtr application() const override;
  bool Focus() const override;
  void Quit() const override;
  std::string property(std::string const& name) const override;

  std::string const& app_id() const { return app_id_; }
  std::string const& kind() const { return kind_; }

  void SetApplication(std::weak_ptr<Application> app);
  void SetTitle(std::string const& new_title);
  void SetIcon(std::string const& new_icon);
  void SetAppId(std::string const& new_app_id);
  void SetMonitor(int new_monitor);
  void SetVisible(bool new_visible);
  void SetActive(bool new_active);
  void SetUrgent(bool new_urgent);
  void SetMaximized(bool new_maximized);

private:
  Manager const& manager_;
  WindowManager& wm_;
  Window window_id_;
  std::weak_ptr<Application> app_;
  std::string app_id_;
  std::string kind_;
  std::string title_;
  std::string icon_;
  int monitor_;
  bool visible_;
  bool active_;
  bool urgent_;
  bool maximized_;
};

// Native Wayland / rootless XWayland application grouping windows by desktop
// entry / app_id (falling back to window id when app_id is empty).
class Application : public ::unity::Application
{
public:
  Application(Manager& manager,
              WindowManager& wm,
              std::string key,
              std::string app_id,
              std::string desktop_file_path,
              std::string display_title,
              std::string icon_name,
              std::vector<std::string> supported_mime_types,
              bool has_desktop_title);

  AppType type() const override;
  std::string repr() const override;

  WindowList const& GetWindows() const override;
  bool OwnsWindow(Window window_id) const override;

  std::vector<std::string> GetSupportedMimeTypes() const override;

  ApplicationWindowPtr GetFocusableWindow() const override;
  void Focus(bool show_on_visible, int monitor) const override;
  void Quit() const override;

  bool CreateLocalDesktopFile() const override;
  void LogEvent(ApplicationEventType, ApplicationSubjectPtr const&) const override;

  std::string desktop_id() const override;

  bool operator==(::unity::Application const& other) const override;
  bool operator!=(::unity::Application const& other) const override;

  std::string const& key() const { return key_; }
  bool has_desktop_title() const { return has_desktop_title_; }

  void AddWindow(std::shared_ptr<ApplicationWindow> const& win);
  void RemoveWindow(std::shared_ptr<ApplicationWindow> const& win);
  void UpdateDesktopMetadata(std::string const& desktop_file_path,
                             std::string const& display_title,
                             std::string const& icon_name,
                             std::vector<std::string> const& supported_mime_types,
                             bool has_desktop_title);
  void UpdateFallbackTitle(std::string const& candidate_title);
  void SetActive(bool new_active);
  void SetUrgent(bool new_urgent);
  void SetStarting(bool new_starting);
  void RefreshUrgent();

private:
  bool SetSeen(bool const& value);
  bool SetSticky(bool const& value);

  Manager& manager_;
  WindowManager& wm_;
  std::string key_;
  std::string app_id_;
  std::string desktop_file_;
  std::string title_;
  std::string icon_;
  glib::Object<_GdkPixbuf> icon_pixbuf_;
  std::vector<std::string> supported_mime_types_;
  WindowList windows_;
  bool has_desktop_title_;
  bool seen_;
  bool sticky_;
  bool visible_;
  bool active_;
  bool running_;
  bool urgent_;
  bool starting_;
};

// ApplicationManager implementation backed purely by WaylandWindowManager IPC
// and GLib/GIO desktop metadata (zero X11 or BAMF dependencies).
class Manager : public ::unity::ApplicationManager
{
public:
  Manager();
  explicit Manager(WaylandWindowManager& wm);
  ~Manager() override;

  ApplicationPtr GetUnityApplication() const override;
  ApplicationPtr GetActiveApplication() const override;
  ApplicationWindowPtr GetActiveWindow() const override;
  ApplicationPtr GetApplicationForDesktopFile(std::string const& desktop_file) const override;
  ApplicationList GetRunningApplications() const override;
  WindowList GetWindowsForMonitor(int monitor = -1) const override;
  ApplicationPtr GetApplicationForWindow(Window xid) const override;
  ApplicationWindowPtr GetWindowForId(Window xid) const override;
  ApplicationWindowPtr GetWindowForProperty(std::string const& name, std::string const& value) const override;
  void FocusWindowGroup(WindowList const& wins, bool show_on_visible, int monitor) const override;

  void OnApplicationUnstuck(std::string const& key);

private:
  struct ResolvedApp
  {
    std::string key;
    std::string app_id;
    std::string desktop_file;
    std::string title;
    std::string icon;
    std::vector<std::string> mime_types;
    bool has_desktop_title = false;
  };

  void Init();
  ResolvedApp ResolveForWindow(Window wid,
                               std::string const& app_id,
                               std::string const& window_title) const;
  std::shared_ptr<Application> EnsureApplication(ResolvedApp const& resolved) const;

  void OnWindowMapped(Window wid);
  void OnWindowUnmapped(Window wid);
  void OnWindowFocusChanged(Window wid);
  void OnWindowMaximized(Window wid);
  void OnWindowRestored(Window wid);
  void OnWindowMinimized(Window wid);
  void OnWindowUnminimized(Window wid);
  void OnWindowMoved(Window wid);
  void OnWindowTitleChanged(Window wid, std::string const& new_title);
  void OnWindowAppIdChanged(Window wid, std::string const& new_app_id);

  void UpdateActiveState(std::shared_ptr<ApplicationWindow> const& new_win,
                         std::shared_ptr<Application> const& new_app);

  WindowManager& wm_;
  WaylandWindowManager* wayland_wm_;
  connection::Manager connections_;

  mutable std::unordered_map<std::string, std::shared_ptr<Application>> apps_;
  std::unordered_map<Window, std::shared_ptr<ApplicationWindow>> windows_;
  std::unordered_map<Window, std::shared_ptr<Application>> window_to_app_;
  std::shared_ptr<ApplicationWindow> active_window_;
  std::shared_ptr<Application> active_application_;
  mutable std::shared_ptr<Application> unity_app_;
};

} // namespace wayland
} // namespace unity

#endif // UNITYSHARED_WAYLAND_APPLICATION_MANAGER_H
