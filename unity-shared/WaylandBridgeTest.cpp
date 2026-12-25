// -*- Mode: C++; indent-tabs-mode: nil; tab-width: 2 -*-
/*
 * Copyright (C) 2026 Unity-RS Contributors
 *
 * End-to-end C++ <-> Rust IPC integration probe verifying WaylandWindowManager
 * and WaylandApplicationManager against a live unity-wayland compositor.
 */

#include "unity-shared/WaylandApplicationManager.h"
#include "unity-shared/WaylandWindowManager.h"

#include <glib.h>
#include <iostream>

int main()
{
  auto& wm_base = unity::WindowManager::Default();
  auto* wm = dynamic_cast<unity::WaylandWindowManager*>(&wm_base);
  if (!wm)
  {
    std::cerr << "FAIL: WindowManager::Default() is not WaylandWindowManager\n";
    return 1;
  }
  if (!wm->IsConnected())
  {
    std::cerr << "FAIL: WaylandWindowManager could not connect to $UNITY_WAYLAND_IPC\n";
    return 2;
  }

  auto screen = wm->GetScreenGeometry();
  auto workarea = wm->GetWorkAreaGeometry();
  if (screen.width <= 0 || screen.height <= 0 || workarea.width <= 0 || workarea.height <= 0)
  {
    std::cerr << "FAIL: invalid screen/workarea geometry\n";
    return 3;
  }
  if (wm->WorkspaceCount() != 4)
  {
    std::cerr << "FAIL: expected 4 workspaces (2x2 Unity grid), got " << wm->WorkspaceCount() << "\n";
    return 4;
  }

  // Round-trip workspace switch over IPC and restore (0, 0).
  wm->SetCurrentViewport(nux::Point(1, 0));
  wm->Refresh();
  auto vp = wm->GetCurrentViewport();
  if (vp.x != 1 || vp.y != 0)
  {
    std::cerr << "FAIL: workspace switch did not take effect: (" << vp.x << "," << vp.y << ")\n";
    return 5;
  }
  wm->SetCurrentViewport(nux::Point(0, 0));
  wm->Refresh();

  // Verify ApplicationManager initializes cleanly without BAMF/X11 and can enumerate windows.
  auto& am = unity::ApplicationManager::Default();
  auto apps = am.GetRunningApplications();
  auto wins = am.GetWindowsForMonitor(-1);
  std::cout << "OK: WaylandWindowManager + WaylandApplicationManager connected ("
            << screen.width << "x" << screen.height << ", workspaces=" << wm->WorkspaceCount()
            << ", apps=" << apps.size() << ", windows=" << wins.size() << ")\n";
  return 0;
}
