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

#include "unity-shared/WaylandApplicationManager.h"

#include <algorithm>
#include <cctype>
#include <sstream>

#include <gio/gdesktopappinfo.h>
#include <NuxCore/Logger.h>
#include <UnityCore/DesktopUtilities.h>
#include <UnityCore/GLibWrapper.h>

namespace unity
{
namespace wayland
{
namespace
{
DECLARE_LOGGER(logger, "unity.appmanager.wayland");

bool EndsWith(std::string const& str, std::string const& suffix)
{
  return str.size() >= suffix.size() &&
         str.compare(str.size() - suffix.size(), suffix.size(), suffix) == 0;
}

std::string ToLowerAscii(std::string s)
{
  std::transform(s.begin(), s.end(), s.begin(), [](unsigned char c) {
    return static_cast<char>(std::tolower(c));
  });
  return s;
}

bool EqualsIgnoreCaseAscii(std::string const& a, std::string const& b)
{
  if (a.size() != b.size())
    return false;
  for (size_t i = 0; i < a.size(); ++i)
  {
    if (std::tolower(static_cast<unsigned char>(a[i])) !=
        std::tolower(static_cast<unsigned char>(b[i])))
    {
      return false;
    }
  }
  return true;
}

glib::Object<GDesktopAppInfo> TryLoadDesktopAppInfo(std::string const& candidate)
{
  if (candidate.empty())
    return glib::Object<GDesktopAppInfo>();

  if (candidate.find(G_DIR_SEPARATOR) != std::string::npos)
  {
    glib::Object<GDesktopAppInfo> info(
        g_desktop_app_info_new_from_filename(candidate.c_str()));
    if (info)
      return info;
  }

  std::string desktop_id = EndsWith(candidate, ".desktop")
      ? candidate
      : candidate + ".desktop";

  glib::Object<GDesktopAppInfo> info(g_desktop_app_info_new(desktop_id.c_str()));
  if (info)
    return info;

  std::string path = DesktopUtilities::GetDesktopPathById(desktop_id);
  if (!path.empty())
  {
    glib::Object<GDesktopAppInfo> by_path(
        g_desktop_app_info_new_from_filename(path.c_str()));
    if (by_path)
      return by_path;
  }

  return glib::Object<GDesktopAppInfo>();
}

glib::Object<GDesktopAppInfo> FindDesktopAppInfoByAppId(std::string const& app_id)
{
  if (app_id.empty())
    return glib::Object<GDesktopAppInfo>();

  if (auto info = TryLoadDesktopAppInfo(app_id))
    return info;

  std::string lower = ToLowerAscii(app_id);
  if (lower != app_id)
  {
    if (auto info = TryLoadDesktopAppInfo(lower))
      return info;
  }

  // Try stripping reverse-DNS prefix (e.g. "org.gnome.Nautilus" -> "nautilus").
  auto dot = app_id.rfind('.');
  if (dot != std::string::npos && dot + 1 < app_id.size())
  {
    std::string suffix = app_id.substr(dot + 1);
    if (suffix != "desktop")
    {
      if (auto info = TryLoadDesktopAppInfo(suffix))
        return info;
      std::string lower_suffix = ToLowerAscii(suffix);
      if (lower_suffix != suffix)
      {
        if (auto info = TryLoadDesktopAppInfo(lower_suffix))
          return info;
      }
    }
  }

  // Fallback: match StartupWMClass across installed desktop entries.
  GList* all = g_app_info_get_all();
  glib::Object<GDesktopAppInfo> matched;
  for (GList* l = all; l != nullptr; l = l->next)
  {
    if (!G_IS_DESKTOP_APP_INFO(l->data))
      continue;
    auto* desktop_info = G_DESKTOP_APP_INFO(l->data);
    const char* wm_class = g_desktop_app_info_get_startup_wm_class(desktop_info);
    if (wm_class && EqualsIgnoreCaseAscii(wm_class, app_id))
    {
      matched = glib::Object<GDesktopAppInfo>(desktop_info, glib::AddRef());
      break;
    }
  }
  g_list_free_full(all, g_object_unref);
  return matched;
}

void ExtractDesktopAppInfoFields(glib::Object<GDesktopAppInfo> const& info,
                                 std::string& desktop_file,
                                 std::string& title,
                                 std::string& icon,
                                 std::vector<std::string>& mime_types)
{
  if (!info)
    return;

  if (const char* filename = g_desktop_app_info_get_filename(info))
    desktop_file = filename;

  auto* app_info = G_APP_INFO(info.RawPtr());
  if (const char* display_name = g_app_info_get_display_name(app_info))
    title = display_name;
  else if (const char* name = g_app_info_get_name(app_info))
    title = name;

  glib::String raw_icon(g_desktop_app_info_get_string(info, "Icon"));
  if (raw_icon && !raw_icon.Str().empty())
  {
    icon = raw_icon.Str();
  }
  else if (GIcon* gicon = g_app_info_get_icon(app_info))
  {
    glib::String icon_str(g_icon_to_string(gicon));
    icon = icon_str.Str();
  }

  mime_types.clear();
  if (const char* const* types = g_app_info_get_supported_types(app_info))
  {
    for (int i = 0; types[i] != nullptr; ++i)
      mime_types.emplace_back(types[i]);
  }
}

std::string MakeDesktopKey(std::string const& desktop_file)
{
  std::string id = DesktopUtilities::GetDesktopID(desktop_file);
  if (!id.empty())
    return "desktop:" + id;
  return "desktop:" + desktop_file;
}

} // namespace

// ---------------------------------------------------------------------------
// ApplicationWindow
// ---------------------------------------------------------------------------

ApplicationWindow::ApplicationWindow(Manager const& manager,
                                     WindowManager& wm,
                                     Window window_id,
                                     std::string app_id,
                                     std::string kind,
                                     std::string title_str,
                                     std::string icon_str,
                                     int monitor_idx,
                                     bool is_visible,
                                     bool is_active,
                                     bool is_maximized)
  : manager_(manager)
  , wm_(wm)
  , window_id_(window_id)
  , app_id_(std::move(app_id))
  , kind_(std::move(kind))
  , title_(std::move(title_str))
  , icon_(std::move(icon_str))
  , monitor_(monitor_idx)
  , visible_(is_visible)
  , active_(is_active)
  , urgent_(false)
  , maximized_(is_maximized)
{
  monitor.SetGetterFunction([this] { return monitor_; });
  title.SetGetterFunction([this] { return title_; });
  icon.SetGetterFunction([this] { return icon_; });
  visible.SetGetterFunction([this] { return visible_; });
  active.SetGetterFunction([this] { return active_; });
  urgent.SetGetterFunction([this] { return urgent_; });
  maximized.SetGetterFunction([this] { return maximized_; });
}

WindowType ApplicationWindow::type() const
{
  return WindowType::NORMAL;
}

Window ApplicationWindow::window_id() const
{
  return window_id_;
}

ApplicationPtr ApplicationWindow::application() const
{
  if (auto locked = app_.lock())
    return locked;
  return manager_.GetApplicationForWindow(window_id_);
}

bool ApplicationWindow::Focus() const
{
  if (!window_id_)
    return false;

  wm_.UnMinimize(window_id_);
  wm_.Raise(window_id_);
  wm_.Activate(window_id_);
  return true;
}

void ApplicationWindow::Quit() const
{
  if (window_id_)
    wm_.Close(window_id_);
}

std::string ApplicationWindow::property(std::string const& name) const
{
  if (name == "app_id")
    return app_id_;
  if (name == "kind")
    return kind_;
  if (name == "title")
    return title_;
  if (name == "desktop_file")
  {
    if (auto app = application())
      return app->desktop_file();
  }
  return "";
}

void ApplicationWindow::SetApplication(std::weak_ptr<Application> app)
{
  app_ = std::move(app);
}

void ApplicationWindow::SetTitle(std::string const& new_title)
{
  if (title_ == new_title)
    return;
  title_ = new_title;
  title.changed.emit(title_);
}

void ApplicationWindow::SetIcon(std::string const& new_icon)
{
  if (icon_ == new_icon)
    return;
  icon_ = new_icon;
  icon.changed.emit(icon_);
}

void ApplicationWindow::SetAppId(std::string const& new_app_id)
{
  app_id_ = new_app_id;
}

void ApplicationWindow::SetMonitor(int new_monitor)
{
  if (monitor_ == new_monitor)
    return;
  monitor_ = new_monitor;
  monitor.changed.emit(monitor_);
}

void ApplicationWindow::SetVisible(bool new_visible)
{
  if (visible_ == new_visible)
    return;
  visible_ = new_visible;
  visible.changed.emit(visible_);
}

void ApplicationWindow::SetActive(bool new_active)
{
  if (active_ == new_active)
    return;
  active_ = new_active;
  active.changed.emit(active_);
}

void ApplicationWindow::SetUrgent(bool new_urgent)
{
  if (urgent_ == new_urgent)
    return;
  urgent_ = new_urgent;
  urgent.changed.emit(urgent_);
}

void ApplicationWindow::SetMaximized(bool new_maximized)
{
  if (maximized_ == new_maximized)
    return;
  maximized_ = new_maximized;
  maximized.changed.emit(maximized_);
}

// ---------------------------------------------------------------------------
// Application
// ---------------------------------------------------------------------------

Application::Application(Manager& manager,
                         WindowManager& wm,
                         std::string key,
                         std::string app_id,
                         std::string desktop_file_path,
                         std::string display_title,
                         std::string icon_name,
                         std::vector<std::string> supported_mime_types,
                         bool has_desktop_title)
  : manager_(manager)
  , wm_(wm)
  , key_(std::move(key))
  , app_id_(std::move(app_id))
  , desktop_file_(std::move(desktop_file_path))
  , title_(std::move(display_title))
  , icon_(std::move(icon_name))
  , supported_mime_types_(std::move(supported_mime_types))
  , has_desktop_title_(has_desktop_title)
  , seen_(false)
  , sticky_(false)
  , visible_(false)
  , active_(false)
  , running_(false)
  , urgent_(false)
  , starting_(false)
{
  desktop_file.SetGetterFunction([this] { return desktop_file_; });
  title.SetGetterFunction([this] { return title_; });
  icon.SetGetterFunction([this] { return icon_; });
  icon_pixbuf.SetGetterFunction([this] { return icon_pixbuf_; });

  seen.SetGetterFunction([this] { return seen_; });
  seen.SetSetterFunction([this](bool const& val) { return SetSeen(val); });
  sticky.SetGetterFunction([this] { return sticky_; });
  sticky.SetSetterFunction([this](bool const& val) { return SetSticky(val); });

  visible.SetGetterFunction([this] { return visible_; });
  active.SetGetterFunction([this] { return active_; });
  running.SetGetterFunction([this] { return running_; });
  urgent.SetGetterFunction([this] { return urgent_; });
  starting.SetGetterFunction([this] { return starting_; });
}

AppType Application::type() const
{
  return AppType::NORMAL;
}

std::string Application::repr() const
{
  std::ostringstream sout;
  sout << "<wayland::Application " << key_ << ">";
  return sout.str();
}

WindowList const& Application::GetWindows() const
{
  return windows_;
}

bool Application::OwnsWindow(Window window_id) const
{
  if (!window_id)
    return false;

  for (auto const& win : windows_)
  {
    if (win->window_id() == window_id)
      return true;
  }
  return false;
}

std::vector<std::string> Application::GetSupportedMimeTypes() const
{
  return supported_mime_types_;
}

ApplicationWindowPtr Application::GetFocusableWindow() const
{
  if (windows_.empty())
    return nullptr;

  ApplicationWindowPtr best;
  uint64_t best_num = 0;
  bool best_visible = false;

  for (auto const& win : windows_)
  {
    bool vis = win->visible();
    uint64_t num = wm_.GetWindowActiveNumber(win->window_id());
    if (!best || (vis && !best_visible) || (vis == best_visible && num >= best_num))
    {
      best = win;
      best_num = num;
      best_visible = vis;
    }
  }
  return best;
}

void Application::Focus(bool show_on_visible, int monitor) const
{
  manager_.FocusWindowGroup(GetWindows(), show_on_visible, monitor);
}

void Application::Quit() const
{
  WindowList snapshot = windows_;
  for (auto const& win : snapshot)
    win->Quit();
}

bool Application::CreateLocalDesktopFile() const
{
  return false;
}

void Application::LogEvent(ApplicationEventType, ApplicationSubjectPtr const&) const
{}

std::string Application::desktop_id() const
{
  return DesktopUtilities::GetDesktopID(desktop_file_);
}

bool Application::operator==(::unity::Application const& other) const
{
  if (auto const* other_wl = dynamic_cast<Application const*>(&other))
    return key_ == other_wl->key_;
  return ::unity::Application::operator==(other);
}

bool Application::operator!=(::unity::Application const& other) const
{
  return !(*this == other);
}

void Application::AddWindow(std::shared_ptr<ApplicationWindow> const& win)
{
  if (!win)
    return;

  if (std::find(windows_.begin(), windows_.end(), win) != windows_.end())
    return;

  windows_.push_back(win);

  if (!has_desktop_title_ && !win->title().empty())
    UpdateFallbackTitle(win->title());

  if (!running_)
  {
    running_ = true;
    running.changed.emit(true);
  }

  if (!visible_)
  {
    visible_ = true;
    visible.changed.emit(true);
  }

  if (starting_)
  {
    starting_ = false;
    starting.changed.emit(false);
  }

  window_opened.emit(win);

  if (win->active())
    SetActive(true);

  RefreshUrgent();
}

void Application::RemoveWindow(std::shared_ptr<ApplicationWindow> const& win)
{
  if (!win)
    return;

  auto it = std::find(windows_.begin(), windows_.end(), win);
  if (it == windows_.end())
    return;

  windows_.erase(it);
  window_closed.emit(win);

  if (windows_.empty())
  {
    SetActive(false);
    SetUrgent(false);

    if (visible_)
    {
      visible_ = false;
      visible.changed.emit(false);
    }
    if (running_)
    {
      running_ = false;
      running.changed.emit(false);
    }
  }
  else
  {
    bool any_active = false;
    for (auto const& w : windows_)
    {
      if (w->active())
      {
        any_active = true;
        break;
      }
    }
    SetActive(any_active);
    RefreshUrgent();

    if (!has_desktop_title_ && !windows_.front()->title().empty())
      UpdateFallbackTitle(windows_.front()->title());
  }
}

void Application::UpdateDesktopMetadata(std::string const& desktop_file_path,
                                        std::string const& display_title,
                                        std::string const& icon_name,
                                        std::vector<std::string> const& supported_mime_types,
                                        bool has_desktop_title)
{
  supported_mime_types_ = supported_mime_types;
  has_desktop_title_ = has_desktop_title;

  if (desktop_file_ != desktop_file_path)
  {
    desktop_file_ = desktop_file_path;
    desktop_file.changed.emit(desktop_file_);
  }

  if (!display_title.empty() && title_ != display_title)
  {
    title_ = display_title;
    title.changed.emit(title_);
  }

  if (icon_ != icon_name)
  {
    icon_ = icon_name;
    icon.changed.emit(icon_);
    for (auto const& w : windows_)
    {
      if (auto wl_win = std::dynamic_pointer_cast<ApplicationWindow>(w))
        wl_win->SetIcon(icon_);
    }
  }
}

void Application::UpdateFallbackTitle(std::string const& candidate_title)
{
  if (has_desktop_title_ || candidate_title.empty() || title_ == candidate_title)
    return;

  title_ = candidate_title;
  title.changed.emit(title_);
}

void Application::SetActive(bool new_active)
{
  if (active_ == new_active)
    return;
  active_ = new_active;
  active.changed.emit(active_);
}

void Application::SetUrgent(bool new_urgent)
{
  if (urgent_ == new_urgent)
    return;
  urgent_ = new_urgent;
  urgent.changed.emit(urgent_);
}

void Application::SetStarting(bool new_starting)
{
  if (starting_ == new_starting)
    return;
  starting_ = new_starting;
  starting.changed.emit(starting_);
}

void Application::RefreshUrgent()
{
  bool any_urgent = false;
  for (auto const& w : windows_)
  {
    if (w->urgent())
    {
      any_urgent = true;
      break;
    }
  }
  SetUrgent(any_urgent);
}

bool Application::SetSeen(bool const& value)
{
  if (seen_ == value)
    return false;
  seen_ = value;
  return true;
}

bool Application::SetSticky(bool const& value)
{
  if (sticky_ == value)
    return false;
  sticky_ = value;
  if (!sticky_ && !running_)
    manager_.OnApplicationUnstuck(key_);
  return true;
}

// ---------------------------------------------------------------------------
// Manager
// ---------------------------------------------------------------------------

Manager::Manager()
  : wm_(WindowManager::Default())
  , wayland_wm_(dynamic_cast<WaylandWindowManager*>(&wm_))
{
  Init();
}

Manager::Manager(WaylandWindowManager& wm)
  : wm_(wm)
  , wayland_wm_(&wm)
{
  Init();
}

Manager::~Manager()
{
  connections_.Clear();
}

void Manager::Init()
{
  LOG_TRACE(logger) << "Create Wayland Application Manager";

  connections_.Add(wm_.window_mapped.connect(
      sigc::mem_fun(this, &Manager::OnWindowMapped)));
  connections_.Add(wm_.window_unmapped.connect(
      sigc::mem_fun(this, &Manager::OnWindowUnmapped)));
  connections_.Add(wm_.window_focus_changed.connect(
      sigc::mem_fun(this, &Manager::OnWindowFocusChanged)));
  connections_.Add(wm_.window_maximized.connect(
      sigc::mem_fun(this, &Manager::OnWindowMaximized)));
  connections_.Add(wm_.window_restored.connect(
      sigc::mem_fun(this, &Manager::OnWindowRestored)));
  connections_.Add(wm_.window_minimized.connect(
      sigc::mem_fun(this, &Manager::OnWindowMinimized)));
  connections_.Add(wm_.window_unminimized.connect(
      sigc::mem_fun(this, &Manager::OnWindowUnminimized)));
  connections_.Add(wm_.window_moved.connect(
      sigc::mem_fun(this, &Manager::OnWindowMoved)));

  if (wayland_wm_)
  {
    connections_.Add(wayland_wm_->window_title_changed.connect(
        sigc::mem_fun(this, &Manager::OnWindowTitleChanged)));
    connections_.Add(wayland_wm_->window_app_id_changed.connect(
        sigc::mem_fun(this, &Manager::OnWindowAppIdChanged)));
  }

  for (Window wid : wm_.GetWindowsInStackingOrder())
    OnWindowMapped(wid);

  if (Window active = wm_.GetActiveWindow())
    OnWindowFocusChanged(active);
}

Manager::ResolvedApp Manager::ResolveForWindow(Window wid,
                                               std::string const& app_id,
                                               std::string const& window_title) const
{
  ResolvedApp res;
  res.app_id = app_id;

  if (auto info = FindDesktopAppInfoByAppId(app_id))
  {
    ExtractDesktopAppInfoFields(info, res.desktop_file, res.title, res.icon, res.mime_types);
    res.has_desktop_title = !res.title.empty();
  }

  if (!res.desktop_file.empty())
  {
    res.key = MakeDesktopKey(res.desktop_file);
  }
  else if (!app_id.empty())
  {
    res.key = "appid:" + app_id;
  }
  else
  {
    res.key = "window:" + std::to_string(wid);
  }

  if (res.title.empty())
  {
    if (!window_title.empty())
      res.title = window_title;
    else if (!app_id.empty())
      res.title = app_id;
    else
      res.title = "Window " + std::to_string(wid);
  }

  return res;
}

std::shared_ptr<Application> Manager::EnsureApplication(ResolvedApp const& resolved) const
{
  auto it = apps_.find(resolved.key);
  if (it != apps_.end())
  {
    if (!resolved.desktop_file.empty() && it->second->desktop_file().empty())
    {
      it->second->UpdateDesktopMetadata(
          resolved.desktop_file,
          resolved.title,
          resolved.icon,
          resolved.mime_types,
          resolved.has_desktop_title);
    }
    return it->second;
  }

  auto app = std::make_shared<Application>(
      const_cast<Manager&>(*this),
      wm_,
      resolved.key,
      resolved.app_id,
      resolved.desktop_file,
      resolved.title,
      resolved.icon,
      resolved.mime_types,
      resolved.has_desktop_title);
  apps_.emplace(resolved.key, app);
  return app;
}

void Manager::OnApplicationUnstuck(std::string const& key)
{
  auto it = apps_.find(key);
  if (it != apps_.end() && !it->second->running() && !it->second->sticky())
    apps_.erase(it);
}

ApplicationPtr Manager::GetUnityApplication() const
{
  std::string compiz_path = DesktopUtilities::GetDesktopPathById("compiz.desktop");
  if (!compiz_path.empty())
  {
    if (auto app = GetApplicationForDesktopFile(compiz_path))
      return app;
  }

  if (!unity_app_)
  {
    unity_app_ = std::make_shared<Application>(
        const_cast<Manager&>(*this),
        wm_,
        "unity-desktop",
        "unity-wayland",
        "",
        "Unity Desktop",
        "distributor-logo",
        std::vector<std::string>{},
        true);
  }
  return unity_app_;
}

ApplicationPtr Manager::GetActiveApplication() const
{
  if (active_application_)
    return active_application_;
  if (active_window_)
    return active_window_->application();
  return nullptr;
}

ApplicationWindowPtr Manager::GetActiveWindow() const
{
  if (active_window_ && active_window_->type() != WindowType::DOCK)
    return active_window_;

  auto const& wins = GetWindowsForMonitor();
  for (auto it = wins.rbegin(); it != wins.rend(); ++it)
  {
    auto const& win = *it;
    Window wid = win->window_id();
    if (win->visible() &&
        win->type() != WindowType::DOCK &&
        wm_.IsWindowOnCurrentDesktop(wid) &&
        wm_.IsWindowVisible(wid))
    {
      return win;
    }
  }
  return nullptr;
}

ApplicationPtr Manager::GetApplicationForDesktopFile(std::string const& desktop_file) const
{
  if (desktop_file.empty())
    return nullptr;

  glib::Object<GDesktopAppInfo> info = TryLoadDesktopAppInfo(desktop_file);
  if (!info)
  {
    std::string fallback_key = MakeDesktopKey(desktop_file);
    auto it = apps_.find(fallback_key);
    return it != apps_.end() ? it->second : nullptr;
  }

  ResolvedApp resolved;
  ExtractDesktopAppInfoFields(info, resolved.desktop_file, resolved.title,
                              resolved.icon, resolved.mime_types);
  if (resolved.desktop_file.empty())
    resolved.desktop_file = desktop_file;
  resolved.key = MakeDesktopKey(resolved.desktop_file);
  resolved.has_desktop_title = !resolved.title.empty();
  if (resolved.title.empty())
    resolved.title = DesktopUtilities::GetDesktopID(resolved.desktop_file);

  return EnsureApplication(resolved);
}

ApplicationList Manager::GetRunningApplications() const
{
  ApplicationList result;
  for (auto const& kv : apps_)
  {
    if (kv.second->running())
      result.push_back(kv.second);
  }
  return result;
}

WindowList Manager::GetWindowsForMonitor(int monitor) const
{
  WindowList result;
  for (Window wid : wm_.GetWindowsInStackingOrder())
  {
    auto it = windows_.find(wid);
    if (it == windows_.end())
      continue;
    auto const& win = it->second;
    if (win->type() == WindowType::DOCK)
      continue;
    if (monitor < 0 || win->monitor() == monitor)
      result.push_back(win);
  }
  return result;
}

ApplicationPtr Manager::GetApplicationForWindow(Window xid) const
{
  if (!xid)
    return nullptr;
  auto it = window_to_app_.find(xid);
  return it != window_to_app_.end() ? it->second : nullptr;
}

ApplicationWindowPtr Manager::GetWindowForId(Window xid) const
{
  if (!xid)
    return nullptr;
  auto it = windows_.find(xid);
  return it != windows_.end() ? it->second : nullptr;
}

ApplicationWindowPtr Manager::GetWindowForProperty(std::string const& name,
                                                   std::string const& value) const
{
  if (name.empty())
    return nullptr;

  for (auto const& kv : windows_)
  {
    if (kv.second->property(name) == value)
      return kv.second;
  }
  return nullptr;
}

void Manager::FocusWindowGroup(WindowList const& wins,
                               bool show_only_visible,
                               int monitor) const
{
  std::vector<Window> urgent_windows;
  std::vector<Window> visible_windows;
  std::vector<Window> non_visible_windows;
  bool any_visible = false;

  for (auto const& window : wins)
  {
    Window window_id = window->window_id();
    if (window->urgent())
      urgent_windows.push_back(window_id);
    else if (window->visible())
      visible_windows.push_back(window_id);
    else
      non_visible_windows.push_back(window_id);

    if (wm_.IsWindowOnCurrentDesktop(window_id) &&
        wm_.IsWindowVisible(window_id))
    {
      any_visible = true;
    }
  }

  auto visibility = WindowManager::FocusVisibility::OnlyVisible;
  if (!show_only_visible)
  {
    visibility = any_visible
        ? WindowManager::FocusVisibility::ForceUnminimizeInvisible
        : WindowManager::FocusVisibility::ForceUnminimizeOnCurrentDesktop;
  }

  if (!urgent_windows.empty())
    wm_.FocusWindowGroup(urgent_windows, visibility, monitor, false);
  else if (!visible_windows.empty())
    wm_.FocusWindowGroup(visible_windows, visibility, monitor, true);
  else
    wm_.FocusWindowGroup(non_visible_windows, visibility, monitor, true);
}

void Manager::UpdateActiveState(std::shared_ptr<ApplicationWindow> const& new_win,
                                std::shared_ptr<Application> const& new_app)
{
  auto old_win = active_window_;
  auto old_app = active_application_;

  if (old_win && old_win != new_win)
    old_win->SetActive(false);
  if (new_win)
    new_win->SetActive(true);

  if (old_win != new_win)
  {
    active_window_ = new_win;
    active_window_changed.emit(active_window_);
  }

  if (old_app && old_app != new_app)
    old_app->SetActive(false);
  if (new_app)
    new_app->SetActive(true);

  if (old_app != new_app)
  {
    active_application_ = new_app;
    active_application_changed.emit(active_application_);
  }
}

void Manager::OnWindowMapped(Window wid)
{
  if (!wid)
    return;

  if (windows_.find(wid) != windows_.end())
    return;

  std::string app_id = wayland_wm_ ? wayland_wm_->GetWindowAppId(wid) : "";
  std::string kind = wayland_wm_ ? wayland_wm_->GetWindowKind(wid) : "wayland";
  std::string win_title = wm_.GetWindowName(wid);
  if (app_id == "unity-wayland-shell" || win_title == "unity-wayland-shell")
    return;
  int monitor = wm_.GetWindowMonitor(wid);
  bool visible = wm_.IsWindowVisible(wid);
  bool active = (wm_.GetActiveWindow() == wid);
  bool maximized = wm_.IsWindowMaximized(wid);

  ResolvedApp resolved = ResolveForWindow(wid, app_id, win_title);
  auto app = EnsureApplication(resolved);
  bool was_running = app->running();

  auto win = std::make_shared<ApplicationWindow>(
      *this, wm_, wid, app_id, kind, win_title, app->icon(),
      monitor, visible, active, maximized);
  win->SetApplication(app);

  windows_.emplace(wid, win);
  window_to_app_.emplace(wid, app);

  app->AddWindow(win);

  if (!was_running)
    application_started.emit(app);

  window_opened.emit(win);

  if (active)
    UpdateActiveState(win, app);
}

void Manager::OnWindowUnmapped(Window wid)
{
  auto win_it = windows_.find(wid);
  if (win_it == windows_.end())
    return;

  auto win = win_it->second;
  windows_.erase(win_it);

  std::shared_ptr<Application> app;
  auto app_it = window_to_app_.find(wid);
  if (app_it != window_to_app_.end())
  {
    app = app_it->second;
    window_to_app_.erase(app_it);
  }

  bool was_active_win = (active_window_ == win);
  win->SetActive(false);
  win->closed.emit();
  window_closed.emit(win);

  if (was_active_win)
  {
    active_window_.reset();
    active_window_changed.emit(nullptr);
  }

  if (app)
  {
    app->RemoveWindow(win);
    if (!app->running())
    {
      bool was_active_app = (active_application_ == app);
      app->closed.emit();
      application_stopped.emit(app);

      if (was_active_app)
      {
        active_application_.reset();
        active_application_changed.emit(nullptr);
      }

      if (!app->sticky())
        apps_.erase(app->key());
    }
  }
}

void Manager::OnWindowFocusChanged(Window wid)
{
  std::shared_ptr<ApplicationWindow> new_win;
  std::shared_ptr<Application> new_app;

  if (wid != 0)
  {
    auto it = windows_.find(wid);
    if (it == windows_.end() && wm_.IsWindowMapped(wid))
    {
      OnWindowMapped(wid);
      it = windows_.find(wid);
    }
    if (it != windows_.end())
    {
      new_win = it->second;
      auto app_it = window_to_app_.find(wid);
      if (app_it != window_to_app_.end())
        new_app = app_it->second;
    }
  }

  UpdateActiveState(new_win, new_app);
}

void Manager::OnWindowMaximized(Window wid)
{
  auto it = windows_.find(wid);
  if (it != windows_.end())
    it->second->SetMaximized(true);
}

void Manager::OnWindowRestored(Window wid)
{
  auto it = windows_.find(wid);
  if (it != windows_.end())
    it->second->SetMaximized(false);
}

void Manager::OnWindowMinimized(Window wid)
{
  auto it = windows_.find(wid);
  if (it != windows_.end())
    it->second->SetVisible(false);
}

void Manager::OnWindowUnminimized(Window wid)
{
  auto it = windows_.find(wid);
  if (it != windows_.end())
    it->second->SetVisible(true);
}

void Manager::OnWindowMoved(Window wid)
{
  auto it = windows_.find(wid);
  if (it == windows_.end())
    return;

  it->second->SetMonitor(wm_.GetWindowMonitor(wid));

  auto app_it = window_to_app_.find(wid);
  if (app_it != window_to_app_.end())
    app_it->second->window_moved.emit(it->second);
}

void Manager::OnWindowTitleChanged(Window wid, std::string const& new_title)
{
  auto it = windows_.find(wid);
  if (it == windows_.end())
    return;

  it->second->SetTitle(new_title);

  auto app_it = window_to_app_.find(wid);
  if (app_it != window_to_app_.end() && !app_it->second->has_desktop_title())
  {
    if (it->second->active() || app_it->second->GetWindows().size() == 1)
      app_it->second->UpdateFallbackTitle(new_title);
  }
}

void Manager::OnWindowAppIdChanged(Window wid, std::string const& new_app_id)
{
  auto win_it = windows_.find(wid);
  if (win_it == windows_.end())
    return;

  auto win = win_it->second;
  win->SetAppId(new_app_id);

  ResolvedApp resolved = ResolveForWindow(wid, new_app_id, win->title());
  auto old_app_it = window_to_app_.find(wid);
  std::shared_ptr<Application> old_app =
      (old_app_it != window_to_app_.end()) ? old_app_it->second : nullptr;

  if (old_app && old_app->key() == resolved.key)
  {
    if (!resolved.desktop_file.empty() && old_app->desktop_file().empty())
    {
      old_app->UpdateDesktopMetadata(
          resolved.desktop_file,
          resolved.title,
          resolved.icon,
          resolved.mime_types,
          resolved.has_desktop_title);
    }
    return;
  }

  auto new_app = EnsureApplication(resolved);
  bool new_was_running = new_app->running();

  window_to_app_[wid] = new_app;
  win->SetApplication(new_app);
  win->SetIcon(new_app->icon());

  if (old_app)
  {
    old_app->RemoveWindow(win);
    if (!old_app->running())
    {
      old_app->closed.emit();
      application_stopped.emit(old_app);
      if (!old_app->sticky())
        apps_.erase(old_app->key());
    }
  }

  new_app->AddWindow(win);
  if (!new_was_running)
    application_started.emit(new_app);

  if (active_window_ == win)
    UpdateActiveState(win, new_app);
}

} // namespace wayland
} // namespace unity
