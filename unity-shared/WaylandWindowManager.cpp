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

#include "unity-shared/WaylandWindowManager.h"

#include <algorithm>
#include <cerrno>
#include <cstdlib>
#include <cstring>
#include <fcntl.h>
#include <sstream>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

namespace unity
{
namespace
{

bool ExtractJsonString(std::string const& json, std::string const& key, std::string& out)
{
  std::string needle = "\"" + key + "\":";
  auto pos = json.find(needle);
  if (pos == std::string::npos)
    return false;
  pos += needle.size();
  while (pos < json.size() && (json[pos] == ' ' || json[pos] == '\t'))
    ++pos;
  if (pos >= json.size() || json[pos] != '"')
    return false;
  ++pos;
  out.clear();
  while (pos < json.size())
  {
    char c = json[pos++];
    if (c == '"')
      return true;
    if (c == '\\' && pos < json.size())
    {
      char esc = json[pos++];
      switch (esc)
      {
        case '"': out.push_back('"'); break;
        case '\\': out.push_back('\\'); break;
        case 'n': out.push_back('\n'); break;
        case 'r': out.push_back('\r'); break;
        case 't': out.push_back('\t'); break;
        case 'u':
        {
          // The compositor sends UTF-8 directly and escapes C0 controls.
          if (pos + 4 > json.size() || json.compare(pos, 2, "00") != 0)
            return false;
          int hi = g_ascii_xdigit_value(json[pos + 2]);
          int lo = g_ascii_xdigit_value(json[pos + 3]);
          if (hi < 0 || lo < 0)
            return false;
          out.push_back(static_cast<char>((hi << 4) | lo));
          pos += 4;
          break;
        }
        default: out.push_back(esc); break;
      }
    }
    else
    {
      out.push_back(c);
    }
  }
  return false;
}

bool ExtractJsonNullableString(std::string const& json, std::string const& key, std::string& out)
{
  if (ExtractJsonString(json, key, out))
    return true;
  std::string needle = "\"" + key + "\":";
  auto pos = json.find(needle);
  if (pos == std::string::npos)
    return false;
  pos += needle.size();
  while (pos < json.size() && (json[pos] == ' ' || json[pos] == '\t'))
    ++pos;
  if (json.compare(pos, 4, "null") == 0)
  {
    out.clear();
    return true;
  }
  return false;
}

bool ExtractJsonInt(std::string const& json, std::string const& key, int64_t& out)
{
  std::string needle = "\"" + key + "\":";
  auto pos = json.find(needle);
  if (pos == std::string::npos)
    return false;
  pos += needle.size();
  while (pos < json.size() && (json[pos] == ' ' || json[pos] == '\t'))
    ++pos;
  if (pos >= json.size())
    return false;
  char* endptr = nullptr;
  long long val = std::strtoll(json.c_str() + pos, &endptr, 10);
  if (endptr == json.c_str() + pos)
    return false;
  out = static_cast<int64_t>(val);
  return true;
}

bool ExtractJsonBool(std::string const& json, std::string const& key, bool& out)
{
  std::string needle = "\"" + key + "\":";
  auto pos = json.find(needle);
  if (pos == std::string::npos)
    return false;
  pos += needle.size();
  while (pos < json.size() && (json[pos] == ' ' || json[pos] == '\t'))
    ++pos;
  if (json.compare(pos, 4, "true") == 0)
  {
    out = true;
    return true;
  }
  if (json.compare(pos, 5, "false") == 0)
  {
    out = false;
    return true;
  }
  return false;
}

bool ExtractJsonObject(std::string const& json, std::string const& key, std::string& out)
{
  std::string needle = "\"" + key + "\":";
  auto pos = json.find(needle);
  if (pos == std::string::npos)
    return false;
  pos += needle.size();
  while (pos < json.size() && (json[pos] == ' ' || json[pos] == '\t'))
    ++pos;
  if (pos >= json.size() || json[pos] != '{')
    return false;
  int depth = 0;
  bool in_str = false;
  for (size_t i = pos; i < json.size(); ++i)
  {
    char c = json[i];
    if (in_str && c == '\\')
    {
      ++i;
      continue;
    }
    if (c == '"')
      in_str = !in_str;
    if (in_str)
      continue;
    if (c == '{')
      ++depth;
    else if (c == '}')
    {
      --depth;
      if (depth == 0)
      {
        out = json.substr(pos, i - pos + 1);
        return true;
      }
    }
  }
  return false;
}

} // namespace

WaylandWindowManager::WaylandWindowManager(std::string socket_path)
  : socket_path_(std::move(socket_path))
{
  if (socket_path_.empty())
  {
    if (const char* env_path = std::getenv("UNITY_WAYLAND_IPC"))
      socket_path_ = env_path;
  }

  if (!socket_path_.empty())
  {
    StartEventSubscription();
    Refresh();
  }
}

WaylandWindowManager::~WaylandWindowManager()
{
  StopEventSubscription();
}

int WaylandWindowManager::ConnectSocket() const
{
  if (socket_path_.empty())
    return -1;

  int fd = ::socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
  if (fd < 0)
    return -1;

  sockaddr_un addr{};
  addr.sun_family = AF_UNIX;
  if (socket_path_.size() >= sizeof(addr.sun_path))
  {
    ::close(fd);
    return -1;
  }
  std::strncpy(addr.sun_path, socket_path_.c_str(), sizeof(addr.sun_path) - 1);

  if (::connect(fd, reinterpret_cast<sockaddr*>(&addr), sizeof(addr)) < 0)
  {
    ::close(fd);
    return -1;
  }
  return fd;
}

std::string WaylandWindowManager::SendRequest(std::string const& json_line) const
{
  int fd = ConnectSocket();
  if (fd < 0)
    return "";

  struct timeval tv{};
  tv.tv_sec = 0;
  tv.tv_usec = 250000;
  ::setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof(tv));
  ::setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof(tv));

  std::string payload = json_line;
  if (payload.empty() || payload.back() != '\n')
    payload.push_back('\n');

  size_t written = 0;
  while (written < payload.size())
  {
    ssize_t n = ::send(fd, payload.data() + written, payload.size() - written, MSG_NOSIGNAL);
    if (n < 0 && errno == EINTR)
      continue;
    if (n <= 0)
    {
      ::close(fd);
      return "";
    }
    written += static_cast<size_t>(n);
  }

  std::string response;
  char buf[2048];
  while (response.size() < 4 * 1024 * 1024)
  {
    ssize_t n = ::read(fd, buf, sizeof(buf));
    if (n < 0 && errno == EINTR)
      continue;
    if (n <= 0)
      break;
    response.append(buf, static_cast<size_t>(n));
    if (std::memchr(buf, '\n', n))
      break;
  }
  ::close(fd);

  auto nl = response.find('\n');
  return nl == std::string::npos ? std::string() : response.substr(0, nl);
}

bool WaylandWindowManager::IsConnected() const
{
  return !SendRequest("{\"op\":\"ping\"}").empty();
}

void WaylandWindowManager::SetWorkArea(nux::Geometry const& rect)
{
  workarea_geo_ = rect;
  std::ostringstream os;
  os << "{\"op\":\"set_workarea\",\"x\":" << rect.x
     << ",\"y\":" << rect.y
     << ",\"w\":" << rect.width
     << ",\"h\":" << rect.height << "}";
  SendRequest(os.str());
}

void WaylandWindowManager::SetShellRaised(bool raised)
{
  SendRequest(raised ? "{\"op\":\"raise_shell\",\"raised\":true}"
                     : "{\"op\":\"raise_shell\",\"raised\":false}");
}

void WaylandWindowManager::StartEventSubscription()
{
  event_fd_ = ConnectSocket();
  if (event_fd_ < 0)
    return;

  const char* sub = "{\"op\":\"subscribe\"}\n";
  if (::send(event_fd_, sub, std::strlen(sub), MSG_NOSIGNAL) != static_cast<ssize_t>(std::strlen(sub)))
  {
    ::close(event_fd_);
    event_fd_ = -1;
    return;
  }

  int flags = ::fcntl(event_fd_, F_GETFL, 0);
  if (flags < 0 || ::fcntl(event_fd_, F_SETFL, flags | O_NONBLOCK) < 0)
  {
    StopEventSubscription();
    return;
  }

  event_channel_ = g_io_channel_unix_new(event_fd_);
  g_io_channel_set_encoding(event_channel_, nullptr, nullptr);
  g_io_channel_set_buffered(event_channel_, FALSE);
  event_watch_id_ = g_io_add_watch(
      event_channel_,
      static_cast<GIOCondition>(G_IO_IN | G_IO_HUP | G_IO_ERR),
      &WaylandWindowManager::OnEventReadable,
      this);
}

void WaylandWindowManager::StopEventSubscription()
{
  if (event_watch_id_ != 0)
  {
    g_source_remove(event_watch_id_);
    event_watch_id_ = 0;
  }
  if (event_channel_)
  {
    g_io_channel_unref(event_channel_);
    event_channel_ = nullptr;
  }
  if (event_fd_ >= 0)
  {
    ::close(event_fd_);
    event_fd_ = -1;
  }
}

gboolean WaylandWindowManager::OnEventReadable(GIOChannel*, GIOCondition cond, gpointer user_data)
{
  auto* self = static_cast<WaylandWindowManager*>(user_data);
  if (cond & (G_IO_HUP | G_IO_ERR))
  {
    self->event_watch_id_ = 0;
    self->StopEventSubscription();
    return FALSE;
  }
  char buf[4096];
  while (true)
  {
    ssize_t n = ::read(self->event_fd_, buf, sizeof(buf));
    if (n > 0)
    {
      self->event_read_buf_.append(buf, static_cast<size_t>(n));
    }
    else if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK))
    {
      break;
    }
    else
    {
      self->event_watch_id_ = 0;
      self->StopEventSubscription();
      return FALSE;
    }
  }
  size_t pos = 0;
  while ((pos = self->event_read_buf_.find('\n')) != std::string::npos)
  {
    std::string line = self->event_read_buf_.substr(0, pos);
    self->event_read_buf_.erase(0, pos + 1);
    if (!line.empty())
      self->HandleEventLine(line);
  }
  return TRUE;
}

bool WaylandWindowManager::ApplyWindowUpdate(std::string const& obj,
                                             WindowInfo& out,
                                             bool& existed,
                                             WindowInfo& prev)
{
  int64_t id = 0;
  if (!ExtractJsonInt(obj, "id", id) || id <= 0)
    return false;

  Window wid = static_cast<Window>(id);
  auto it = windows_.find(wid);
  existed = (it != windows_.end());
  if (existed)
    prev = it->second;

  WindowInfo info = existed ? it->second : WindowInfo{};
  info.id = wid;
  ExtractJsonString(obj, "kind", info.kind);
  ExtractJsonString(obj, "app_id", info.app_id);
  ExtractJsonString(obj, "title", info.title);
  ExtractJsonNullableString(obj, "appmenu_service", info.appmenu_service);
  ExtractJsonNullableString(obj, "appmenu_path", info.appmenu_path);

  int64_t x = 0, y = 0, w = 0, h = 0;
  if (ExtractJsonInt(obj, "x", x) && ExtractJsonInt(obj, "y", y) &&
      ExtractJsonInt(obj, "w", w) && ExtractJsonInt(obj, "h", h))
  {
    info.geo = nux::Geometry(static_cast<int>(x), static_cast<int>(y),
                             static_cast<int>(w), static_cast<int>(h));
  }
  if (ExtractJsonInt(obj, "saved_x", x) && ExtractJsonInt(obj, "saved_y", y) &&
      ExtractJsonInt(obj, "saved_w", w) && ExtractJsonInt(obj, "saved_h", h))
  {
    info.saved_geo = nux::Geometry(static_cast<int>(x), static_cast<int>(y),
                                   static_cast<int>(w), static_cast<int>(h));
  }
  ExtractJsonBool(obj, "active", info.active);
  ExtractJsonBool(obj, "maximized", info.maximized);
  ExtractJsonBool(obj, "fullscreen", info.fullscreen);
  ExtractJsonBool(obj, "minimized", info.minimized);
  ExtractJsonBool(obj, "decorated", info.decorated);

  int64_t ws_col = 0, ws_row = 0;
  if (ExtractJsonInt(obj, "workspace_col", ws_col))
    info.workspace_col = static_cast<int>(ws_col);
  if (ExtractJsonInt(obj, "workspace_row", ws_row))
    info.workspace_row = static_cast<int>(ws_row);

  if (info.active && (!existed || !prev.active))
    info.active_number = ++active_counter_;

  windows_[wid] = info;
  if (std::find(stacking_order_.begin(), stacking_order_.end(), wid) == stacking_order_.end())
    stacking_order_.push_back(wid);
  out = info;
  return true;
}

void WaylandWindowManager::HandleEventLine(std::string const& line)
{
  std::string ev;
  if (!ExtractJsonString(line, "event", ev))
    return;

  if (ev == "shell_action")
  {
    std::string action;
    if (ExtractJsonString(line, "action", action) && !action.empty())
      shell_action_requested.emit(action);
    return;
  }

  if (ev == "backdrop_updated")
  {
    int64_t w = 0, h = 0, gen = 0;
    if (ExtractJsonInt(line, "w", w) &&
        ExtractJsonInt(line, "h", h) &&
        ExtractJsonInt(line, "gen", gen))
    {
      backdrop_updated.emit(static_cast<int>(w),
                            static_cast<int>(h),
                            static_cast<uint32_t>(gen));
    }
    return;
  }

  if (ev == "appmenu_changed")
  {
    std::string win_obj_check;
    if (!ExtractJsonObject(line, "window", win_obj_check))
    {
      int64_t id = 0;
      if (ExtractJsonInt(line, "id", id) && id > 0)
      {
        Window wid = static_cast<Window>(id);
        auto it = windows_.find(wid);
        if (it != windows_.end())
        {
          std::string const prev_service = it->second.appmenu_service;
          std::string const prev_path = it->second.appmenu_path;
          ExtractJsonNullableString(line, "appmenu_service", it->second.appmenu_service);
          ExtractJsonNullableString(line, "appmenu_path", it->second.appmenu_path);
          if (prev_service != it->second.appmenu_service ||
              prev_path != it->second.appmenu_path)
          {
            window_appmenu_changed.emit(wid,
                                        it->second.appmenu_service,
                                        it->second.appmenu_path);
          }
        }
      }
      return;
    }
  }

  if (ev == "workspace_changed")
  {
    int64_t col = 0, row = 0;
    if (ExtractJsonInt(line, "col", col) && ExtractJsonInt(line, "row", row))
    {
      current_viewport_ = nux::Point(static_cast<int>(col), static_cast<int>(row));
      screen_viewport_switch_started.emit();
      screen_viewport_switch_ended.emit();
    }
    return;
  }

  if (ev == "spread_changed")
  {
    bool active = false;
    bool for_group = false;
    if (ExtractJsonBool(line, "active", active))
    {
      ExtractJsonBool(line, "for_group", for_group);
      bool const changed = (active != scale_active_) || (active && for_group != scale_for_group_);
      scale_active_ = active;
      scale_for_group_ = active ? for_group : false;
      if (changed)
      {
        if (scale_active_)
          initiate_spread.emit();
        else
          terminate_spread.emit();
      }
    }
    return;
  }

  if (ev == "expo_changed")
  {
    bool active = false;
    if (ExtractJsonBool(line, "active", active) && active != expo_active_)
    {
      expo_active_ = active;
      if (expo_active_)
        initiate_expo.emit();
      else
        terminate_expo.emit();
    }
    return;
  }

  if (ev == "workarea_changed" || ev == "show_desktop_changed")
  {
    std::string wa_obj;
    if (ExtractJsonObject(line, "workarea", wa_obj))
    {
      int64_t x = 0, y = 0, w = 0, h = 0;
      if (ExtractJsonInt(wa_obj, "x", x) && ExtractJsonInt(wa_obj, "y", y) &&
          ExtractJsonInt(wa_obj, "w", w) && ExtractJsonInt(wa_obj, "h", h))
      {
        workarea_geo_ = nux::Geometry(static_cast<int>(x), static_cast<int>(y),
                                      static_cast<int>(w), static_cast<int>(h));
      }
    }
    int64_t width = 0, height = 0;
    if (ExtractJsonInt(line, "screen_w", width) && ExtractJsonInt(line, "screen_h", height) &&
        width > 0 && height > 0 && (width != screen_geo_.width || height != screen_geo_.height))
    {
      screen_geo_ = nux::Geometry(0, 0, width, height);
      output_resized.emit(width, height);
    }
    bool sd = false;
    if (ExtractJsonBool(line, "show_desktop", sd) && sd != in_show_desktop_)
    {
      in_show_desktop_ = sd;
      show_desktop_changed.emit();
    }
    return;
  }

  std::string win_obj;
  if (!ExtractJsonObject(line, "window", win_obj))
  {
    if (ev == "focus_changed")
    {
      for (auto& kv : windows_)
        kv.second.active = false;
      active_window_ = 0;
      window_focus_changed.emit(0);
    }
    return;
  }

  WindowInfo info, prev;
  bool existed = false;
  if (!ApplyWindowUpdate(win_obj, info, existed, prev))
    return;

  if (ev != "window_unmapped" && existed)
  {
    if (prev.title != info.title)
      window_title_changed.emit(info.id, info.title);
    if (prev.app_id != info.app_id)
      window_app_id_changed.emit(info.id, info.app_id);
    if (prev.appmenu_service != info.appmenu_service ||
        prev.appmenu_path != info.appmenu_path)
    {
      window_appmenu_changed.emit(info.id, info.appmenu_service, info.appmenu_path);
    }
  }

  if (ev == "window_mapped")
  {
    window_mapped.emit(info.id);
    window_shown.emit(info.id);
  }
  else if (ev == "window_unmapped")
  {
    windows_.erase(info.id);
    stacking_order_.erase(
        std::remove(stacking_order_.begin(), stacking_order_.end(), info.id),
        stacking_order_.end());
    if (active_window_ == info.id)
      active_window_ = 0;
    window_unmapped.emit(info.id);
  }
  else if (ev == "focus_changed")
  {
    for (auto& kv : windows_)
      kv.second.active = (kv.first == info.id);
    active_window_ = info.id;
    auto it = std::find(stacking_order_.begin(), stacking_order_.end(), info.id);
    if (it != stacking_order_.end())
      stacking_order_.erase(it);
    stacking_order_.push_back(info.id);
    window_focus_changed.emit(info.id);
  }
  if (ev == "geometry_changed" || ev == "window_updated")
  {
    if (!existed || prev.geo.x != info.geo.x || prev.geo.y != info.geo.y)
      window_moved.emit(info.id);
    if (!existed || prev.geo.width != info.geo.width || prev.geo.height != info.geo.height)
      window_resized.emit(info.id);
  }
  if (ev == "window_updated" || ev == "geometry_changed")
  {
    if (!existed)
    {
      window_mapped.emit(info.id);
      window_shown.emit(info.id);
    }
    if ((!existed && info.maximized) || (existed && prev.maximized != info.maximized))
    {
      if (info.maximized)
        window_maximized.emit(info.id);
      else
        window_restored.emit(info.id);
    }
    if ((!existed && info.fullscreen) || (existed && prev.fullscreen != info.fullscreen))
    {
      if (info.fullscreen)
        window_fullscreen.emit(info.id);
      else
        window_unfullscreen.emit(info.id);
    }
    if ((!existed && info.minimized) || (existed && prev.minimized != info.minimized))
    {
      if (info.minimized)
      {
        window_minimized.emit(info.id);
        window_hidden.emit(info.id);
      }
      else
      {
        window_unminimized.emit(info.id);
        window_shown.emit(info.id);
      }
    }
  }
}

bool WaylandWindowManager::Refresh()
{
  std::string wa_resp = SendRequest("{\"op\":\"get_workarea\"}");
  if (!wa_resp.empty())
  {
    std::string obj;
    int64_t x = 0, y = 0, w = 0, h = 0;
    if (ExtractJsonObject(wa_resp, "workarea", obj) &&
        ExtractJsonInt(obj, "x", x) && ExtractJsonInt(obj, "y", y) &&
        ExtractJsonInt(obj, "w", w) && ExtractJsonInt(obj, "h", h))
    {
      workarea_geo_ = nux::Geometry(static_cast<int>(x), static_cast<int>(y),
                                    static_cast<int>(w), static_cast<int>(h));
    }
    if (ExtractJsonObject(wa_resp, "screen", obj) &&
        ExtractJsonInt(obj, "x", x) && ExtractJsonInt(obj, "y", y) &&
        ExtractJsonInt(obj, "w", w) && ExtractJsonInt(obj, "h", h))
    {
      screen_geo_ = nux::Geometry(static_cast<int>(x), static_cast<int>(y),
                                  static_cast<int>(w), static_cast<int>(h));
    }
  }

  std::string ws_resp = SendRequest("{\"op\":\"get_workspace\"}");
  if (!ws_resp.empty())
  {
    int64_t col = 0, row = 0, cols = 0, rows = 0;
    if (ExtractJsonInt(ws_resp, "col", col) && ExtractJsonInt(ws_resp, "row", row))
      current_viewport_ = nux::Point(static_cast<int>(col), static_cast<int>(row));
    if (ExtractJsonInt(ws_resp, "cols", cols) && cols > 0)
      viewport_h_size_ = static_cast<int>(cols);
    if (ExtractJsonInt(ws_resp, "rows", rows) && rows > 0)
      viewport_v_size_ = static_cast<int>(rows);
  }

  std::string resp = SendRequest("{\"op\":\"list_windows\"}");
  if (resp.empty())
    return false;

  auto arr_start = resp.find("\"windows\":[");
  if (arr_start == std::string::npos)
    return false;
  arr_start += std::strlen("\"windows\":[");

  windows_.clear();
  stacking_order_.clear();
  active_window_ = 0;

  int depth = 0;
  bool in_str = false;
  size_t obj_start = std::string::npos;
  for (size_t i = arr_start; i < resp.size(); ++i)
  {
    char c = resp[i];
    if (in_str && c == '\\')
    {
      ++i;
      continue;
    }
    if (c == '"')
      in_str = !in_str;
    if (in_str)
      continue;
    if (c == ']' && depth == 0)
      break;
    if (c == '{')
    {
      if (depth == 0)
        obj_start = i;
      ++depth;
    }
    else if (c == '}')
    {
      --depth;
      if (depth == 0 && obj_start != std::string::npos)
      {
        WindowInfo info, prev;
        bool existed = false;
        if (ApplyWindowUpdate(resp.substr(obj_start, i - obj_start + 1), info, existed, prev))
        {
          if (info.active)
            active_window_ = info.id;
        }
        obj_start = std::string::npos;
      }
    }
  }
  return true;
}

Window WaylandWindowManager::GetActiveWindow() const
{
  return active_window_;
}

std::vector<Window> WaylandWindowManager::GetWindowsInStackingOrder() const
{
  return stacking_order_;
}

int WaylandWindowManager::MonitorGeometryIn(nux::Geometry const&) const
{
  return 0;
}

bool WaylandWindowManager::IsTopWindowFullscreenOnMonitorWithMouse() const
{
  auto it = windows_.find(active_window_);
  return it != windows_.end() && it->second.fullscreen;
}

bool WaylandWindowManager::IsWindowMaximized(Window window_id) const
{
  auto it = windows_.find(window_id);
  return it != windows_.end() && it->second.maximized;
}

bool WaylandWindowManager::IsWindowVerticallyMaximized(Window window_id) const
{
  return IsWindowMaximized(window_id);
}

bool WaylandWindowManager::IsWindowHorizontallyMaximized(Window window_id) const
{
  return IsWindowMaximized(window_id);
}

bool WaylandWindowManager::IsWindowFullscreen(Window window_id) const
{
  auto it = windows_.find(window_id);
  return it != windows_.end() && it->second.fullscreen;
}

bool WaylandWindowManager::IsWindowDecorated(Window window_id) const
{
  auto it = windows_.find(window_id);
  return it != windows_.end() && it->second.decorated && !it->second.maximized && !it->second.fullscreen;
}

bool WaylandWindowManager::IsWindowOnCurrentDesktop(Window window_id) const
{
  auto it = windows_.find(window_id);
  return it != windows_.end() &&
         it->second.workspace_col == current_viewport_.x &&
         it->second.workspace_row == current_viewport_.y;
}

bool WaylandWindowManager::IsWindowObscured(Window window_id) const
{
  if (in_show_desktop_)
    return true;
  return windows_.find(window_id) == windows_.end();
}

bool WaylandWindowManager::IsWindowMapped(Window window_id) const
{
  return windows_.find(window_id) != windows_.end();
}

bool WaylandWindowManager::IsWindowVisible(Window window_id) const
{
  auto it = windows_.find(window_id);
  return it != windows_.end() && !it->second.minimized;
}

bool WaylandWindowManager::IsWindowOnTop(Window window_id) const
{
  for (auto it = stacking_order_.rbegin(); it != stacking_order_.rend(); ++it)
    if (IsWindowOnCurrentDesktop(*it) && IsWindowVisible(*it))
      return *it == window_id;
  return false;
}

bool WaylandWindowManager::IsWindowShaded(Window) const
{
  return false;
}

bool WaylandWindowManager::IsWindowClosable(Window window_id) const
{
  return windows_.find(window_id) != windows_.end();
}

bool WaylandWindowManager::IsWindowMinimized(Window window_id) const
{
  auto it = windows_.find(window_id);
  return it != windows_.end() && it->second.minimized;
}

bool WaylandWindowManager::IsWindowMinimizable(Window window_id) const
{
  return windows_.find(window_id) != windows_.end();
}

bool WaylandWindowManager::IsWindowMaximizable(Window window_id) const
{
  return windows_.find(window_id) != windows_.end();
}

bool WaylandWindowManager::HasWindowDecorations(Window window_id) const
{
  auto it = windows_.find(window_id);
  return it != windows_.end() && (it->second.decorated || !it->second.fullscreen);
}

void WaylandWindowManager::ShowDesktop()
{
  SendRequest("{\"op\":\"show_desktop\"}");
}

bool WaylandWindowManager::InShowDesktop() const
{
  return in_show_desktop_;
}

void WaylandWindowManager::Maximize(Window window_id)
{
  SendRequest("{\"op\":\"maximize\",\"id\":" + std::to_string(window_id) + "}");
}

void WaylandWindowManager::VerticallyMaximize(Window window_id)
{
  Maximize(window_id);
}

void WaylandWindowManager::HorizontallyMaximize(Window window_id)
{
  Maximize(window_id);
}

void WaylandWindowManager::Restore(Window window_id)
{
  SendRequest("{\"op\":\"unmaximize\",\"id\":" + std::to_string(window_id) + "}");
}

void WaylandWindowManager::RestoreAt(Window window_id, int x, int y)
{
  auto saved = GetWindowSavedGeometry(window_id);
  if (saved.width <= 0 || saved.height <= 0)
    saved = GetWindowGeometry(window_id);
  MoveResizeWindow(window_id, nux::Geometry(x, y, saved.width, saved.height));
}

void WaylandWindowManager::Minimize(Window window_id)
{
  SendRequest("{\"op\":\"minimize\",\"id\":" + std::to_string(window_id) + "}");
}

void WaylandWindowManager::UnMinimize(Window window_id)
{
  SendRequest("{\"op\":\"unminimize\",\"id\":" + std::to_string(window_id) + "}");
}

void WaylandWindowManager::Shade(Window) {}
void WaylandWindowManager::UnShade(Window) {}

void WaylandWindowManager::Close(Window window_id)
{
  SendRequest("{\"op\":\"close\",\"id\":" + std::to_string(window_id) + "}");
}

void WaylandWindowManager::Activate(Window window_id)
{
  SendRequest("{\"op\":\"activate\",\"id\":" + std::to_string(window_id) + "}");
}

void WaylandWindowManager::Raise(Window window_id)
{
  SendRequest("{\"op\":\"raise\",\"id\":" + std::to_string(window_id) + "}");
}

void WaylandWindowManager::Lower(Window window_id)
{
  SendRequest("{\"op\":\"lower\",\"id\":" + std::to_string(window_id) + "}");
}

void WaylandWindowManager::RestackBelow(Window window_id, Window)
{
  Lower(window_id);
}

void WaylandWindowManager::FocusWindowGroup(std::vector<Window> const& windows,
                                            FocusVisibility visibility,
                                            int,
                                            bool only_top_win)
{
  for (auto wid : windows)
  {
    if (IsWindowMinimized(wid) && visibility == FocusVisibility::OnlyVisible)
      continue;
    Activate(wid);
    if (only_top_win)
      break;
  }
}

void WaylandWindowManager::TerminateScale()
{
  SendRequest("{\"op\":\"terminate_spread\"}");
}

bool WaylandWindowManager::IsScaleActive() const
{
  return scale_active_;
}

bool WaylandWindowManager::IsScaleActiveForGroup() const
{
  return scale_active_ && scale_for_group_;
}

void WaylandWindowManager::InitiateExpo()
{
  SendRequest("{\"op\":\"initiate_expo\"}");
}

void WaylandWindowManager::TerminateExpo()
{
  SendRequest("{\"op\":\"terminate_expo\"}");
}

bool WaylandWindowManager::IsExpoActive() const
{
  return expo_active_;
}

bool WaylandWindowManager::ScaleWindowGroup(std::vector<Window> const& windows, int, bool)
{
  if (windows.empty())
    return false;
  std::ostringstream os;
  os << "{\"op\":\"scale_window_group\",\"ids\":[";
  for (size_t i = 0; i < windows.size(); ++i)
  {
    if (i > 0)
      os << ",";
    os << windows[i];
  }
  os << "]}";
  std::string const resp = SendRequest(os.str());
  bool active = false;
  if (ExtractJsonBool(resp, "active", active))
    return active;
  return !resp.empty();
}

void WaylandWindowManager::MoveResizeWindow(Window window_id, nux::Geometry geo)
{
  std::ostringstream os;
  os << "{\"op\":\"move_resize\",\"id\":" << window_id
     << ",\"x\":" << geo.x << ",\"y\":" << geo.y
     << ",\"w\":" << geo.width << ",\"h\":" << geo.height << "}";
  SendRequest(os.str());
}

void WaylandWindowManager::StartMove(Window window_id, int, int)
{
  SendRequest("{\"op\":\"start_move\",\"id\":" + std::to_string(window_id) + "}");
}

int WaylandWindowManager::GetWindowMonitor(Window) const
{
  return 0;
}

nux::Geometry WaylandWindowManager::GetWindowGeometry(Window window_id) const
{
  auto it = windows_.find(window_id);
  return it != windows_.end() ? it->second.geo : nux::Geometry();
}

nux::Geometry WaylandWindowManager::GetWindowSavedGeometry(Window window_id) const
{
  auto it = windows_.find(window_id);
  return it != windows_.end() ? it->second.saved_geo : nux::Geometry();
}

nux::Size WaylandWindowManager::GetWindowDecorationSize(Window, Edge) const
{
  return nux::Size(0, 0);
}

nux::Geometry WaylandWindowManager::GetScreenGeometry() const
{
  return screen_geo_;
}

nux::Geometry WaylandWindowManager::GetWorkAreaGeometry(Window) const
{
  return workarea_geo_;
}

uint64_t WaylandWindowManager::GetWindowActiveNumber(Window window_id) const
{
  auto it = windows_.find(window_id);
  return it != windows_.end() ? it->second.active_number : 0;
}

void WaylandWindowManager::SetWindowIconGeometry(Window, nux::Geometry const&) {}

void WaylandWindowManager::CheckWindowIntersections(nux::Geometry const& region,
                                                    bool& active,
                                                    bool& any)
{
  active = false;
  any = false;
  for (auto const& kv : windows_)
  {
    auto const& info = kv.second;
    if (info.minimized || !IsWindowOnCurrentDesktop(info.id))
      continue;
    if (!info.geo.Intersect(region).IsNull())
    {
      any = true;
      if (info.active)
        active = true;
    }
  }
}

int WaylandWindowManager::WorkspaceCount() const
{
  return viewport_h_size_ * viewport_v_size_;
}

nux::Point WaylandWindowManager::GetCurrentViewport() const
{
  return current_viewport_;
}

void WaylandWindowManager::SetCurrentViewport(nux::Point const& viewport)
{
  std::ostringstream os;
  os << "{\"op\":\"set_workspace\",\"col\":" << viewport.x
     << ",\"row\":" << viewport.y << "}";
  std::string resp = SendRequest(os.str());
  int64_t col = viewport.x, row = viewport.y;
  if (!resp.empty() &&
      ExtractJsonInt(resp, "col", col) &&
      ExtractJsonInt(resp, "row", row))
  {
    current_viewport_ = nux::Point(static_cast<int>(col), static_cast<int>(row));
  }
  else
  {
    current_viewport_ = viewport;
  }
}

void WaylandWindowManager::SetViewportSize(int horizontal, int vertical)
{
  if (horizontal > 0 && vertical > 0 &&
      (horizontal != viewport_h_size_ || vertical != viewport_v_size_))
  {
    viewport_h_size_ = horizontal;
    viewport_v_size_ = vertical;
    viewport_layout_changed.emit(viewport_h_size_, viewport_v_size_);
  }
}

int WaylandWindowManager::GetViewportHSize() const
{
  return viewport_h_size_;
}

int WaylandWindowManager::GetViewportVSize() const
{
  return viewport_v_size_;
}

bool WaylandWindowManager::SaveInputFocus()
{
  saved_focus_window_ = active_window_;
  return saved_focus_window_ != 0;
}

bool WaylandWindowManager::RestoreInputFocus()
{
  if (saved_focus_window_ == 0)
    return false;
  Activate(saved_focus_window_);
  return true;
}

std::string WaylandWindowManager::GetWindowName(Window window_id) const
{
  auto it = windows_.find(window_id);
  return it != windows_.end() ? it->second.title : "";
}

std::string WaylandWindowManager::GetWindowAppId(Window window_id) const
{
  auto it = windows_.find(window_id);
  return it != windows_.end() ? it->second.app_id : "";
}

std::string WaylandWindowManager::GetWindowKind(Window window_id) const
{
  auto it = windows_.find(window_id);
  return it != windows_.end() ? it->second.kind : "";
}

bool WaylandWindowManager::GetWindowAppMenu(Window window_id,
                                            std::string& service,
                                            std::string& path) const
{
  auto it = windows_.find(window_id);
  if (it == windows_.end() ||
      it->second.appmenu_service.empty() ||
      it->second.appmenu_path.empty())
  {
    service.clear();
    path.clear();
    return false;
  }
  service = it->second.appmenu_service;
  path = it->second.appmenu_path;
  return true;
}

void WaylandWindowManager::AddProperties(debug::IntrospectionData& introspection)
{
  introspection.add("backend", "wayland")
               .add("active_window", static_cast<uint64_t>(active_window_))
               .add("window_count", static_cast<uint64_t>(windows_.size()))
               .add("in_show_desktop", in_show_desktop_)
               .add("scale_active", scale_active_)
               .add("expo_active", expo_active_)
               .add("workspace_col", current_viewport_.x)
               .add("workspace_row", current_viewport_.y);
}

} // namespace unity
