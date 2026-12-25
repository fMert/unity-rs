// -*- Mode: C++; indent-tabs-mode: nil; tab-width: 2 -*-
/*
 * Copyright (C) 2026 Unity-RS Contributors
 *
 * This program is free software: you can redistribute it and/or modify it
 * under the terms of the GNU General Public License version 3, as published
 * by the Free Software Foundation.
 *
 * This program is distributed in the hope that it will be useful, but
 * WITHOUT ANY WARRANTY; without even the implied warranties of
 * MERCHANTABILITY, SATISFACTORY QUALITY or FITNESS FOR A PARTICULAR
 * PURPOSE.  See the GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * version 3 along with this program.  If not, see
 * <http://www.gnu.org/licenses/>
 */

#include <cstdlib>
#include <ios>
#include <memory>
#include <unistd.h>

#include <gtk/gtk.h>

#include <Nux/Nux.h>
#include <Nux/NuxTimerTickSource.h>
#include <Nux/WindowThread.h>
#include <NuxCore/AnimationController.h>
#include <NuxCore/Logger.h>
#include <NuxGraphics/GraphicsEngine.h>
#include <UnityCore/DBusIndicators.h>

#include "dash/DashController.h"
#include "launcher/FavoriteStoreGSettings.h"
#include "launcher/LauncherController.h"
#include "panel/PanelController.h"
#include "unity-shared/ApplicationManager.h"
#include "unity-shared/BGHash.h"
#include "unity-shared/BackgroundEffectHelper.h"
#include "unity-shared/DashStyle.h"
#include "unity-shared/FontSettings.h"
#include "unity-shared/InputMonitor.h"
#include "unity-shared/KeyGrabber.h"
#include "unity-shared/MenuManager.h"
#include "unity-shared/PanelStyle.h"
#include "unity-shared/ThumbnailGenerator.h"
#include "unity-shared/UnitySettings.h"
#include "unity-shared/WaylandWindowManager.h"
#include "unity-shared/WindowManager.h"

#include <X11/Xlib.h>

using namespace unity;

namespace
{
DECLARE_LOGGER(logger, "unity.wayland.shell");

int display_width = 0;
int display_height = 0;
gboolean no_window_decorations = FALSE;
int autoquit_ms = -1;

GOptionEntry entries[] =
{
  {"width", 'w', 0, G_OPTION_ARG_INT, &display_width, "Display width", nullptr},
  {"height", 'h', 0, G_OPTION_ARG_INT, &display_height, "Display height", nullptr},
  {"no-window-decorations", 'd', 0, G_OPTION_ARG_NONE, &no_window_decorations, "Disables the window decorations", nullptr},
  {"autoquit-ms", 0, 0, G_OPTION_ARG_INT, &autoquit_ms, "Cleanly exit main loop after N milliseconds", "MS"},
  {nullptr}
};

int WaylandX11ErrorHandler(Display* dpy, XErrorEvent* ev)
{
  char err_buf[256] = {0};
  if (dpy && ev)
    XGetErrorText(dpy, ev->error_code, err_buf, sizeof(err_buf));

  LOG_WARN(logger) << "Ignored non-fatal X11 error: " << err_buf
                   << " (request=" << (ev ? static_cast<int>(ev->request_code) : 0)
                   << ", minor=" << (ev ? static_cast<int>(ev->minor_code) : 0)
                   << ", resource=0x" << std::hex << (ev ? ev->resourceid : 0) << std::dec << ")";
  return 0;
}

struct WaylandDndManager : XdndManager
{
  int Monitor() const override { return 0; }
};

struct WaylandKeyGrabber : key::Grabber
{
  CompAction::Vector& GetActions() override { return noActions(); }
  uint32_t AddAction(CompAction const&) override { return 0; }
  bool RemoveAction(CompAction const&) override { return false; }
  bool RemoveAction(uint32_t) override { return false; }
};

class UnityWaylandShell
{
public:
  static void InitWindowThread(nux::NThread*, void* init_data)
  {
    auto* self = static_cast<UnityWaylandShell*>(init_data);
    self->Init();
  }

  void Init()
  {
    // Ensure WaylandWindowManager and WaylandApplicationManager singletons are live.
    (void)WindowManager::Default();
    (void)ApplicationManager::Default();

    auto xdnd_manager = std::make_shared<WaylandDndManager>();
    auto edge_barriers = std::make_shared<ui::EdgeBarrierController>();
    auto indicators = std::make_shared<indicator::DBusIndicators>();
    auto key_grabber = std::make_shared<WaylandKeyGrabber>();
    auto menu_manager = std::make_shared<menu::Manager>(indicators, key_grabber);

    launcher_controller = std::make_shared<launcher::Controller>(xdnd_manager, edge_barriers);
    panel_controller = std::make_shared<panel::Controller>(menu_manager, edge_barriers);
    dash_controller = std::make_shared<dash::Controller>();
  }

  void Shutdown()
  {
    dash_controller.reset();
    panel_controller.reset();
    launcher_controller.reset();
  }

  launcher::Controller::Ptr launcher_controller;
  panel::Controller::Ptr panel_controller;
  dash::Controller::Ptr dash_controller;
};

} // namespace

int main(int argc, char** argv)
{
  // Force GTK3 onto X11 (XWayland) before gtk_init / option parsing so GDK
  // matches Nux's XWayland display and gdk_x11_* calls never abort.
  setenv("GDK_BACKEND", "x11", 1);

  // Install a non-fatal X11 error handler early so benign XWayland / non-embedded
  // window errors cannot abort the shell.
  XSetErrorHandler(WaylandX11ErrorHandler);

  nux::NuxInitialize(0);
  nux::logging::configure_logging(::getenv("UNITY_LOG_SEVERITY"));

  GError* error = nullptr;
  GOptionContext* context = g_option_context_new("- Unity Wayland Shell");
  g_option_context_add_main_entries(context, entries, GETTEXT_PACKAGE);
  g_option_context_add_group(context, gtk_get_option_group(TRUE));
  g_option_context_parse(context, &argc, &argv, &error);
  g_option_context_free(context);
  if (error != nullptr)
  {
    g_printerr("Option parsing failed: %s\n", error->message);
    g_error_free(error);
    return 1;
  }

  gtk_init(&argc, &argv);

  // Re-install our non-fatal X11 error handler after gtk_init, since GDK
  // installs its own aborting X error handler when opening the display.
  XSetErrorHandler(WaylandX11ErrorHandler);

  // Pseudo-singletons expected by Unity shell controllers and views.
  unity::Settings settings;
  unity::input::Monitor input_monitor;
  BGHash bghash;
  FontSettings font_settings;

  settings.is_standalone = true;

  dash::Style dash_style;
  panel::Style panel_style;
  unity::ThumbnailGenerator thumbnail_generator;

  internal::FavoriteStoreGSettings favorite_store;
  BackgroundEffectHelper::blur_type = BLUR_NONE;

  // Default shell geometry to the Wayland compositor's reported output size
  // unless explicitly overridden via --width / --height.
  nux::Geometry const screen_geo = unity::WindowManager::Default().GetScreenGeometry();
  if (display_width <= 0)
    display_width = (screen_geo.width > 0) ? screen_geo.width : 1280;
  if (display_height <= 0)
    display_height = (screen_geo.height > 0) ? screen_geo.height : 800;

  // Reserve Unity 7's exact top panel & left launcher work area in unity-wayland
  // so Wayland and XWayland applications tile, clamp, and maximize cleanly beside them.
  if (auto* wwm = dynamic_cast<unity::WaylandWindowManager*>(&unity::WindowManager::Default()))
  {
    int const panel_h = panel_style.PanelHeight(0) > 0 ? panel_style.PanelHeight(0) : 28;
    int const launcher_w = 64;
    if (display_width > launcher_w && display_height > panel_h)
      wwm->SetWorkArea(nux::Geometry(launcher_w, panel_h, display_width - launcher_w, display_height - panel_h));
  }

  // Use heap allocation matching StandaloneUnity.cpp so Nux's WindowThread
  // teardown does not race with controller destructors on exit.
  auto* shell_runner = new UnityWaylandShell();
  nux::WindowThread* wt = nux::CreateNuxWindow(
      "unity-wayland-shell",
      display_width,
      display_height,
      no_window_decorations ? nux::WINDOWSTYLE_NOBORDER : nux::WINDOWSTYLE_NORMAL,
      nullptr,
      false,
      &UnityWaylandShell::InitWindowThread,
      shell_runner);

  if (!wt)
  {
    g_printerr("Failed to create Nux window thread for unity-wayland-shell\n");
    return 1;
  }

  // Ensure our non-fatal handler remains installed after Nux opens its X11 display.
  XSetErrorHandler(WaylandX11ErrorHandler);

  nux::NuxTimerTickSource tick_source;
  nux::animation::AnimationController animation_controller(tick_source);

  struct AutoQuitState
  {
    nux::WindowThread* thread;
    guint source_id;
  } autoquit{wt, 0};

  if (autoquit_ms >= 0)
  {
    autoquit.source_id = g_timeout_add(
        static_cast<guint>(autoquit_ms),
        [](gpointer data) -> gboolean {
          auto* st = static_cast<AutoQuitState*>(data);
          st->source_id = 0;
          st->thread->ExitMainLoop();
          return G_SOURCE_REMOVE;
        },
        &autoquit);
  }

  wt->Run(nullptr);

  if (autoquit.source_id != 0)
    g_source_remove(autoquit.source_id);

  // Cleanly exit before Nux's static GL/X11 teardown race when quitting via --autoquit-ms.
  if (autoquit_ms >= 0)
    _exit(0);

  delete wt;
  return 0;
}
