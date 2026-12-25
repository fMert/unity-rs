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

#include <algorithm>
#include <cmath>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <fcntl.h>
#include <ios>
#include <memory>
#include <string>
#include <sys/stat.h>
#include <unordered_set>
#include <unistd.h>
#include <vector>

#include <gtk/gtk.h>

#include <Nux/Nux.h>
#include <Nux/HLayout.h>
#include <Nux/NuxTimerTickSource.h>
#include <Nux/PaintLayer.h>
#include <Nux/View.h>
#include <Nux/WindowCompositor.h>
#include <Nux/WindowThread.h>
#include <NuxCore/AnimationController.h>
#include <NuxCore/Logger.h>
#include <NuxGraphics/GraphicsEngine.h>
#include <UnityCore/DBusIndicators.h>
#include <UnityCore/GLibSignal.h>
#include <UnityCore/GLibWrapper.h>
#include <UnityCore/GnomeSessionManager.h>

#include "dash/DashController.h"
#include "hud/HudController.h"
#include "launcher/FavoriteStoreGSettings.h"
#include "launcher/LauncherController.h"
#include "launcher/SwitcherController.h"
#include "launcher/SwitcherView.h"
#include "panel/PanelController.h"
#include "shortcuts/BaseWindowRaiserImp.h"
#include "shortcuts/CompizShortcutModeller.h"
#include "shortcuts/ShortcutController.h"
#include "shortcuts/ShortcutHintPrivate.h"
#include "shutdown/SessionController.h"
#include "shutdown/SessionDBusManager.h"
#include "services/panel-service-private.h"
#include "unity-shared/ApplicationManager.h"
#include "unity-shared/BGHash.h"
#include "unity-shared/BackgroundEffectHelper.h"
#include "unity-shared/CairoTexture.h"
#include "unity-shared/DashStyle.h"
#include "unity-shared/DecorationStyle.h"
#include "unity-shared/FontSettings.h"
#include "unity-shared/InputMonitor.h"
#include "unity-shared/KeyGrabber.h"
#include "unity-shared/MenuManager.h"
#include "unity-shared/PanelStyle.h"
#include "unity-shared/ThumbnailGenerator.h"
#include "unity-shared/UBusMessages.h"
#include "unity-shared/UBusWrapper.h"
#include "unity-shared/UScreen.h"
#include "unity-shared/UnitySettings.h"
#include "unity-shared/WaylandAppMenuBridge.h"
#include "unity-shared/WaylandWindowManager.h"
#include "unity-shared/WindowManager.h"

#include <X11/Xlib.h>
#include <X11/keysym.h>

using namespace unity;

namespace
{
DECLARE_LOGGER(logger, "unity.wayland.shell");

int display_width = 0;
int display_height = 0;
bool explicit_window_size = false;
gboolean no_window_decorations = FALSE;
int autoquit_ms = -1;
nux::Geometry last_workarea;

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

std::string ExtractOverlayIdentity(GVariant* data)
{
  if (!data || !g_variant_is_of_type(data, G_VARIANT_TYPE(UBUS_OVERLAY_FORMAT_STRING)))
    return "";

  unity::glib::String overlay_identity;
  gboolean can_maximise = FALSE;
  gint32 overlay_monitor = 0;
  int width = 0;
  int height = 0;
  g_variant_get(data, UBUS_OVERLAY_FORMAT_STRING,
                &overlay_identity, &can_maximise, &overlay_monitor, &width, &height);
  return overlay_identity.Str();
}

void UpdateWorkArea(nux::Geometry const& screen_geo, int monitor = 0)
{
  auto* wwm = dynamic_cast<unity::WaylandWindowManager*>(&unity::WindowManager::Default());
  if (!wwm || screen_geo.width <= 0 || screen_geo.height <= 0)
    return;

  auto& panel_style = panel::Style::Instance();
  auto& settings = unity::Settings::Instance();
  int const panel_h = panel_style.PanelHeight(monitor) > 0 ? panel_style.PanelHeight(monitor) : 28;
  int const launcher_sz = settings.LauncherSize(monitor) > 0 ? settings.LauncherSize(monitor) : 64;

  nux::Geometry rect;
  if (settings.launcher_position() == unity::LauncherPosition::BOTTOM)
  {
    if (screen_geo.height <= panel_h + launcher_sz)
      return;
    rect = nux::Geometry(screen_geo.x, screen_geo.y + panel_h,
                         screen_geo.width, screen_geo.height - panel_h - launcher_sz);
  }
  else
  {
    if (screen_geo.width <= launcher_sz || screen_geo.height <= panel_h)
      return;
    rect = nux::Geometry(screen_geo.x + launcher_sz, screen_geo.y + panel_h,
                         screen_geo.width - launcher_sz, screen_geo.height - panel_h);
  }

  if (rect != last_workarea)
  {
    last_workarea = rect;
    wwm->SetWorkArea(rect);
  }
}

std::string ResolveWallpaperPath(GSettings* bg_settings)
{
  if (!bg_settings)
    return "";

  glib::String raw_uri(g_settings_get_string(bg_settings, "picture-uri"));
  std::string uri = raw_uri.Str();
  if (uri.empty() || uri == "none")
    return "";

  std::string path;
  if (uri.compare(0, 7, "file://") == 0)
  {
    glib::String decoded(g_filename_from_uri(uri.c_str(), nullptr, nullptr));
    path = decoded.Str();
  }
  else
  {
    path = uri;
  }

  if (path.empty() ||
      !g_file_test(path.c_str(), G_FILE_TEST_IS_REGULAR) ||
      ::access(path.c_str(), R_OK) != 0)
  {
    return "";
  }

  return path;
}

std::unique_ptr<nux::CairoGraphics> RenderWallpaperCairo(std::string const& path, int width, int height)
{
  if (path.empty() || width <= 0 || height <= 0)
    return nullptr;

  int img_w = 0;
  int img_h = 0;
  int target_w = width;
  int target_h = height;
  if (gdk_pixbuf_get_file_info(path.c_str(), &img_w, &img_h) && img_w > 0 && img_h > 0)
  {
    double const scale = std::max(static_cast<double>(width) / img_w,
                                  static_cast<double>(height) / img_h);
    target_w = std::max(width, static_cast<int>(std::ceil(img_w * scale)));
    target_h = std::max(height, static_cast<int>(std::ceil(img_h * scale)));
  }

  glib::Error error;
  glib::Object<GdkPixbuf> pixbuf(
      gdk_pixbuf_new_from_file_at_scale(path.c_str(), target_w, target_h, FALSE, &error));
  if (!pixbuf)
  {
    if (error)
    {
      LOG_WARN(logger) << "Failed to load wallpaper '" << path << "': " << error.Message();
    }
    return nullptr;
  }

  int const pw = gdk_pixbuf_get_width(pixbuf);
  int const ph = gdk_pixbuf_get_height(pixbuf);
  auto cg = std::make_unique<nux::CairoGraphics>(CAIRO_FORMAT_ARGB32, width, height);
  cairo_t* cr = cg->GetInternalContext();
  gdk_cairo_set_source_pixbuf(cr, pixbuf, (width - pw) / 2.0, (height - ph) / 2.0);
  cairo_paint(cr);
  return cg;
}

std::unique_ptr<nux::CairoGraphics> RenderAubergineGradientCairo(int width, int height)
{
  int const w = std::max(1, width);
  int const h = std::max(1, height);

  auto cg = std::make_unique<nux::CairoGraphics>(CAIRO_FORMAT_ARGB32, w, h);
  cairo_t* cr = cg->GetInternalContext();

  // Authentic Unity 7 Ubuntu Aubergine radial gradient (#5e2750 -> #2c001e -> #1a0011).
  double const cx = w * 0.56;
  double const cy = h * 0.42;
  double const radius = std::hypot(static_cast<double>(w), static_cast<double>(h)) * 0.72;
  cairo_pattern_t* pat = cairo_pattern_create_radial(cx, cy, 0.0, cx, cy, radius);
  cairo_pattern_add_color_stop_rgb(pat, 0.00, 0x5e / 255.0, 0x27 / 255.0, 0x50 / 255.0);
  cairo_pattern_add_color_stop_rgb(pat, 0.52, 0x2c / 255.0, 0x00 / 255.0, 0x1e / 255.0);
  cairo_pattern_add_color_stop_rgb(pat, 1.00, 0x1a / 255.0, 0x00 / 255.0, 0x11 / 255.0);
  cairo_set_source(cr, pat);
  cairo_paint(cr);
  cairo_pattern_destroy(pat);

  return cg;
}

uint32_t ReadLe32(uint8_t const* p)
{
  return static_cast<uint32_t>(p[0]) |
         (static_cast<uint32_t>(p[1]) << 8) |
         (static_cast<uint32_t>(p[2]) << 16) |
         (static_cast<uint32_t>(p[3]) << 24);
}

bool ReadExactFd(int fd, uint8_t* dst, std::size_t count)
{
  std::size_t offset = 0;
  while (offset < count)
  {
    ssize_t const n = ::read(fd, dst + offset, count - offset);
    if (n <= 0)
      return false;
    offset += static_cast<std::size_t>(n);
  }
  return true;
}

class WaylandIndicators : public indicator::DBusIndicators
{
public:
  WaylandIndicators()
  {
    EnsureAppmenuIndicator();
    on_object_removed.connect([this](indicator::Indicator::Ptr const& ind) {
      if (ind && ind->IsAppmenu())
        ScheduleEnsureAppmenu();
    });
  }

  ~WaylandIndicators() override
  {
    if (ensure_idle_id_ != 0)
    {
      g_source_remove(ensure_idle_id_);
      ensure_idle_id_ = 0;
    }
  }

  void EnsureAppmenuIndicator()
  {
    if (!GetIndicator(APPMENU_INDICATOR_NAME))
      AddIndicator(APPMENU_INDICATOR_NAME);
  }

protected:
  void OnEntryShowMenu(std::string const& entry_id, unsigned int xid, int x, int y, unsigned int button) override
  {
    if (IsWaylandAppMenuEntry(entry_id))
    {
      on_entry_show_menu.emit(entry_id, xid, x, y, button);
      return;
    }
    DBusIndicators::OnEntryShowMenu(entry_id, xid, x, y, button);
  }

  void OnEntrySecondaryActivate(std::string const& entry_id) override
  {
    if (IsWaylandAppMenuEntry(entry_id))
      return;
    DBusIndicators::OnEntrySecondaryActivate(entry_id);
  }

  void OnEntryScroll(std::string const& entry_id, int delta) override
  {
    if (IsWaylandAppMenuEntry(entry_id))
      return;
    DBusIndicators::OnEntryScroll(entry_id, delta);
  }

private:
  static bool IsWaylandAppMenuEntry(std::string const& entry_id)
  {
    std::size_t const prefix_len = std::strlen(wayland::AppMenuBridge::ENTRY_ID_PREFIX);
    return entry_id.compare(0, prefix_len, wayland::AppMenuBridge::ENTRY_ID_PREFIX) == 0;
  }

  void ScheduleEnsureAppmenu()
  {
    if (ensure_idle_id_ != 0)
      return;
    ensure_idle_id_ = g_idle_add(
        [](gpointer data) -> gboolean {
          auto* self = static_cast<WaylandIndicators*>(data);
          self->ensure_idle_id_ = 0;
          self->EnsureAppmenuIndicator();
          return G_SOURCE_REMOVE;
        },
        this);
  }

  guint ensure_idle_id_ = 0;
};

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

class DesktopBackgroundView : public nux::View
{
public:
  DesktopBackgroundView()
    : nux::View(NUX_TRACKER_LOCATION)
  {}

  void SetWallpaperTexture(BaseTexturePtr const& tex)
  {
    wallpaper_texture_ = tex;
    QueueDraw();
  }

  void SetShowLiveBackdrop(bool show_live)
  {
    if (show_live_backdrop_ != show_live)
    {
      show_live_backdrop_ = show_live;
      QueueDraw();
    }
  }

protected:
  void Draw(nux::GraphicsEngine& gfx_context, bool /*force_draw*/) override
  {
    nux::Geometry const& geo = GetGeometry();
    if (show_live_backdrop_)
    {
      if (auto* display = nux::GetGraphicsDisplay())
      {
        if (auto* gpu_device = display->GetGpuDevice())
        {
          if (gpu_device->backup_texture0_.IsValid())
          {
            nux::TexCoordXForm texxform;
            texxform.flip_v_coord = true;
            gfx_context.QRP_1Tex(geo.x, geo.y, geo.width, geo.height,
                                 gpu_device->backup_texture0_, texxform,
                                 nux::color::White);
            return;
          }
        }
      }
    }

    if (wallpaper_texture_.IsValid())
    {
      nux::TexCoordXForm texxform;
      gfx_context.QRP_1Tex(geo.x, geo.y, geo.width, geo.height,
                           wallpaper_texture_->GetDeviceTexture(), texxform,
                           nux::color::White);
    }
    else
    {
      gfx_context.QRP_Color(geo.x, geo.y, geo.width, geo.height,
                            nux::Color(0x2c / 255.0f, 0.0f, 0x1e / 255.0f, 1.0f));
    }
  }

  void DrawContent(nux::GraphicsEngine&, bool) override {}

private:
  BaseTexturePtr wallpaper_texture_;
  bool show_live_backdrop_ = false;
};

// Use Unity's original hint categories, translated descriptions, timer and view.
// The nested shell has no running Compiz plugins to query for key labels.
void LoadShortcutLabels(shortcut::Model::Ptr const& model)
{
  namespace format = shortcut::impl;
  using Type = shortcut::OptionType;
  auto* source = g_settings_schema_source_get_default();
  if (!source || !model)
    return;
  for (auto const& category : model->hints())
  {
    for (auto const& hint : category.second)
    {
      auto type = hint->type();
      if (type != Type::COMPIZ_MOUSE && type != Type::COMPIZ_KEY && type != Type::COMPIZ_METAKEY)
        continue;
      std::string key = hint->arg2();
      std::replace(key.begin(), key.end(), '_', '-');
      auto* schema = g_settings_schema_source_lookup(source, ("org.compiz." + hint->arg1()).c_str(), TRUE);
      if (!schema)
        continue;
      if (g_settings_schema_has_key(schema, key.c_str()))
      {
        std::string path = "/org/compiz/profiles/unity/plugins/" + hint->arg1() + "/";
        glib::Object<GSettings> settings(g_settings_new_full(schema, nullptr, path.c_str()));
        std::string binding = glib::String(g_settings_get_string(settings, key.c_str())).Str();
        if (!binding.empty() && binding != "Disabled")
        {
          if (type == Type::COMPIZ_METAKEY && binding.find('>') != std::string::npos)
            binding = format::GetMetaKey(binding);
          auto label = type == Type::COMPIZ_MOUSE ?
            format::FixMouseShortcut(format::FixShortcutFormat(binding)) : format::GetTranslatableLabel(binding);
          hint->arg1 = format::ProperCase(label);
          hint->type = Type::HARDCODED;
        }
      }
      g_settings_schema_unref(schema);
    }
  }
}

struct ShortcutRaiser : shortcut::BaseWindowRaiserImp
{
  sigc::signal<void> raised;
  void Raise(nux::ObjectPtr<nux::BaseWindow> window) override
  {
    BaseWindowRaiserImp::Raise(window);
    raised.emit();
  }
};

class UnityWaylandShell : public sigc::trackable
{
public:
  ~UnityWaylandShell()
  {
    CancelBackdropRefresh();
  }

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

    BackgroundEffectHelper::monitor_rect_ = nux::Geometry(0, 0, display_width, display_height);

    bg_view_ = new DesktopBackgroundView();
    auto* bg_layout = new nux::HLayout(NUX_TRACKER_LOCATION);
    bg_layout->AddView(bg_view_, 1, nux::MINOR_POSITION_START, nux::MINOR_SIZE_FULL);
    if (auto* wt = nux::GetWindowThread())
      wt->SetLayout(bg_layout);

    ExportWindowButtons();
    decoration::Style::Get()->theme.changed.connect(
        sigc::hide(sigc::mem_fun(this, &UnityWaylandShell::ExportWindowButtons)));
    SetupBackdropSettings();
    UpdateBackdrop(display_width, display_height);
    RefreshBlurBackdrop();

    auto xdnd_manager = std::make_shared<WaylandDndManager>();
    auto edge_barriers = std::make_shared<ui::EdgeBarrierController>();
    auto indicators = std::make_shared<WaylandIndicators>();
    auto key_grabber = std::make_shared<WaylandKeyGrabber>();
    menu_manager = std::make_shared<menu::Manager>(indicators, key_grabber);

    launcher_controller = std::make_shared<launcher::Controller>(xdnd_manager, edge_barriers);
    panel_controller = std::make_shared<panel::Controller>(menu_manager, edge_barriers);
    dash_controller = std::make_shared<dash::Controller>();
    hud_controller = std::make_shared<hud::Controller>();

    auto modeller = std::make_shared<shortcut::CompizModeller>();
    LoadShortcutLabels(modeller->GetCurrentModel());
    auto raiser = std::make_shared<ShortcutRaiser>();
    raiser->raised.connect(sigc::mem_fun(this, &UnityWaylandShell::SyncShellRaised));
    shortcut_controller = std::make_shared<shortcut::Controller>(raiser, modeller);

    switcher_controller = std::make_shared<switcher::Controller>();
    launcher_controller->icon_added.connect(
        sigc::mem_fun(switcher_controller.get(), &switcher::Controller::AddIcon));
    launcher_controller->icon_removed.connect(
        sigc::mem_fun(switcher_controller.get(), &switcher::Controller::RemoveIcon));
    switcher_controller->ConnectToViewBuilt(
        sigc::mem_fun(this, &UnityWaylandShell::OnSwitcherViewBuilt));

    session_manager = std::make_shared<session::GnomeManager>();
    session_dbus_manager = std::make_shared<session::DBusManager>(session_manager);
    session_controller = std::make_shared<session::Controller>(session_manager);

    session_manager->logout_requested.connect(
        sigc::hide(sigc::mem_fun(this, &UnityWaylandShell::SyncShellRaised)));
    session_manager->reboot_requested.connect(
        sigc::hide(sigc::mem_fun(this, &UnityWaylandShell::SyncShellRaised)));
    session_manager->shutdown_requested.connect(
        sigc::hide(sigc::mem_fun(this, &UnityWaylandShell::SyncShellRaised)));
    session_manager->cancel_requested.connect(
        sigc::mem_fun(this, &UnityWaylandShell::SyncShellRaised));

    nux::GetWindowCompositor().sigHiddenViewWindow.connect(
        sigc::hide(sigc::mem_fun(this, &UnityWaylandShell::SyncShellRaised)));

    SyncHudOptions();
    if (launcher_controller && launcher_controller->options())
    {
      launcher_controller->options()->option_changed.connect(
          sigc::mem_fun(this, &UnityWaylandShell::SyncHudOptions));
    }

    if (auto* wwm = dynamic_cast<unity::WaylandWindowManager*>(&unity::WindowManager::Default()))
    {
      wwm->shell_action_requested.connect(
          sigc::mem_fun(this, &UnityWaylandShell::OnShellActionRequested));
      wwm->output_resized.connect(sigc::track_obj([this](int width, int height) {
        OnScreenChanged(0, {nux::Geometry(0, 0, width, height)});
      }, *this));
      wwm->backdrop_updated.connect(
          [this](int, int, uint32_t) { ScheduleBlurBackdropRefresh(); });
      wayland_appmenu_bridge =
          std::make_shared<unity::wayland::AppMenuBridge>(indicators, *wwm);
    }

    ubus_manager_.RegisterInterest(UBUS_OVERLAY_SHOWN, [this](GVariant* data) {
      std::string id = ExtractOverlayIdentity(data);
      active_overlays_.insert(id.empty() ? "overlay" : id);
      SyncShellRaised();
    });

    ubus_manager_.RegisterInterest(UBUS_OVERLAY_HIDDEN, [this](GVariant* data) {
      std::string id = ExtractOverlayIdentity(data);
      if (id.empty())
        active_overlays_.clear();
      else
        active_overlays_.erase(id);
      SyncShellRaised();
    });

    ubus_manager_.RegisterInterest(UBUS_SWITCHER_SHOWN, [this](GVariant*) {
      SyncShellRaised();
    });

    UScreen::GetDefault()->changed.connect(
        [this](int primary, std::vector<nux::Geometry> const& monitors) {
          OnScreenChanged(primary, monitors);
        });
    panel::Style::Instance().changed.connect(
        sigc::mem_fun(this, &UnityWaylandShell::RefreshWorkArea));
    Settings::Instance().launcher_position.changed.connect(
        sigc::hide(sigc::mem_fun(this, &UnityWaylandShell::RefreshWorkArea)));
    Settings::Instance().dpi_changed.connect(
        sigc::mem_fun(this, &UnityWaylandShell::RefreshWorkArea));

    RefreshWorkArea();
  }

  void Shutdown()
  {
    CancelBackdropRefresh();
    wayland_appmenu_bridge.reset();
    session_controller.reset();
    session_dbus_manager.reset();
    session_manager.reset();
    shortcut_controller.reset();
    switcher_controller.reset();
    hud_controller.reset();
    dash_controller.reset();
    panel_controller.reset();
    launcher_controller.reset();
  }

  unity::wayland::AppMenuBridge::Ptr wayland_appmenu_bridge;
  launcher::Controller::Ptr launcher_controller;
  panel::Controller::Ptr panel_controller;
  dash::Controller::Ptr dash_controller;
  hud::Controller::Ptr hud_controller;
  shortcut::Controller::Ptr shortcut_controller;
  std::shared_ptr<menu::Manager> menu_manager;
  switcher::Controller::Ptr switcher_controller;
  session::Manager::Ptr session_manager;
  session::DBusManager::Ptr session_dbus_manager;
  session::Controller::Ptr session_controller;

private:
  // Match DecorationsDataPool's GTK theme lookup. Each row contains close,
  // minimize and maximize as 24px premultiplied Cairo ARGB32 images.
  void ExportWindowButtons()
  {
    auto* path = std::getenv("UNITY_WAYLAND_BACKDROP");
    auto* wm = dynamic_cast<WaylandWindowManager*>(&WindowManager::Default());
    if (!path || !wm)
      return;
    using State = decoration::WidgetState;
    using Button = decoration::WindowButtonType;
    auto const& style = decoration::Style::Get();
    constexpr int side = 24;
    nux::CairoGraphics atlas(CAIRO_FORMAT_ARGB32, side * 3, side * 6);
    cairo_t* cr = atlas.GetInternalContext();
    int y = 0;
    for (auto state : {State::NORMAL, State::PRELIGHT, State::PRESSED,
                       State::BACKDROP, State::BACKDROP_PRELIGHT, State::BACKDROP_PRESSED})
    {
      int x = 0;
      for (auto button : {Button::CLOSE, Button::MINIMIZE, Button::MAXIMIZE})
      {
        auto file = style->WindowButtonFile(button, state);
        glib::Object<GdkPixbuf> icon(gdk_pixbuf_new_from_file_at_size(file.c_str(), side, side, nullptr));
        cairo_save(cr);
        cairo_translate(cr, x, y);
        if (icon)
        {
          gdk_cairo_set_source_pixbuf(cr, icon, 0, 0);
          cairo_paint(cr);
        }
        else
        {
          cairo_translate(cr, 2, 2);
          style->DrawWindowButton(button, state, cr, side - 4, side - 4);
        }
        cairo_restore(cr);
        x += side;
      }
      y += side;
    }
    auto* surface = atlas.GetSurface();
    cairo_surface_flush(surface);
    auto bytes = reinterpret_cast<char const*>(cairo_image_surface_get_data(surface));
    if (bytes && g_file_set_contents((std::string(path) + ".buttons").c_str(), bytes,
                                     cairo_image_surface_get_stride(surface) * y, nullptr))
      wm->ReloadButtons();
  }

  void SetupBackdropSettings()
  {
    GSettingsSchemaSource* source = g_settings_schema_source_get_default();
    if (!source)
      return;

    GSettingsSchema* schema =
        g_settings_schema_source_lookup(source, "org.gnome.desktop.background", TRUE);
    if (!schema)
      return;

    bool const has_picture_uri = g_settings_schema_has_key(schema, "picture-uri") != FALSE;
    g_settings_schema_unref(schema);
    if (!has_picture_uri)
      return;

    bg_settings_ = g_settings_new("org.gnome.desktop.background");
    bg_uri_changed_.Connect(bg_settings_, "changed::picture-uri",
                            [this](GSettings*, gchar const*) {
                              UpdateBackdrop(display_width, display_height);
                              if (auto* wt = nux::GetWindowThread())
                                wt->RequestRedraw();
                            });
  }

  void UpdateBackdrop(int width, int height)
  {
    int const w = std::max(1, width);
    int const h = std::max(1, height);

    std::unique_ptr<nux::CairoGraphics> cg;
    std::string const wallpaper_path = ResolveWallpaperPath(bg_settings_);
    if (!wallpaper_path.empty())
      cg = RenderWallpaperCairo(wallpaper_path, w, h);

    if (!cg)
      cg = RenderAubergineGradientCairo(w, h);

    BaseTexturePtr tex = cg ? texture_ptr_from_cairo_graphics(*cg) : BaseTexturePtr();
    if (tex.IsValid())
      backdrop_texture_ = tex;

    ApplyBackgroundPaintLayer();

    // Seed backup_texture0_ from the wallpaper/Aubergine backdrop before the compositor
    // writes $UNITY_WAYLAND_BACKDROP so Dash/Panel/Launcher blur is active from frame 1.
    if (cg)
    {
      // The compositor needs a clean background for the blur pass while
      // this shell's X11 window covers the live desktop.
      auto* path = std::getenv("UNITY_WAYLAND_BACKDROP");
      auto* wm = dynamic_cast<WaylandWindowManager*>(&WindowManager::Default());
      auto* surface = cg->GetSurface();
      cairo_surface_flush(surface);
      auto bytes = reinterpret_cast<char const*>(cairo_image_surface_get_data(surface));
      if (wm && path && bytes && g_file_set_contents((std::string(path) + ".wallpaper").c_str(),
          bytes, static_cast<gssize>(cairo_image_surface_get_stride(surface)) * h, nullptr))
        wm->ReloadWallpaper();
      if (!has_live_backdrop_)
        PopulateBlurBackdropFromCairo(*cg);
    }
  }

  void ApplyBackgroundPaintLayer()
  {
    if (bg_view_)
    {
      bg_view_->SetWallpaperTexture(backdrop_texture_);
      bg_view_->SetShowLiveBackdrop(shell_raised_ && has_live_backdrop_);
    }

    auto* wt = nux::GetWindowThread();
    if (shell_raised_ && has_live_backdrop_)
    {
      if (auto* display = nux::GetGraphicsDisplay())
      {
        if (auto* gpu_device = display->GetGpuDevice())
        {
          if (gpu_device->backup_texture0_.IsValid())
          {
            nux::TexCoordXForm texxform;
            texxform.flip_v_coord = true;
            nux::TextureLayer live_layer(
                gpu_device->backup_texture0_,
                texxform,
                nux::color::White,
                true);
            if (wt)
              wt->SetWindowBackgroundPaintLayer(&live_layer);
            else
              nux::GetWindowCompositor().SetBackgroundPaintLayer(&live_layer);
            return;
          }
        }
      }
    }

    if (backdrop_texture_.IsValid())
    {
      nux::TextureLayer backdrop_layer(
          backdrop_texture_->GetDeviceTexture(),
          nux::TexCoordXForm(),
          nux::color::White,
          true);
      if (wt)
        wt->SetWindowBackgroundPaintLayer(&backdrop_layer);
      else
        nux::GetWindowCompositor().SetBackgroundPaintLayer(&backdrop_layer);
    }
    else
    {
      nux::ColorLayer aubergine_backdrop(nux::Color(0x2c / 255.0f, 0.0f, 0x1e / 255.0f, 1.0f), true);
      if (wt)
        wt->SetWindowBackgroundPaintLayer(&aubergine_backdrop);
      else
        nux::GetWindowCompositor().SetBackgroundPaintLayer(&aubergine_backdrop);
    }
  }

  void PopulateBlurBackdropFromCairo(nux::CairoGraphics& cg)
  {
    cairo_surface_t* surface = cg.GetSurface();
    if (!surface)
      return;

    cairo_surface_flush(surface);
    int const w = cairo_image_surface_get_width(surface);
    int const h = cairo_image_surface_get_height(surface);
    int const stride = cairo_image_surface_get_stride(surface);
    unsigned char const* src = cairo_image_surface_get_data(surface);
    if (!src || w <= 0 || h <= 0 || stride < w * 4)
      return;

    std::size_t const total_bytes =
        static_cast<std::size_t>(w) * static_cast<std::size_t>(h) * 4u;
    backdrop_read_buf_.resize(total_bytes);

    // Convert Cairo ARGB32 (top-down) to OpenGL RGBA8 (bottom-up).
    for (int y = 0; y < h; ++y)
    {
      unsigned char const* srow = src + (h - 1 - y) * stride;
      uint8_t* drow = backdrop_read_buf_.data() +
                      static_cast<std::size_t>(y) * static_cast<std::size_t>(w) * 4u;
      for (int x = 0; x < w; ++x)
      {
        uint32_t px = 0;
        std::memcpy(&px, srow + x * 4, sizeof(px));
        drow[x * 4 + 0] = static_cast<uint8_t>((px >> 16) & 0xff);
        drow[x * 4 + 1] = static_cast<uint8_t>((px >> 8) & 0xff);
        drow[x * 4 + 2] = static_cast<uint8_t>(px & 0xff);
        drow[x * 4 + 3] = static_cast<uint8_t>((px >> 24) & 0xff);
      }
    }

    UploadRgbaToBackupTexture(w, h, backdrop_read_buf_.data());
  }

  bool UploadRgbaToBackupTexture(int w, int h, uint8_t const* pixels)
  {
    if (w <= 0 || h <= 0 || !pixels)
      return false;

    nux::GraphicsDisplay* display = nux::GetGraphicsDisplay();
    if (!display)
      return false;

    nux::GpuDevice* gpu_device = display->GetGpuDevice();
    if (!gpu_device)
      return false;

    display->MakeGLContextCurrent();

    if (!gpu_device->backup_texture0_.IsValid() ||
        gpu_device->backup_texture0_->GetWidth() != w ||
        gpu_device->backup_texture0_->GetHeight() != h)
    {
      gpu_device->backup_texture0_ = gpu_device->CreateSystemCapableDeviceTexture(
          w, h, 1, nux::BITFMT_R8G8B8A8, NUX_TRACKER_LOCATION);
    }

    auto const& tex = gpu_device->backup_texture0_;
    if (!tex.IsValid())
      return false;

    GLenum target = GL_TEXTURE_2D;
    nux::ObjectPtr<nux::IOpenGLSurface> surface = tex->GetSurfaceLevel(0);
    if (surface.IsValid())
      target = surface->GetSurfaceTarget();

    GLint prev_align = 4;
    glGetIntegerv(GL_UNPACK_ALIGNMENT, &prev_align);
    glPixelStorei(GL_UNPACK_ALIGNMENT, 4);
    GLint prev_texture = 0;
    glGetIntegerv(target == GL_TEXTURE_RECTANGLE ? GL_TEXTURE_BINDING_RECTANGLE : GL_TEXTURE_BINDING_2D, &prev_texture);
    glBindTexture(target, tex->GetOpenGLID());
    glTexSubImage2D(target, 0, 0, 0, w, h, GL_RGBA, GL_UNSIGNED_BYTE, pixels);
    glBindTexture(target, prev_texture);
    glPixelStorei(GL_UNPACK_ALIGNMENT, prev_align);

    BackgroundEffectHelper::ProcessDamage(nux::Geometry(0, 0, w, h));
    if (BackgroundEffectHelper::HasDirtyHelpers())
    {
      if (auto* wt = nux::GetWindowThread())
        wt->RequestRedraw();
    }
    return true;
  }

  void RefreshBlurBackdrop()
  {
    const char* path = std::getenv("UNITY_WAYLAND_BACKDROP");
    if (!path || path[0] == '\0')
      return;

    int const fd = ::open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0)
      return;

    struct stat st{};
    if (::fstat(fd, &st) < 0 || st.st_size < 16)
    {
      ::close(fd);
      return;
    }

    uint8_t hdr[16];
    if (!ReadExactFd(fd, hdr, sizeof(hdr)))
    {
      ::close(fd);
      return;
    }

    uint32_t const magic = ReadLe32(hdr + 0);
    uint32_t const w = ReadLe32(hdr + 4);
    uint32_t const h = ReadLe32(hdr + 8);
    uint32_t const gen = ReadLe32(hdr + 12);

    if (magic != 0x554E4244u || w == 0 || h == 0 || w > 16384u || h > 16384u)
    {
      ::close(fd);
      return;
    }

    if (has_live_backdrop_ &&
        gen == last_backdrop_gen_ &&
        w == last_backdrop_w_ &&
        h == last_backdrop_h_)
    {
      ::close(fd);
      return;
    }

    uint64_t const expected_bytes =
        static_cast<uint64_t>(w) * static_cast<uint64_t>(h) * 4u;
    if (static_cast<uint64_t>(st.st_size) < 16u + expected_bytes)
    {
      ::close(fd);
      return;
    }

    backdrop_read_buf_.resize(static_cast<std::size_t>(expected_bytes));
    bool const ok = ReadExactFd(fd, backdrop_read_buf_.data(), backdrop_read_buf_.size());
    ::close(fd);
    if (!ok)
      return;

    if (UploadRgbaToBackupTexture(static_cast<int>(w),
                                  static_cast<int>(h),
                                  backdrop_read_buf_.data()))
    {
      has_live_backdrop_ = true;
      last_backdrop_gen_ = gen;
      last_backdrop_w_ = w;
      last_backdrop_h_ = h;
      last_backdrop_upload_us_ = g_get_monotonic_time();
      if (shell_raised_)
      {
        ApplyBackgroundPaintLayer();
        if (auto* wt = nux::GetWindowThread())
          wt->RequestRedraw();
      }
    }
  }

  void ScheduleBlurBackdropRefresh()
  {
    if (backdrop_refresh_source_id_ != 0)
      return;

    constexpr int64_t kMinIntervalUs = 16000;  // ~60 Hz cap
    int64_t const now_us = g_get_monotonic_time();
    int64_t const elapsed_us = now_us - last_backdrop_upload_us_;

    auto cb = [](gpointer data) -> gboolean {
      auto* self = static_cast<UnityWaylandShell*>(data);
      self->backdrop_refresh_source_id_ = 0;
      self->RefreshBlurBackdrop();
      return G_SOURCE_REMOVE;
    };

    if (last_backdrop_upload_us_ == 0 || elapsed_us >= kMinIntervalUs)
    {
      backdrop_refresh_source_id_ = g_idle_add(cb, this);
    }
    else
    {
      guint const delay_ms = static_cast<guint>((kMinIntervalUs - elapsed_us + 999) / 1000);
      backdrop_refresh_source_id_ = g_timeout_add(std::max<guint>(1u, delay_ms), cb, this);
    }
  }

  void CancelBackdropRefresh()
  {
    if (backdrop_refresh_source_id_ != 0)
    {
      g_source_remove(backdrop_refresh_source_id_);
      backdrop_refresh_source_id_ = 0;
    }
  }

  void OnSwitcherViewBuilt()
  {
    if (!switcher_controller)
      return;

    auto view = switcher_controller->GetView();
    if (!view.IsValid())
      return;

    view->key_down.connect([this](unsigned long, unsigned long keysym, unsigned long, const char*, unsigned short) {
      if (!switcher_controller || !switcher_controller->Visible())
        return;

      if (keysym == NUX_VK_ESCAPE)
      {
        switcher_controller->Hide(false);
        SyncShellRaised();
      }
      else if (keysym == NUX_VK_ENTER || keysym == NUX_KP_ENTER)
      {
        switcher_controller->Hide(true);
        SyncShellRaised();
      }
    });

    view->key_up.connect([this](unsigned int keysym, unsigned long, unsigned long) {
      if (!switcher_controller || !switcher_controller->Visible())
        return;

      if (keysym == XK_Alt_L || keysym == XK_Alt_R)
      {
        switcher_controller->Hide(true);
        SyncShellRaised();
      }
    });
  }

  void SyncHudOptions()
  {
    if (!hud_controller || !launcher_controller || !launcher_controller->options())
      return;

    auto const& opts = launcher_controller->options();
    hud_controller->launcher_locked_out = (opts->hide_mode() == launcher::LAUNCHER_HIDE_NEVER);
    hud_controller->multiple_launchers = launcher_controller->multiple_launchers();
    hud_controller->icon_size = opts->icon_size();
    hud_controller->tile_size = opts->tile_size();
  }

  void OnShellActionRequested(std::string const& action)
  {
    if (action == "super_press")
    {
      launcher_controller->HandleLauncherKeyPress(static_cast<int>(g_get_monotonic_time() / 1000));
      shortcut_controller->Show();
      return;
    }
    if (action == "super_release" || action == "super_cancel")
    {
      int now = static_cast<int>(g_get_monotonic_time() / 1000);
      bool tap = action == "super_release" && launcher_controller->AboutToShowDash(true, now);
      launcher_controller->HandleLauncherKeyRelease(tap, now);
      shortcut_controller->Hide();
      SyncShellRaised();
      if (!tap)
        return;
    }
    if (action == "alt_press" || action == "alt_release" || action == "hud" ||
        action == "switcher_commit" || action == "close_overlays")
    {
      menu_manager->show_menus = (action == "alt_press");
      if (action == "alt_press" || action == "alt_release")
        return;
    }
    if (action == "dash" || action == "super_release")
    {
      if (switcher_controller && switcher_controller->Visible())
        switcher_controller->Hide(false);
      UBusManager::SendMessage(UBUS_DASH_EXTERNAL_ACTIVATION);
    }
    else if (action == "hud")
    {
      if (switcher_controller && switcher_controller->Visible())
        switcher_controller->Hide(false);
      if (hud_controller)
        hud_controller->ShowHideHud();
    }
    else if (action == "switcher" || action == "switcher_prev")
    {
      if (switcher_controller && launcher_controller)
      {
        if (switcher_controller->Visible())
        {
          if (action == "switcher_prev")
            switcher_controller->Prev();
          else
            switcher_controller->Next();
        }
        else
        {
          auto results = launcher_controller->GetAltTabIcons(
              false, switcher_controller->show_desktop_disabled());
          if (switcher_controller->CanShowSwitcher(results))
          {
            switcher_controller->Show(switcher::ShowMode::ALL,
                                      switcher::SortMode::FOCUS_ORDER,
                                      results);
            if (action == "switcher_prev" && switcher_controller->Visible())
              switcher_controller->Prev();
          }
        }
        SyncShellRaised();
      }
    }
    else if (action == "switcher_hide" || action == "switcher_commit")
    {
      if (switcher_controller && switcher_controller->Visible())
      {
        switcher_controller->Hide(true);
        SyncShellRaised();
      }
    }
    else if (action == "switcher_cancel")
    {
      if (switcher_controller && switcher_controller->Visible())
      {
        switcher_controller->Hide(false);
        SyncShellRaised();
      }
    }
    else if (action == "logout")
    {
      if (session_controller)
      {
        session_controller->Show(session::View::Mode::LOGOUT);
        SyncShellRaised();
      }
    }
    else if (action == "shutdown")
    {
      if (session_controller)
      {
        session_controller->Show(session::View::Mode::FULL);
        SyncShellRaised();
      }
    }
    else if (action == "reboot")
    {
      if (session_controller)
      {
        session_controller->Show(session::View::Mode::SHUTDOWN);
        SyncShellRaised();
      }
    }
    else if (action == "lock")
    {
      if (session_controller)
        session_controller->LockScreen();
    }
    else if (action == "close_overlays")
    {
      shortcut_controller->Hide();
      UBusManager::SendMessage(UBUS_OVERLAY_CLOSE_REQUEST);
      if (switcher_controller && switcher_controller->Visible())
        switcher_controller->Hide(false);
      if (session_controller && session_controller->Visible())
      {
        session_manager->CancelAction();
        session_controller->Hide();
      }
      SyncShellRaised();
    }
    else
    {
      LOG_DEBUG(logger) << "Unhandled Wayland shell action: " << action;
    }
  }

  void SyncShellRaised()
  {
    bool const should_raise =
        !active_overlays_.empty() ||
        (shortcut_controller && shortcut_controller->Visible()) ||
        (dash_controller && dash_controller->IsVisible()) ||
        (hud_controller && hud_controller->IsVisible()) ||
        (switcher_controller && switcher_controller->Visible()) ||
        (session_controller && session_controller->Visible());

    if (should_raise == shell_raised_)
      return;

    if (should_raise)
      RefreshBlurBackdrop();

    shell_raised_ = should_raise;
    ApplyBackgroundPaintLayer();
    if (auto* wwm = dynamic_cast<unity::WaylandWindowManager*>(&unity::WindowManager::Default()))
      wwm->SetShellRaised(shell_raised_);
    if (auto* wt = nux::GetWindowThread())
      wt->RequestRedraw();
  }

  void OnScreenChanged(int primary, std::vector<nux::Geometry> const& monitors)
  {
    if (explicit_window_size)
    {
      RefreshWorkArea();
      return;
    }

    if (primary >= 0 && static_cast<size_t>(primary) < monitors.size())
    {
      auto const& geo = monitors[primary];
      if (geo.width > 0 && geo.height > 0)
      {
        if (auto* wt = nux::GetWindowThread())
        {
          if (geo.width != display_width || geo.height != display_height)
          {
            has_live_backdrop_ = false;
            display_width = geo.width;
            display_height = geo.height;
            BackgroundEffectHelper::monitor_rect_ = nux::Geometry(0, 0, display_width, display_height);
            wt->SetWindowSize(display_width, display_height);
            UpdateBackdrop(display_width, display_height);
            RefreshBlurBackdrop();
          }
        }
        UpdateWorkArea(geo, primary);
        return;
      }
    }
    RefreshWorkArea();
  }

  void RefreshWorkArea()
  {
    auto* uscreen = UScreen::GetDefault();
    int const primary = uscreen ? std::max(0, uscreen->GetPrimaryMonitor()) : 0;
    nux::Geometry geo;
    if (explicit_window_size)
    {
      geo = nux::Geometry(0, 0, display_width, display_height);
    }
    else
    {
      if (uscreen && static_cast<size_t>(primary) < uscreen->GetMonitors().size())
        geo = uscreen->GetMonitorGeometry(primary);
      if (geo.width <= 0 || geo.height <= 0)
        geo = unity::WindowManager::Default().GetScreenGeometry();
      if (geo.width <= 0 || geo.height <= 0)
        geo = nux::Geometry(0, 0, display_width, display_height);
    }
    UpdateWorkArea(geo, primary);
  }

  UBusManager ubus_manager_;
  DesktopBackgroundView* bg_view_ = nullptr;
  glib::Object<GSettings> bg_settings_;
  glib::Signal<void, GSettings*, gchar const*> bg_uri_changed_;
  BaseTexturePtr backdrop_texture_;
  std::vector<uint8_t> backdrop_read_buf_;
  bool has_live_backdrop_ = false;
  uint32_t last_backdrop_gen_ = 0;
  uint32_t last_backdrop_w_ = 0;
  uint32_t last_backdrop_h_ = 0;
  int64_t last_backdrop_upload_us_ = 0;
  guint backdrop_refresh_source_id_ = 0;
  std::unordered_set<std::string> active_overlays_;
  bool shell_raised_ = false;
};

} // namespace

int main(int argc, char** argv)
{
  // Force GTK3 onto X11 (XWayland) before gtk_init / option parsing so GDK
  // matches Nux's XWayland display and gdk_x11_* calls never abort.
  setenv("GDK_BACKEND", "x11", 1);
  // Default to Unity's dark panel styling when no explicit GTK_THEME is set.
  setenv("GTK_THEME", "Yaru-dark", 0);

  // Never let DBusIndicators invoke `killall -9 unity-panel-service`; let
  // D-Bus activation or the Wayland session launcher manage panel service.
  unsetenv("PANEL_USE_LOCAL_SERVICE");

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
  BackgroundEffectHelper::blur_type = BLUR_ACTIVE;

  // Default shell geometry to the Wayland compositor's reported output size
  // unless explicitly overridden via --width / --height.
  explicit_window_size = (display_width > 0 || display_height > 0);
  nux::Geometry const screen_geo = unity::WindowManager::Default().GetScreenGeometry();
  if (display_width <= 0)
    display_width = (screen_geo.width > 0) ? screen_geo.width : 1280;
  if (display_height <= 0)
    display_height = (screen_geo.height > 0) ? screen_geo.height : 800;

  BackgroundEffectHelper::monitor_rect_ = nux::Geometry(0, 0, display_width, display_height);

  // Reserve Unity 7's exact top panel & left launcher work area in unity-wayland
  // so Wayland and XWayland applications tile, clamp, and maximize cleanly beside them.
  UpdateWorkArea(nux::Geometry(0, 0, display_width, display_height), 0);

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
