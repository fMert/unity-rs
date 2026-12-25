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

#ifndef UNITYSHARED_WAYLAND_APPMENU_BRIDGE_H
#define UNITYSHARED_WAYLAND_APPMENU_BRIDGE_H

#include <cstdint>
#include <memory>
#include <sigc++/trackable.h>

#include <UnityCore/Indicators.h>

namespace unity
{

class WaylandWindowManager;

namespace wayland
{

// Bridges native Wayland application menus into Unity 7's AppmenuIndicator:
// - Path A: org_kde_kwin_appmenu / com.canonical.dbusmenu via libdbusmenu-glib
// - Path B: Native GTK3/GTK4 Wayland apps exporting org.gtk.Menus + org.gtk.Actions
class AppMenuBridge : public sigc::trackable
{
public:
  using Ptr = std::shared_ptr<AppMenuBridge>;

  static constexpr char const* ENTRY_ID_PREFIX = "wayland-appmenu:";

  AppMenuBridge(indicator::Indicators::Ptr const& indicators,
                WaylandWindowManager& wm);
  ~AppMenuBridge();

  AppMenuBridge(AppMenuBridge const&) = delete;
  AppMenuBridge& operator=(AppMenuBridge const&) = delete;

private:
  struct Impl;
  std::unique_ptr<Impl> impl_;
};

} // namespace wayland
} // namespace unity

#endif // UNITYSHARED_WAYLAND_APPMENU_BRIDGE_H
