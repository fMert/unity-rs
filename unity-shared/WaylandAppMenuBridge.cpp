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

#include "unity-shared/WaylandAppMenuBridge.h"
#include "unity-shared/WaylandWindowManager.h"

#include <NuxCore/Logger.h>
#include <UnityCore/AppmenuIndicator.h>
#include <UnityCore/ConnectionManager.h>
#include <UnityCore/IndicatorEntry.h>

#include "services/panel-service-private.h"

#include <gio/gio.h>
#include <gtk/gtk.h>
#include <libdbusmenu-glib/client.h>
#include <libdbusmenu-glib/menuitem.h>

#include <algorithm>
#include <cctype>
#include <cerrno>
#include <cstdlib>
#include <cstring>
#include <string>
#include <unordered_map>
#include <utility>
#include <vector>

namespace unity
{
namespace wayland
{

constexpr char const* AppMenuBridge::ENTRY_ID_PREFIX;

namespace
{
DECLARE_LOGGER(logger, "unity.wayland.appmenu");

constexpr int MAX_MENU_DEPTH = 8;

bool IsWaylandEntryId(std::string const& id)
{
  std::size_t const prefix_len = std::strlen(AppMenuBridge::ENTRY_ID_PREFIX);
  return id.compare(0, prefix_len, AppMenuBridge::ENTRY_ID_PREFIX) == 0;
}

std::string AppIdToObjectPath(std::string const& app_id)
{
  std::string path;
  path.reserve(app_id.size() + 1);
  path.push_back('/');
  for (char c : app_id)
  {
    if (c == '.')
      path.push_back('/');
    else if (c == '-')
      path.push_back('_');
    else
      path.push_back(c);
  }
  return path;
}

std::string FallbackLabelFromAppId(std::string const& app_id)
{
  auto dot = app_id.rfind('.');
  std::string tail = (dot != std::string::npos && dot + 1 < app_id.size())
                         ? app_id.substr(dot + 1)
                         : app_id;
  return tail.empty() ? std::string("Application") : tail;
}

bool IsPositiveAsciiDigits(char const* s)
{
  if (!s || *s == '\0')
    return false;
  for (unsigned char const* p = reinterpret_cast<unsigned char const*>(s); *p != '\0'; ++p)
  {
    if (*p < '0' || *p > '9')
      return false;
  }
  return true;
}

std::vector<unsigned long> ParseWindowIdsFromIntrospectXml(char const* xml)
{
  std::vector<unsigned long> ids;
  if (!xml || xml[0] == '\0')
    return ids;

  GError* err = nullptr;
  GDBusNodeInfo* info = g_dbus_node_info_new_for_xml(xml, &err);
  if (err)
    g_error_free(err);
  if (!info)
    return ids;

  if (info->nodes)
  {
    for (GDBusNodeInfo** n = info->nodes; *n != nullptr; ++n)
    {
      char const* name = (*n)->path;
      if (!IsPositiveAsciiDigits(name))
        continue;

      errno = 0;
      char* end = nullptr;
      unsigned long const val = std::strtoul(name, &end, 10);
      if (errno == 0 && end && *end == '\0' && val > 0)
        ids.push_back(val);
    }
  }
  g_dbus_node_info_unref(info);

  std::sort(ids.begin(), ids.end());
  ids.erase(std::unique(ids.begin(), ids.end()), ids.end());
  return ids;
}

bool DbusmenuItemBoolProp(DbusmenuMenuitem* item, char const* prop, bool default_val)
{
  if (!item)
    return default_val;
  if (!dbusmenu_menuitem_property_exist(item, prop))
    return default_val;
  return dbusmenu_menuitem_property_get_bool(item, prop) != FALSE;
}

struct GMenuTopItem
{
  std::string label;
  GMenuModel* submenu = nullptr;  // owned ref if non-null
  std::string action;
  GVariant* target = nullptr;     // owned ref if non-null

  GMenuTopItem() = default;
  ~GMenuTopItem()
  {
    if (submenu)
      g_object_unref(submenu);
    if (target)
      g_variant_unref(target);
  }

  GMenuTopItem(GMenuTopItem const&) = delete;
  GMenuTopItem& operator=(GMenuTopItem const&) = delete;

  GMenuTopItem(GMenuTopItem&& other) noexcept
    : label(std::move(other.label))
    , submenu(other.submenu)
    , action(std::move(other.action))
    , target(other.target)
  {
    other.submenu = nullptr;
    other.target = nullptr;
  }

  GMenuTopItem& operator=(GMenuTopItem&& other) noexcept
  {
    if (this != &other)
    {
      if (submenu)
        g_object_unref(submenu);
      if (target)
        g_variant_unref(target);
      label = std::move(other.label);
      submenu = other.submenu;
      action = std::move(other.action);
      target = other.target;
      other.submenu = nullptr;
      other.target = nullptr;
    }
    return *this;
  }
};

void CollectTopLevelGMenuItems(GMenuModel* model, std::vector<GMenuTopItem>& out, int depth = 0)
{
  if (!model || depth > MAX_MENU_DEPTH)
    return;

  gint const count = g_menu_model_get_n_items(model);
  for (gint i = 0; i < count; ++i)
  {
    if (GMenuModel* section = g_menu_model_get_item_link(model, i, G_MENU_LINK_SECTION))
    {
      CollectTopLevelGMenuItems(section, out, depth + 1);
      g_object_unref(section);
      continue;
    }

    gchar* raw_label = nullptr;
    bool const has_label =
        g_menu_model_get_item_attribute(model, i, G_MENU_ATTRIBUTE_LABEL, "s", &raw_label) != FALSE;
    std::string label_str = (has_label && raw_label) ? std::string(raw_label) : std::string();
    g_free(raw_label);

    if (label_str.empty())
      continue;

    GMenuTopItem item;
    item.label = std::move(label_str);
    item.submenu = g_menu_model_get_item_link(model, i, G_MENU_LINK_SUBMENU);

    gchar* raw_action = nullptr;
    if (g_menu_model_get_item_attribute(model, i, G_MENU_ATTRIBUTE_ACTION, "s", &raw_action) && raw_action)
      item.action = raw_action;
    g_free(raw_action);

    item.target = g_menu_model_get_item_attribute_value(model, i, G_MENU_ATTRIBUTE_TARGET, nullptr);
    out.push_back(std::move(item));
  }
}

void OnDbusmenuLeafActivate(GtkMenuItem*, gpointer user_data)
{
  auto* mi = DBUSMENU_MENUITEM(user_data);
  if (!mi)
    return;
  dbusmenu_menuitem_handle_event(mi,
                                 DBUSMENU_MENUITEM_EVENT_ACTIVATED,
                                 nullptr,
                                 gtk_get_current_event_time());
}

void UnrefGObjectNotify(gpointer data, GClosure*)
{
  if (data)
    g_object_unref(data);
}

GtkWidget* BuildDbusmenuGtkMenu(DbusmenuMenuitem* parent, int depth = 0);

void PopulateDbusmenuGtkMenu(GtkWidget* menu, DbusmenuMenuitem* parent, int depth)
{
  if (!menu || !parent || depth > MAX_MENU_DEPTH)
    return;

  for (GList* l = dbusmenu_menuitem_get_children(parent); l != nullptr; l = l->next)
  {
    auto* child = DBUSMENU_MENUITEM(l->data);
    if (!child)
      continue;

    if (!DbusmenuItemBoolProp(child, DBUSMENU_MENUITEM_PROP_VISIBLE, true))
      continue;

    gchar const* type = dbusmenu_menuitem_property_get(child, DBUSMENU_MENUITEM_PROP_TYPE);
    if (type && g_strcmp0(type, DBUSMENU_CLIENT_TYPES_SEPARATOR) == 0)
    {
      gtk_menu_shell_append(GTK_MENU_SHELL(menu), gtk_separator_menu_item_new());
      continue;
    }

    gchar const* label = dbusmenu_menuitem_property_get(child, DBUSMENU_MENUITEM_PROP_LABEL);
    if (!label)
      label = "";

    gchar const* toggle_type =
        dbusmenu_menuitem_property_get(child, DBUSMENU_MENUITEM_PROP_TOGGLE_TYPE);
    GtkWidget* gtk_item = nullptr;
    if (toggle_type &&
        (g_strcmp0(toggle_type, DBUSMENU_MENUITEM_TOGGLE_CHECK) == 0 ||
         g_strcmp0(toggle_type, DBUSMENU_MENUITEM_TOGGLE_RADIO) == 0))
    {
      gtk_item = gtk_check_menu_item_new_with_mnemonic(label);
      if (g_strcmp0(toggle_type, DBUSMENU_MENUITEM_TOGGLE_RADIO) == 0)
        gtk_check_menu_item_set_draw_as_radio(GTK_CHECK_MENU_ITEM(gtk_item), TRUE);

      gint const state =
          dbusmenu_menuitem_property_get_int(child, DBUSMENU_MENUITEM_PROP_TOGGLE_STATE);
      if (state == DBUSMENU_MENUITEM_TOGGLE_STATE_CHECKED)
        gtk_check_menu_item_set_active(GTK_CHECK_MENU_ITEM(gtk_item), TRUE);
      else if (state == DBUSMENU_MENUITEM_TOGGLE_STATE_UNKNOWN)
        gtk_check_menu_item_set_inconsistent(GTK_CHECK_MENU_ITEM(gtk_item), TRUE);
    }
    else
    {
      gtk_item = gtk_menu_item_new_with_mnemonic(label);
    }

    bool const enabled = DbusmenuItemBoolProp(child, DBUSMENU_MENUITEM_PROP_ENABLED, true);
    gtk_widget_set_sensitive(gtk_item, enabled ? TRUE : FALSE);

    gchar const* child_display =
        dbusmenu_menuitem_property_get(child, DBUSMENU_MENUITEM_PROP_CHILD_DISPLAY);
    bool const has_submenu =
        (dbusmenu_menuitem_get_children(child) != nullptr) ||
        (child_display && g_strcmp0(child_display, DBUSMENU_MENUITEM_CHILD_DISPLAY_SUBMENU) == 0);

    if (has_submenu && depth < MAX_MENU_DEPTH)
    {
      GtkWidget* sub = BuildDbusmenuGtkMenu(child, depth + 1);
      gtk_menu_item_set_submenu(GTK_MENU_ITEM(gtk_item), sub);
    }
    else
    {
      g_object_ref(child);
      g_signal_connect_data(gtk_item,
                            "activate",
                            G_CALLBACK(OnDbusmenuLeafActivate),
                            child,
                            UnrefGObjectNotify,
                            static_cast<GConnectFlags>(0));
    }

    gtk_menu_shell_append(GTK_MENU_SHELL(menu), gtk_item);
  }
}

GtkWidget* BuildDbusmenuGtkMenu(DbusmenuMenuitem* parent, int depth)
{
  GtkWidget* menu = gtk_menu_new();
  PopulateDbusmenuGtkMenu(menu, parent, depth);
  gtk_widget_show_all(menu);
  return menu;
}

void ActivateActionOnGroups(std::string const& full_action,
                            GVariant* target,
                            GDBusActionGroup* app_actions,
                            GDBusActionGroup* win_actions)
{
  if (full_action.empty())
    return;

  auto dot = full_action.find('.');
  if (dot == std::string::npos || dot + 1 >= full_action.size())
    return;

  std::string const prefix = full_action.substr(0, dot);
  std::string const name = full_action.substr(dot + 1);

  if (prefix == "app" && app_actions)
    g_action_group_activate_action(G_ACTION_GROUP(app_actions), name.c_str(), target);
  else if (prefix == "win" && win_actions)
    g_action_group_activate_action(G_ACTION_GROUP(win_actions), name.c_str(), target);
}

} // namespace

struct AppMenuBridge::Impl
{
  struct GtkEntryTarget
  {
    GMenuModel* submenu = nullptr;  // owned ref
    std::string action;
    GVariant* target = nullptr;     // owned ref

    GtkEntryTarget() = default;
    ~GtkEntryTarget()
    {
      if (submenu)
        g_object_unref(submenu);
      if (target)
        g_variant_unref(target);
    }

    GtkEntryTarget(GtkEntryTarget const&) = delete;
    GtkEntryTarget& operator=(GtkEntryTarget const&) = delete;

    GtkEntryTarget(GtkEntryTarget&& other) noexcept
      : submenu(other.submenu)
      , action(std::move(other.action))
      , target(other.target)
    {
      other.submenu = nullptr;
      other.target = nullptr;
    }

    GtkEntryTarget& operator=(GtkEntryTarget&& other) noexcept
    {
      if (this != &other)
      {
        if (submenu)
          g_object_unref(submenu);
        if (target)
          g_variant_unref(target);
        submenu = other.submenu;
        action = std::move(other.action);
        target = other.target;
        other.submenu = nullptr;
        other.target = nullptr;
      }
      return *this;
    }
  };

  struct WindowMenuState
  {
    Window wid = 0;

    // Path A: org_kde_kwin_appmenu / com.canonical.dbusmenu
    std::string dbusmenu_service;
    std::string dbusmenu_path;
    DbusmenuClient* dm_client = nullptr;
    gulong dm_root_changed_id = 0;
    gulong dm_layout_updated_id = 0;
    DbusmenuMenuitem* dm_root = nullptr;
    std::vector<std::pair<GObject*, gulong>> dm_item_signals;
    std::unordered_map<std::string, DbusmenuMenuitem*> dm_entry_items;

    // Path B: Native GTK3/GTK4 org.gtk.Menus + org.gtk.Actions
    bool gtk_probe_in_flight = false;
    std::string gtk_probed_app_id;
    std::string gtk_bus_name;
    std::string gtk_win_action_path;
    GDBusMenuModel* gtk_menubar = nullptr;
    gulong gtk_menubar_changed_id = 0;
    GDBusMenuModel* gtk_appmenu = nullptr;
    gulong gtk_appmenu_changed_id = 0;
    GDBusActionGroup* gtk_app_actions = nullptr;
    GDBusActionGroup* gtk_win_actions = nullptr;
    std::unordered_map<std::string, GtkEntryTarget> gtk_entry_targets;

    // Published indicator entries for this window
    indicator::Indicator::Entries entries;

    void ClearDbusmenuWatchedItems()
    {
      for (auto const& kv : dm_item_signals)
      {
        if (kv.first && kv.second != 0 && g_signal_handler_is_connected(kv.first, kv.second))
          g_signal_handler_disconnect(kv.first, kv.second);
        if (kv.first)
          g_object_unref(kv.first);
      }
      dm_item_signals.clear();

      if (dm_root)
      {
        g_object_unref(dm_root);
        dm_root = nullptr;
      }
    }

    void ClearDbusmenuEntryItems()
    {
      for (auto const& kv : dm_entry_items)
      {
        if (kv.second)
          g_object_unref(kv.second);
      }
      dm_entry_items.clear();
    }

    void ClearDbusmenu()
    {
      ClearDbusmenuWatchedItems();
      ClearDbusmenuEntryItems();

      if (dm_client)
      {
        if (dm_root_changed_id != 0 && g_signal_handler_is_connected(dm_client, dm_root_changed_id))
          g_signal_handler_disconnect(dm_client, dm_root_changed_id);
        if (dm_layout_updated_id != 0 && g_signal_handler_is_connected(dm_client, dm_layout_updated_id))
          g_signal_handler_disconnect(dm_client, dm_layout_updated_id);
        g_object_unref(dm_client);
        dm_client = nullptr;
      }
      dm_root_changed_id = 0;
      dm_layout_updated_id = 0;
      dbusmenu_service.clear();
      dbusmenu_path.clear();
    }

    void ClearGtkMenu()
    {
      gtk_entry_targets.clear();

      if (gtk_menubar)
      {
        if (gtk_menubar_changed_id != 0 &&
            g_signal_handler_is_connected(gtk_menubar, gtk_menubar_changed_id))
        {
          g_signal_handler_disconnect(gtk_menubar, gtk_menubar_changed_id);
        }
        g_object_unref(gtk_menubar);
        gtk_menubar = nullptr;
      }
      gtk_menubar_changed_id = 0;

      if (gtk_appmenu)
      {
        if (gtk_appmenu_changed_id != 0 &&
            g_signal_handler_is_connected(gtk_appmenu, gtk_appmenu_changed_id))
        {
          g_signal_handler_disconnect(gtk_appmenu, gtk_appmenu_changed_id);
        }
        g_object_unref(gtk_appmenu);
        gtk_appmenu = nullptr;
      }
      gtk_appmenu_changed_id = 0;

      if (gtk_app_actions)
      {
        g_object_unref(gtk_app_actions);
        gtk_app_actions = nullptr;
      }
      if (gtk_win_actions)
      {
        g_object_unref(gtk_win_actions);
        gtk_win_actions = nullptr;
      }

      gtk_probe_in_flight = false;
      gtk_probed_app_id.clear();
      gtk_bus_name.clear();
      gtk_win_action_path.clear();
    }

    void ClearAll()
    {
      ClearDbusmenu();
      ClearGtkMenu();
      entries.clear();
    }

    ~WindowMenuState()
    {
      ClearAll();
    }
  };

  struct SignalWindowCtx
  {
    Impl* impl;
    Window wid;
  };

  Impl(indicator::Indicators::Ptr const& indicators, WaylandWindowManager& wm)
    : indicators_(indicators)
    , wm_(wm)
    , cancellable_(g_cancellable_new())
    , alive_(std::make_shared<bool>(true))
  {
    GError* err = nullptr;
    session_bus_ = g_bus_get_sync(G_BUS_TYPE_SESSION, nullptr, &err);
    if (!session_bus_)
    {
      LOG_WARN(logger) << "Session D-Bus unavailable for Wayland AppMenuBridge: "
                       << (err ? err->message : "unknown error");
      if (err)
        g_error_free(err);
    }

    EnsureAppmenuIndicator();

    if (indicators_)
    {
      connections_.Add(indicators_->on_object_added.connect(
          [this](indicator::Indicator::Ptr const& ind) {
            if (ind && ind->IsAppmenu())
              AttachAppmenuIndicator(std::static_pointer_cast<indicator::AppmenuIndicator>(ind));
          }));

      connections_.Add(indicators_->on_object_removed.connect(
          [this](indicator::Indicator::Ptr const& ind) {
            if (ind && ind == appmenu_)
            {
              appmenu_connections_.Clear();
              appmenu_.reset();
            }
          }));
    }

    connections_.Add(wm_.window_mapped.connect(
        [this](Window wid) { RefreshWindow(wid); }));

    connections_.Add(wm_.window_unmapped.connect(
        [this](Window wid) { RemoveWindow(wid); }));

    connections_.Add(wm_.window_appmenu_changed.connect(
        [this](Window wid, std::string const&, std::string const&) { RefreshWindow(wid); }));

    connections_.Add(wm_.window_app_id_changed.connect(
        [this](Window wid, std::string const&) { RefreshWindow(wid); }));

    connections_.Add(wm_.window_focus_changed.connect(
        [this](Window wid) { OnWindowFocusChanged(wid); }));

    // Sync any windows already mapped at startup.
    for (Window wid : wm_.GetWindowsInStackingOrder())
      RefreshWindow(wid);
  }

  ~Impl()
  {
    *alive_ = false;

    if (cancellable_)
    {
      g_cancellable_cancel(cancellable_);
      g_object_unref(cancellable_);
      cancellable_ = nullptr;
    }

    if (sync_idle_id_ != 0)
    {
      g_source_remove(sync_idle_id_);
      sync_idle_id_ = 0;
    }

    if (popup_idle_id_ != 0)
    {
      g_source_remove(popup_idle_id_);
      popup_idle_id_ = 0;
    }

    DismissActivePopup();

    connections_.Clear();
    appmenu_connections_.Clear();

    windows_.clear();

    if (appmenu_)
      SyncAppmenuNow();

    if (local_appmenu_ && indicators_ && appmenu_ == local_appmenu_)
      indicators_->on_object_removed.emit(local_appmenu_);

    appmenu_.reset();
    local_appmenu_.reset();

    if (session_bus_)
    {
      g_object_unref(session_bus_);
      session_bus_ = nullptr;
    }
  }

  void EnsureAppmenuIndicator()
  {
    if (!indicators_)
      return;

    for (auto const& ind : indicators_->GetIndicators())
    {
      if (ind && ind->IsAppmenu())
      {
        AttachAppmenuIndicator(std::static_pointer_cast<indicator::AppmenuIndicator>(ind));
        return;
      }
    }

    // Fallback when Indicators has no AppmenuIndicator yet: create one and publish via signal.
    local_appmenu_ = std::make_shared<indicator::AppmenuIndicator>(APPMENU_INDICATOR_NAME);
    AttachAppmenuIndicator(local_appmenu_);
    indicators_->on_object_added.emit(local_appmenu_);
  }

  void AttachAppmenuIndicator(indicator::AppmenuIndicator::Ptr const& ind)
  {
    if (!ind || ind == appmenu_)
      return;

    appmenu_connections_.Clear();
    appmenu_ = ind;

    appmenu_connections_.Add(appmenu_->updated.connect([this]() {
      if (syncing_)
        return;
      if (HasMissingPublishedEntries())
        ScheduleSync();
    }));

    ScheduleSync();
  }

  bool HasMissingPublishedEntries() const
  {
    if (!appmenu_)
      return false;

    for (auto const& kv : windows_)
    {
      for (auto const& entry : kv.second->entries)
      {
        if (!appmenu_->GetEntry(entry->id()))
          return true;
      }
    }
    return false;
  }

  void ScheduleSync()
  {
    if (sync_idle_id_ != 0)
      return;

    sync_idle_id_ = g_idle_add(
        [](gpointer data) -> gboolean {
          auto* self = static_cast<Impl*>(data);
          self->sync_idle_id_ = 0;
          self->SyncAppmenuNow();
          return G_SOURCE_REMOVE;
        },
        this);
  }

  void SyncAppmenuNow()
  {
    if (!appmenu_)
      return;

    indicator::Indicator::Entries merged;

    // Preserve any non-Wayland entries (e.g., X11 appmenu entries from unity-panel-service)
    // for windows not owned by this Wayland bridge.
    for (auto const& existing : appmenu_->GetEntries())
    {
      if (!existing)
        continue;
      if (IsWaylandEntryId(existing->id()))
        continue;
      auto it = windows_.find(static_cast<Window>(existing->parent_window()));
      if (it != windows_.end() && !it->second->entries.empty())
        continue;
      merged.push_back(existing);
    }

    for (auto const& kv : windows_)
    {
      for (auto const& entry : kv.second->entries)
        merged.push_back(entry);
    }

    syncing_ = true;
    appmenu_->Sync(merged);
    syncing_ = false;
  }

  WindowMenuState& GetOrCreateWindow(Window wid)
  {
    auto it = windows_.find(wid);
    if (it != windows_.end())
      return *it->second;

    auto state = std::make_unique<WindowMenuState>();
    state->wid = wid;
    auto& ref = *state;
    windows_.emplace(wid, std::move(state));
    return ref;
  }

  void RemoveWindow(Window wid)
  {
    auto it = windows_.find(wid);
    if (it == windows_.end())
      return;

    bool const had_entries = !it->second->entries.empty();
    windows_.erase(it);
    if (had_entries)
      ScheduleSync();
  }

  void OnWindowFocusChanged(Window wid)
  {
    if (wid == 0)
      return;

    auto it = windows_.find(wid);
    if (it == windows_.end())
    {
      RefreshWindow(wid);
      return;
    }

    auto& state = *it->second;
    if (state.dm_client || !state.entries.empty() || state.gtk_probe_in_flight)
      return;

    // Retry Path B probe on focus if the app exported its D-Bus name after mapping.
    std::string service, path;
    if (wm_.GetWindowAppMenu(wid, service, path) &&
        g_dbus_is_name(service.c_str()) && g_variant_is_object_path(path.c_str()))
    {
      RefreshWindow(wid);
      return;
    }

    std::string const app_id = wm_.GetWindowAppId(wid);
    if (!app_id.empty() && g_dbus_is_name(app_id.c_str()) && !state.gtk_menubar && !state.gtk_appmenu)
    {
      state.gtk_probed_app_id = app_id;
      StartGtkProbe(wid, app_id);
    }
  }

  void RefreshWindow(Window wid)
  {
    if (wid == 0)
      return;

    auto& state = GetOrCreateWindow(wid);

    // Path A: org_kde_kwin_appmenu / com.canonical.dbusmenu
    std::string service, path;
    if (wm_.GetWindowAppMenu(wid, service, path) &&
        g_dbus_is_name(service.c_str()) && g_variant_is_object_path(path.c_str()))
    {
      state.ClearGtkMenu();

      if (state.dbusmenu_service != service || state.dbusmenu_path != path || !state.dm_client)
      {
        state.ClearDbusmenu();
        state.entries.clear();
        ScheduleSync();
        state.dbusmenu_service = service;
        state.dbusmenu_path = path;

        state.dm_client = dbusmenu_client_new(service.c_str(), path.c_str());
        if (state.dm_client)
        {
          state.dm_root_changed_id = g_signal_connect_data(
              state.dm_client,
              DBUSMENU_CLIENT_SIGNAL_ROOT_CHANGED,
              G_CALLBACK(OnDbusmenuRootChanged),
              new SignalWindowCtx{this, wid},
              [](gpointer data, GClosure*) { delete static_cast<SignalWindowCtx*>(data); },
              static_cast<GConnectFlags>(0));

          state.dm_layout_updated_id = g_signal_connect_data(
              state.dm_client,
              DBUSMENU_CLIENT_SIGNAL_LAYOUT_UPDATED,
              G_CALLBACK(OnDbusmenuLayoutUpdated),
              new SignalWindowCtx{this, wid},
              [](gpointer data, GClosure*) { delete static_cast<SignalWindowCtx*>(data); },
              static_cast<GConnectFlags>(0));

          RebuildDbusmenuEntries(wid);
        }
      }
      return;
    }

    // No dbusmenu exported; tear down Path A if previously active.
    if (state.dm_client || !state.dbusmenu_service.empty())
    {
      state.ClearDbusmenu();
      state.entries.clear();
      ScheduleSync();
    }

    // Path B: Native GTK3/GTK4 org.gtk.Menus + org.gtk.Actions
    std::string const app_id = wm_.GetWindowAppId(wid);
    if (app_id.empty())
    {
      if (state.gtk_menubar || state.gtk_appmenu || !state.entries.empty())
      {
        state.ClearGtkMenu();
        state.entries.clear();
        ScheduleSync();
      }
      return;
    }

    if (state.gtk_probed_app_id != app_id)
    {
      state.ClearGtkMenu();
      state.entries.clear();
      ScheduleSync();
      state.gtk_probed_app_id = app_id;
      StartGtkProbe(wid, app_id);
    }
  }

  // ---- Path A: libdbusmenu-glib ----

  static void OnDbusmenuRootChanged(DbusmenuClient*, DbusmenuMenuitem*, gpointer user_data)
  {
    auto* ctx = static_cast<SignalWindowCtx*>(user_data);
    ctx->impl->RebuildDbusmenuEntries(ctx->wid);
  }

  static void OnDbusmenuLayoutUpdated(DbusmenuClient*, gpointer user_data)
  {
    auto* ctx = static_cast<SignalWindowCtx*>(user_data);
    ctx->impl->RebuildDbusmenuEntries(ctx->wid);
  }

  static void OnDbusmenuChildChanged(DbusmenuMenuitem*, DbusmenuMenuitem*, gpointer user_data)
  {
    auto* ctx = static_cast<SignalWindowCtx*>(user_data);
    ctx->impl->RebuildDbusmenuEntries(ctx->wid);
  }

  static void OnDbusmenuChildAdded(DbusmenuMenuitem*, DbusmenuMenuitem*, guint, gpointer user_data)
  {
    auto* ctx = static_cast<SignalWindowCtx*>(user_data);
    ctx->impl->RebuildDbusmenuEntries(ctx->wid);
  }

  static void OnDbusmenuChildMoved(DbusmenuMenuitem*, DbusmenuMenuitem*, guint, guint, gpointer user_data)
  {
    auto* ctx = static_cast<SignalWindowCtx*>(user_data);
    ctx->impl->RebuildDbusmenuEntries(ctx->wid);
  }

  static void OnDbusmenuPropertyChanged(DbusmenuMenuitem*, gchar*, GVariant*, gpointer user_data)
  {
    auto* ctx = static_cast<SignalWindowCtx*>(user_data);
    ctx->impl->RebuildDbusmenuEntries(ctx->wid);
  }

  void WatchDbusmenuItemSignal(WindowMenuState& state,
                               GObject* obj,
                               char const* sig_name,
                               GCallback cb)
  {
    if (!obj)
      return;

    g_object_ref(obj);
    gulong const id = g_signal_connect_data(
        obj,
        sig_name,
        cb,
        new SignalWindowCtx{this, state.wid},
        [](gpointer data, GClosure*) { delete static_cast<SignalWindowCtx*>(data); },
        static_cast<GConnectFlags>(0));
    state.dm_item_signals.emplace_back(obj, id);
  }

  void RebuildDbusmenuEntries(Window wid)
  {
    auto it = windows_.find(wid);
    if (it == windows_.end())
      return;

    auto& state = *it->second;
    if (!state.dm_client)
      return;

    state.ClearDbusmenuWatchedItems();
    state.ClearDbusmenuEntryItems();
    state.entries.clear();

    DbusmenuMenuitem* root = dbusmenu_client_get_root(state.dm_client);
    if (!root)
    {
      ScheduleSync();
      return;
    }

    state.dm_root = DBUSMENU_MENUITEM(g_object_ref(root));
    WatchDbusmenuItemSignal(state, G_OBJECT(root), DBUSMENU_MENUITEM_SIGNAL_CHILD_ADDED,
                            G_CALLBACK(OnDbusmenuChildAdded));
    WatchDbusmenuItemSignal(state, G_OBJECT(root), DBUSMENU_MENUITEM_SIGNAL_CHILD_REMOVED,
                            G_CALLBACK(OnDbusmenuChildChanged));
    WatchDbusmenuItemSignal(state, G_OBJECT(root), DBUSMENU_MENUITEM_SIGNAL_CHILD_MOVED,
                            G_CALLBACK(OnDbusmenuChildMoved));

    int priority = 0;
    for (GList* l = dbusmenu_menuitem_get_children(root); l != nullptr; l = l->next)
    {
      auto* item = DBUSMENU_MENUITEM(l->data);
      if (!item)
        continue;

      WatchDbusmenuItemSignal(state, G_OBJECT(item), DBUSMENU_MENUITEM_SIGNAL_PROPERTY_CHANGED,
                              G_CALLBACK(OnDbusmenuPropertyChanged));

      gchar const* type = dbusmenu_menuitem_property_get(item, DBUSMENU_MENUITEM_PROP_TYPE);
      if (type && g_strcmp0(type, DBUSMENU_CLIENT_TYPES_SEPARATOR) == 0)
        continue;

      gchar const* raw_label = dbusmenu_menuitem_property_get(item, DBUSMENU_MENUITEM_PROP_LABEL);
      if (!raw_label || raw_label[0] == '\0')
        continue;

      bool const visible = DbusmenuItemBoolProp(item, DBUSMENU_MENUITEM_PROP_VISIBLE, true);
      bool const enabled = DbusmenuItemBoolProp(item, DBUSMENU_MENUITEM_PROP_ENABLED, true);

      std::string const entry_id = std::string(AppMenuBridge::ENTRY_ID_PREFIX) +
                                   std::to_string(wid) + ":dm:" +
                                   std::to_string(dbusmenu_menuitem_get_id(item));

      auto entry = std::make_shared<indicator::Entry>(
          entry_id,
          "wayland-dbusmenu",
          static_cast<uint32_t>(wid),
          std::string(raw_label),
          enabled,
          visible,
          0,
          "",
          false,
          false,
          priority++);

      std::weak_ptr<indicator::Entry> weak_entry = entry;
      entry->on_show_menu.connect(
          [this, alive = std::weak_ptr<bool>(alive_), wid, weak_entry](std::string const& eid, unsigned, int x, int y, unsigned) {
            auto guard = alive.lock();
            if (guard && *guard)
              ScheduleShowMenu(wid, eid, weak_entry, x, y);
          });

      state.dm_entry_items[entry_id] = DBUSMENU_MENUITEM(g_object_ref(item));
      state.entries.push_back(entry);
    }

    ScheduleSync();
  }

  // ---- Path B: Native GTK3/GTK4 org.gtk.Menus + org.gtk.Actions ----

  struct GtkProbeCtx
  {
    Impl* impl;
    std::weak_ptr<bool> alive;
    Window wid;
    std::string app_id;
  };

  static std::string NormalizeAppToken(std::string const& raw)
  {
    std::string out;
    out.reserve(raw.size());
    for (unsigned char c : raw)
    {
      if (std::isalnum(c))
        out.push_back(static_cast<char>(std::tolower(c)));
    }
    return out;
  }

  void StartGtkProbe(Window wid, std::string const& app_id)
  {
    if (!session_bus_ || app_id.empty())
      return;

    auto it = windows_.find(wid);
    if (it == windows_.end())
      return;

    it->second->gtk_probe_in_flight = true;

    if (g_dbus_is_name(app_id.c_str()) && app_id.find('.') != std::string::npos)
    {
      auto* ctx = new GtkProbeCtx{this, alive_, wid, app_id};
      g_dbus_connection_call(
          session_bus_,
          "org.freedesktop.DBus",
          "/org/freedesktop/DBus",
          "org.freedesktop.DBus",
          "NameHasOwner",
          g_variant_new("(s)", app_id.c_str()),
          G_VARIANT_TYPE("(b)"),
          G_DBUS_CALL_FLAGS_NONE,
          1000,
          cancellable_,
          OnNameHasOwnerReply,
          ctx);
    }
    else
    {
      // Classic GTK 3 apps set xdg_toplevel.app_id to g_get_prgname() (e.g.
      // "gedit", "nautilus", "globalmenu-demo") while exporting org.gtk.Menus
      // under their reverse-DNS GApplication bus name (e.g. "org.gnome.gedit").
      auto* ctx = new GtkProbeCtx{this, alive_, wid, app_id};
      g_dbus_connection_call(
          session_bus_,
          "org.freedesktop.DBus",
          "/org/freedesktop/DBus",
          "org.freedesktop.DBus",
          "ListNames",
          nullptr,
          G_VARIANT_TYPE("(as)"),
          G_DBUS_CALL_FLAGS_NONE,
          1000,
          cancellable_,
          OnListNamesReply,
          ctx);
    }
  }

  static void OnListNamesReply(GObject* source, GAsyncResult* res, gpointer user_data)
  {
    std::unique_ptr<GtkProbeCtx> ctx(static_cast<GtkProbeCtx*>(user_data));

    GError* err = nullptr;
    GVariant* reply = g_dbus_connection_call_finish(G_DBUS_CONNECTION(source), res, &err);
    if (err)
      g_error_free(err);

    std::string matched_bus;
    if (reply)
    {
      std::string const target = NormalizeAppToken(ctx->app_id);
      GVariantIter* iter = nullptr;
      g_variant_get(reply, "(as)", &iter);
      gchar const* name = nullptr;
      while (iter && g_variant_iter_loop(iter, "&s", &name))
      {
        if (!name || name[0] == ':')
          continue;
        std::string s(name);
        auto dot = s.rfind('.');
        if (dot == std::string::npos || dot + 1 >= s.size())
          continue;
        if (s.rfind("org.freedesktop.", 0) == 0 ||
            s.rfind("org.gtk.", 0) == 0 ||
            s.rfind("ca.desrt.", 0) == 0 ||
            s.rfind("com.canonical.Unity", 0) == 0 ||
            s.rfind("org.ayatana.", 0) == 0)
          continue;
        std::string const leaf = NormalizeAppToken(s.substr(dot + 1));
        if (!target.empty() && leaf == target)
        {
          matched_bus = std::move(s);
          break;
        }
      }
      if (iter)
        g_variant_iter_free(iter);
      g_variant_unref(reply);
    }

    auto alive = ctx->alive.lock();
    if (!alive || !*alive)
      return;

    if (!matched_bus.empty())
      ctx->impl->FinishGtkProbe(ctx->wid, ctx->app_id, matched_bus, true);
    else
      ctx->impl->FinishGtkProbe(ctx->wid, ctx->app_id, ctx->app_id, false);
  }

  static void OnNameHasOwnerReply(GObject* source, GAsyncResult* res, gpointer user_data)
  {
    std::unique_ptr<GtkProbeCtx> ctx(static_cast<GtkProbeCtx*>(user_data));

    GError* err = nullptr;
    GVariant* reply = g_dbus_connection_call_finish(G_DBUS_CONNECTION(source), res, &err);
    if (err)
      g_error_free(err);

    bool has_owner = false;
    if (reply)
    {
      gboolean owned = FALSE;
      g_variant_get(reply, "(b)", &owned);
      has_owner = (owned != FALSE);
      g_variant_unref(reply);
    }

    auto alive = ctx->alive.lock();
    if (!alive || !*alive)
      return;

    ctx->impl->FinishGtkProbe(ctx->wid, ctx->app_id, ctx->app_id, has_owner);
  }

  static void OnGtkMenuItemsChanged(GMenuModel*, gint, gint, gint, gpointer user_data)
  {
    auto* ctx = static_cast<SignalWindowCtx*>(user_data);
    ctx->impl->RebuildGtkMenuEntries(ctx->wid);
  }

  struct GtkWindowIntrospectCtx
  {
    Impl* impl;
    std::weak_ptr<bool> alive;
    Window wid;
    std::string probed_app_id;
    std::string bus_name;
    std::string base_path;
  };

  static void OnGtkWindowIntrospectReply(GObject* source, GAsyncResult* res, gpointer user_data)
  {
    std::unique_ptr<GtkWindowIntrospectCtx> ctx(static_cast<GtkWindowIntrospectCtx*>(user_data));

    GError* err = nullptr;
    GVariant* reply = g_dbus_connection_call_finish(G_DBUS_CONNECTION(source), res, &err);
    if (err)
      g_error_free(err);

    std::vector<unsigned long> ids;
    if (reply)
    {
      gchar const* xml = nullptr;
      g_variant_get(reply, "(&s)", &xml);
      ids = ParseWindowIdsFromIntrospectXml(xml);
      g_variant_unref(reply);
    }

    auto alive = ctx->alive.lock();
    if (!alive || !*alive)
      return;

    ctx->impl->FinishGtkWindowIntrospect(
        ctx->wid, ctx->probed_app_id, ctx->bus_name, ctx->base_path, ids);
  }

  void FinishGtkWindowIntrospect(Window wid,
                                 std::string const& probed_app_id,
                                 std::string const& bus_name,
                                 std::string const& base_path,
                                 std::vector<unsigned long> const& ids)
  {
    if (!session_bus_ || ids.empty())
      return;

    auto it = windows_.find(wid);
    if (it == windows_.end())
      return;

    auto& state = *it->second;
    if (state.dm_client || state.gtk_probed_app_id != probed_app_id || state.gtk_bus_name != bus_name)
      return;

    // 0-based ordinal of wid among currently tracked GTK windows sharing bus_name (ordered by wid).
    std::size_t ordinal = 0;
    for (auto const& kv : windows_)
    {
      auto const& other = *kv.second;
      if (!other.dm_client && other.gtk_bus_name == bus_name && other.wid < wid)
        ++ordinal;
    }

    unsigned long const chosen_id = (ordinal < ids.size()) ? ids[ordinal] : ids.back();
    std::string const chosen_path = base_path + "/window/" + std::to_string(chosen_id);
    if (chosen_path == state.gtk_win_action_path)
      return;

    if (state.gtk_win_actions)
    {
      g_object_unref(state.gtk_win_actions);
      state.gtk_win_actions = nullptr;
    }

    state.gtk_win_action_path = chosen_path;
    state.gtk_win_actions =
        g_dbus_action_group_get(session_bus_, bus_name.c_str(), chosen_path.c_str());
  }

  void FinishGtkProbe(Window wid,
                      std::string const& probed_app_id,
                      std::string const& bus_name,
                      bool has_owner)
  {
    auto it = windows_.find(wid);
    if (it == windows_.end())
      return;

    auto& state = *it->second;

    // Window switched to dbusmenu or changed app_id while probe was in flight.
    if (state.dm_client || state.gtk_probed_app_id != probed_app_id)
      return;

    state.gtk_probe_in_flight = false;
    if (!has_owner || !session_bus_ || bus_name.empty())
      return;

    std::string const base_path = AppIdToObjectPath(bus_name);
    std::string const menubar_path = base_path + "/menus/menubar";
    std::string const appmenu_path = base_path + "/menus/appmenu";
    std::string const win_action_path = base_path + "/window/1";

    state.gtk_bus_name = bus_name;
    state.gtk_win_action_path = win_action_path;
    state.gtk_menubar = g_dbus_menu_model_get(session_bus_, bus_name.c_str(), menubar_path.c_str());
    state.gtk_appmenu = g_dbus_menu_model_get(session_bus_, bus_name.c_str(), appmenu_path.c_str());
    state.gtk_app_actions = g_dbus_action_group_get(session_bus_, bus_name.c_str(), base_path.c_str());
    state.gtk_win_actions = g_dbus_action_group_get(session_bus_, bus_name.c_str(), win_action_path.c_str());

    // Asynchronously discover the exact /window/<id> action group for multi-window GTK apps,
    // while keeping /window/1 attached immediately as a working fallback.
    auto* introspect_ctx = new GtkWindowIntrospectCtx{
        this, alive_, wid, probed_app_id, bus_name, base_path};
    std::string const window_parent_path = base_path + "/window";
    g_dbus_connection_call(
        session_bus_,
        bus_name.c_str(),
        window_parent_path.c_str(),
        "org.freedesktop.DBus.Introspectable",
        "Introspect",
        nullptr,
        G_VARIANT_TYPE("(s)"),
        G_DBUS_CALL_FLAGS_NONE,
        1000,
        cancellable_,
        OnGtkWindowIntrospectReply,
        introspect_ctx);

    if (state.gtk_menubar)
    {
      state.gtk_menubar_changed_id = g_signal_connect_data(
          state.gtk_menubar,
          "items-changed",
          G_CALLBACK(OnGtkMenuItemsChanged),
          new SignalWindowCtx{this, wid},
          [](gpointer data, GClosure*) { delete static_cast<SignalWindowCtx*>(data); },
          static_cast<GConnectFlags>(0));
    }

    if (state.gtk_appmenu)
    {
      state.gtk_appmenu_changed_id = g_signal_connect_data(
          state.gtk_appmenu,
          "items-changed",
          G_CALLBACK(OnGtkMenuItemsChanged),
          new SignalWindowCtx{this, wid},
          [](gpointer data, GClosure*) { delete static_cast<SignalWindowCtx*>(data); },
          static_cast<GConnectFlags>(0));
    }

    // Calling g_menu_model_get_n_items() kicks off GDBusMenuModel's async org.gtk.Menus.Start().
    RebuildGtkMenuEntries(wid);
  }

  void RebuildGtkMenuEntries(Window wid)
  {
    auto it = windows_.find(wid);
    if (it == windows_.end())
      return;

    auto& state = *it->second;
    if (state.dm_client)
      return;

    state.gtk_entry_targets.clear();
    state.entries.clear();

    std::vector<GMenuTopItem> top_items;
    if (state.gtk_menubar)
      CollectTopLevelGMenuItems(G_MENU_MODEL(state.gtk_menubar), top_items);

    // Trigger appmenu subscription even if menubar is empty; fall back to appmenu if no menubar.
    gint const appmenu_count =
        state.gtk_appmenu ? g_menu_model_get_n_items(G_MENU_MODEL(state.gtk_appmenu)) : 0;

    if (top_items.empty() && state.gtk_appmenu && appmenu_count > 0)
    {
      std::string app_label = wm_.GetWindowName(wid);
      if (app_label.empty())
        app_label = FallbackLabelFromAppId(state.gtk_probed_app_id);

      GMenuTopItem item;
      item.label = std::move(app_label);
      item.submenu = G_MENU_MODEL(g_object_ref(state.gtk_appmenu));
      top_items.push_back(std::move(item));
    }

    int priority = 0;
    for (std::size_t idx = 0; idx < top_items.size(); ++idx)
    {
      auto& item = top_items[idx];
      std::string const entry_id = std::string(AppMenuBridge::ENTRY_ID_PREFIX) +
                                   std::to_string(wid) + ":gtk:" +
                                   std::to_string(idx);

      auto entry = std::make_shared<indicator::Entry>(
          entry_id,
          "wayland-gtkmenu",
          static_cast<uint32_t>(wid),
          item.label,
          true,
          true,
          0,
          "",
          false,
          false,
          priority++);

      std::weak_ptr<indicator::Entry> weak_entry = entry;
      entry->on_show_menu.connect(
          [this, alive = std::weak_ptr<bool>(alive_), wid, weak_entry](std::string const& eid, unsigned, int x, int y, unsigned) {
            auto guard = alive.lock();
            if (guard && *guard)
              ScheduleShowMenu(wid, eid, weak_entry, x, y);
          });

      GtkEntryTarget target;
      if (item.submenu)
        target.submenu = G_MENU_MODEL(g_object_ref(item.submenu));
      target.action = item.action;
      if (item.target)
        target.target = g_variant_ref(item.target);

      state.gtk_entry_targets.emplace(entry_id, std::move(target));
      state.entries.push_back(entry);
    }

    ScheduleSync();
  }

  // ---- GTK 3 Popup Menu Presentation ----

  struct PopupIdleCtx
  {
    Impl* impl;
    std::weak_ptr<bool> alive;
    Window wid;
    std::string entry_id;
    std::weak_ptr<indicator::Entry> entry;
    int x;
    int y;
  };

  void ScheduleShowMenu(Window wid,
                        std::string const& entry_id,
                        std::weak_ptr<indicator::Entry> const& entry,
                        int x,
                        int y)
  {
    if (popup_idle_id_ != 0)
    {
      g_source_remove(popup_idle_id_);
      popup_idle_id_ = 0;
    }

    auto* ctx = new PopupIdleCtx{this, alive_, wid, entry_id, entry, x, y};
    popup_idle_id_ = g_idle_add_full(
        G_PRIORITY_DEFAULT,
        [](gpointer data) -> gboolean {
          auto* c = static_cast<PopupIdleCtx*>(data);
          auto alive = c->alive.lock();
          if (alive && *alive)
          {
            c->impl->popup_idle_id_ = 0;
            c->impl->ShowMenuNow(c->wid, c->entry_id, c->entry, c->x, c->y);
          }
          return G_SOURCE_REMOVE;
        },
        ctx,
        [](gpointer data) { delete static_cast<PopupIdleCtx*>(data); });
  }

  struct AboutToShowCtx
  {
    Impl* impl;
    std::weak_ptr<bool> alive;
    DbusmenuMenuitem* top_item;  // owned ref
    std::weak_ptr<indicator::Entry> entry;
    int x;
    int y;

    ~AboutToShowCtx()
    {
      if (top_item)
        g_object_unref(top_item);
    }
  };

  static void OnDbusmenuAboutToShow(DbusmenuMenuitem* mi, gpointer user_data)
  {
    std::unique_ptr<AboutToShowCtx> ctx(static_cast<AboutToShowCtx*>(user_data));
    auto alive = ctx->alive.lock();
    if (!alive || !*alive)
      return;

    DbusmenuMenuitem* item = mi ? mi : ctx->top_item;
    if (!item)
      return;

    if (dbusmenu_menuitem_get_children(item) == nullptr)
    {
      dbusmenu_menuitem_handle_event(item,
                                     DBUSMENU_MENUITEM_EVENT_ACTIVATED,
                                     nullptr,
                                     gtk_get_current_event_time());
      if (auto e = ctx->entry.lock())
        e->set_active(false);
      return;
    }

    GtkWidget* menu = BuildDbusmenuGtkMenu(item, 0);
    dbusmenu_menuitem_handle_event(item,
                                   DBUSMENU_MENUITEM_EVENT_OPENED,
                                   nullptr,
                                   gtk_get_current_event_time());
    ctx->impl->PresentGtkMenu(menu, ctx->entry, item, ctx->x, ctx->y);
  }

  void ShowMenuNow(Window wid,
                   std::string const& entry_id,
                   std::weak_ptr<indicator::Entry> const& weak_entry,
                   int x,
                   int y)
  {
    DismissActivePopup();

    auto it = windows_.find(wid);
    if (it == windows_.end())
    {
      if (auto e = weak_entry.lock())
        e->set_active(false);
      return;
    }

    auto& state = *it->second;

    // Path A: dbusmenu
    auto dm_it = state.dm_entry_items.find(entry_id);
    if (dm_it != state.dm_entry_items.end() && dm_it->second)
    {
      DbusmenuMenuitem* top_item = DBUSMENU_MENUITEM(g_object_ref(dm_it->second));
      auto* ctx = new AboutToShowCtx{this, alive_, top_item, weak_entry, x, y};
      dbusmenu_menuitem_send_about_to_show(top_item, OnDbusmenuAboutToShow, ctx);
      return;
    }

    // Path B: org.gtk.Menus
    auto gtk_it = state.gtk_entry_targets.find(entry_id);
    if (gtk_it != state.gtk_entry_targets.end())
    {
      auto const& target = gtk_it->second;
      if (target.submenu)
      {
        GtkWidget* menu = gtk_menu_new_from_model(target.submenu);
        if (state.gtk_app_actions)
          gtk_widget_insert_action_group(menu, "app", G_ACTION_GROUP(state.gtk_app_actions));
        if (state.gtk_win_actions)
          gtk_widget_insert_action_group(menu, "win", G_ACTION_GROUP(state.gtk_win_actions));
        gtk_widget_show_all(menu);
        PresentGtkMenu(menu, weak_entry, nullptr, x, y);
        return;
      }

      if (!target.action.empty())
      {
        ActivateActionOnGroups(target.action,
                               target.target,
                               state.gtk_app_actions,
                               state.gtk_win_actions);
      }
    }

    if (auto e = weak_entry.lock())
      e->set_active(false);
  }

  struct PopupDeactivateCtx
  {
    Impl* impl;
    std::weak_ptr<bool> alive;
    std::weak_ptr<indicator::Entry> entry;
    DbusmenuMenuitem* dm_top_item;  // owned ref if non-null
    GtkWidget* menu;

    ~PopupDeactivateCtx()
    {
      if (dm_top_item)
        g_object_unref(dm_top_item);
    }
  };

  void PresentGtkMenu(GtkWidget* menu,
                      std::weak_ptr<indicator::Entry> const& weak_entry,
                      DbusmenuMenuitem* dm_top_item,
                      int x,
                      int y)
  {
    if (!menu)
      return;

    DismissActivePopup();

    g_object_ref_sink(menu);
    active_popup_menu_ = menu;
    active_popup_entry_ = weak_entry;

    if (auto e = weak_entry.lock())
      e->set_active(true);

    auto* ctx = new PopupDeactivateCtx{
        this,
        alive_,
        weak_entry,
        dm_top_item ? DBUSMENU_MENUITEM(g_object_ref(dm_top_item)) : nullptr,
        menu};

    active_popup_deactivate_id_ = g_signal_connect_data(
        menu,
        "deactivate",
        G_CALLBACK(OnPopupMenuDeactivate),
        ctx,
        [](gpointer data, GClosure*) { delete static_cast<PopupDeactivateCtx*>(data); },
        static_cast<GConnectFlags>(0));

    GdkWindow* root_win = gdk_get_default_root_window();
    if (root_win)
    {
      GdkRectangle anchor{x, y, 1, 1};
      gtk_menu_popup_at_rect(GTK_MENU(menu),
                             root_win,
                             &anchor,
                             GDK_GRAVITY_NORTH_WEST,
                             GDK_GRAVITY_NORTH_WEST,
                             nullptr);
    }
    else
    {
      DismissActivePopup();
    }
  }

  static void OnPopupMenuDeactivate(GtkMenuShell*, gpointer user_data)
  {
    auto* ctx = static_cast<PopupDeactivateCtx*>(user_data);
    if (ctx->dm_top_item)
    {
      dbusmenu_menuitem_handle_event(ctx->dm_top_item,
                                     DBUSMENU_MENUITEM_EVENT_CLOSED,
                                     nullptr,
                                     gtk_get_current_event_time());
    }

    if (auto e = ctx->entry.lock())
      e->set_active(false);

    auto alive = ctx->alive.lock();
    if (!alive || !*alive)
      return;

    if (ctx->impl->active_popup_menu_ == ctx->menu)
    {
      GtkWidget* menu_to_destroy = ctx->impl->active_popup_menu_;
      ctx->impl->active_popup_menu_ = nullptr;
      ctx->impl->active_popup_deactivate_id_ = 0;
      ctx->impl->active_popup_entry_.reset();

      // Defer destruction to idle so leaf menu-item "activate" signals run first.
      g_idle_add(
          [](gpointer data) -> gboolean {
            GtkWidget* w = GTK_WIDGET(data);
            gtk_widget_destroy(w);
            g_object_unref(w);
            return G_SOURCE_REMOVE;
          },
          menu_to_destroy);
    }
  }

  void DismissActivePopup()
  {
    if (auto e = active_popup_entry_.lock())
      e->set_active(false);
    active_popup_entry_.reset();

    if (active_popup_menu_)
    {
      GtkWidget* menu = active_popup_menu_;
      gulong const sig_id = active_popup_deactivate_id_;
      active_popup_menu_ = nullptr;
      active_popup_deactivate_id_ = 0;

      if (sig_id != 0 && g_signal_handler_is_connected(menu, sig_id))
        g_signal_handler_disconnect(menu, sig_id);

      gtk_menu_popdown(GTK_MENU(menu));
      gtk_widget_destroy(menu);
      g_object_unref(menu);
    }
  }

  indicator::Indicators::Ptr indicators_;
  indicator::AppmenuIndicator::Ptr appmenu_;
  indicator::AppmenuIndicator::Ptr local_appmenu_;
  WaylandWindowManager& wm_;
  GDBusConnection* session_bus_ = nullptr;
  GCancellable* cancellable_ = nullptr;
  std::shared_ptr<bool> alive_;
  connection::Manager connections_;
  connection::Manager appmenu_connections_;
  std::unordered_map<Window, std::unique_ptr<WindowMenuState>> windows_;
  GtkWidget* active_popup_menu_ = nullptr;
  gulong active_popup_deactivate_id_ = 0;
  std::weak_ptr<indicator::Entry> active_popup_entry_;
  guint sync_idle_id_ = 0;
  guint popup_idle_id_ = 0;
  bool syncing_ = false;
};

AppMenuBridge::AppMenuBridge(indicator::Indicators::Ptr const& indicators,
                             WaylandWindowManager& wm)
  : impl_(std::make_unique<Impl>(indicators, wm))
{}

AppMenuBridge::~AppMenuBridge() = default;

} // namespace wayland
} // namespace unity
