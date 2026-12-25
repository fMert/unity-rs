// SPDX-License-Identifier: GPL-3.0-or-later
//! Freedesktop `.desktop` catalog, Unity Launcher favorites, icon resolution,
//! fuzzy Dash application search, and detached Wayland/XWayland app launching.

use std::{
    collections::HashSet,
    env,
    ffi::OsStr,
    fs,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const FALLBACK_FAVORITES: &[&str] = &[
    "org.gnome.Nautilus.desktop",
    "nemo.desktop",
    "org.kde.dolphin.desktop",
    "firefox.desktop",
    "org.mozilla.firefox.desktop",
    "org.gnome.Terminal.desktop",
    "org.gnome.Ptyxis.desktop",
    "org.gnome.Console.desktop",
    "org.kde.konsole.desktop",
    "gnome-control-center.desktop",
    "unity-control-center.desktop",
    "xterm.desktop",
    "gtk3-demo.desktop",
];

#[derive(Debug, Clone)]
pub struct DesktopApp {
    pub id: String,
    pub name: String,
    pub generic_name: String,
    pub comment: String,
    pub exec: String,
    pub icon: String,
    pub wm_class: String,
    pub categories: Vec<String>,
    pub terminal: bool,
    pub desktop_path: PathBuf,
}

#[derive(Debug, Clone, Default)]
pub struct AppCatalog {
    pub apps: Vec<DesktopApp>,
    pub favorites: Vec<String>,
}

impl AppCatalog {
    /// Scan standard Freedesktop application directories and load Unity Launcher favorites.
    pub fn load() -> Self {
        let mut dirs = Vec::with_capacity(5);
        if let Some(home) = env::var_os("HOME") {
            let home = PathBuf::from(home);
            dirs.push(home.join(".local/share/applications"));
            dirs.push(home.join(".local/share/flatpak/exports/share/applications"));
        }
        dirs.push(PathBuf::from("/usr/local/share/applications"));
        dirs.push(PathBuf::from("/usr/share/applications"));
        dirs.push(PathBuf::from("/var/lib/flatpak/exports/share/applications"));

        let locale = detect_locale();
        let apps = scan_application_dirs(&dirs, locale.as_deref());
        let gsettings_raw = read_unity_favorites_gsettings();
        let favorites = resolve_favorites(&apps, gsettings_raw.as_deref());

        Self { apps, favorites }
    }

    /// Match a Wayland `app_id` or X11 `WM_CLASS` to a catalog entry.
    pub fn find_by_app_id(&self, app_id: &str) -> Option<&DesktopApp> {
        let query = app_id.trim();
        if query.is_empty() {
            return None;
        }
        let q_lower = query.to_ascii_lowercase();
        let q_stem = strip_desktop_suffix(&q_lower);

        // 1. Exact desktop ID match (with or without `.desktop`).
        if let Some(app) = self.apps.iter().find(|a| {
            let id_l = a.id.to_ascii_lowercase();
            id_l == q_lower || strip_desktop_suffix(&id_l) == q_stem
        }) {
            return Some(app);
        }

        // 2. StartupWMClass exact match.
        if let Some(app) = self.apps.iter().find(|a| {
            !a.wm_class.is_empty() && a.wm_class.eq_ignore_ascii_case(query)
        }) {
            return Some(app);
        }

        // 3. Reverse-DNS basename match (e.g. `org.gnome.Terminal.desktop` <-> `terminal`).
        let q_base = q_stem.rsplit('.').next().unwrap_or(q_stem);
        if let Some(app) = self.apps.iter().find(|a| {
            let id_l = a.id.to_ascii_lowercase();
            let id_stem = strip_desktop_suffix(&id_l);
            let id_base = id_stem.rsplit('.').next().unwrap_or(id_stem);
            id_base == q_stem || id_base == q_base
        }) {
            return Some(app);
        }

        // 4. Executable binary basename match.
        self.apps.iter().find(|a| {
            exec_binary_name(&a.exec)
                .map(|bin| {
                    let b = bin.to_ascii_lowercase();
                    b == q_stem || b == q_base
                })
                .unwrap_or(false)
        })
    }

    /// Fuzzy/prefix/substring search across app metadata with optional category filter.
    pub fn search(
        &self,
        query: &str,
        category_filter: Option<&str>,
        limit: usize,
    ) -> Vec<&DesktopApp> {
        if limit == 0 {
            return Vec::new();
        }
        let needle = query.trim().to_lowercase();
        let cat_filter = category_filter
            .map(str::trim)
            .filter(|c| !c.is_empty() && !c.eq_ignore_ascii_case("all"));

        let mut scored: Vec<(i32, &DesktopApp)> = self
            .apps
            .iter()
            .filter(|app| match cat_filter {
                Some(cat) => app_matches_category(app, cat),
                None => true,
            })
            .filter_map(|app| {
                if needle.is_empty() {
                    Some((0, app))
                } else {
                    score_app(app, &needle).map(|score| (score, app))
                }
            })
            .collect();

        scored.sort_by(|(sa, a), (sb, b)| {
            sb.cmp(sa)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.id.cmp(&b.id))
        });
        scored.truncate(limit);
        scored.into_iter().map(|(_, app)| app).collect()
    }

    /// Launch a desktop `Exec` command detached into the active Unity Wayland session.
    pub fn launch_app(
        exec: &str,
        terminal: bool,
        wayland_socket: &OsStr,
        x_display: Option<u32>,
    ) -> Option<std::process::Child> {
        let args = split_exec_args(exec);
        if args.is_empty() {
            return None;
        }

        let (program, cmd_args) = if terminal {
            wrap_in_terminal(&args)
        } else {
            (args[0].clone(), args[1..].to_vec())
        };

        let mut cmd = Command::new(&program);
        cmd.args(&cmd_args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .env("WAYLAND_DISPLAY", wayland_socket)
            .env("XDG_SESSION_TYPE", "wayland")
            .env("XDG_CURRENT_DESKTOP", "Unity:UnityWayland")
            .env_remove("WAYLAND_SOCKET")
            .process_group(0);

        if let Some(display_num) = x_display {
            cmd.env("DISPLAY", format!(":{display_num}"));
        } else {
            cmd.env_remove("DISPLAY");
        }

        cmd.spawn().map_err(|err| {
            eprintln!("unity-wayland: failed to launch `{program}`: {err}");
        }).ok()
    }
}

/// Resolve an icon name or absolute path across Unity, Yaru, Adwaita, hicolor, Flatpak, and pixmaps.
pub fn resolve_icon_path(icon_name: &str, preferred_size: u32) -> Option<PathBuf> {
    let mut direct_dirs = vec![
        PathBuf::from("/usr/share/unity/icons"),
        PathBuf::from("/usr/share/themes/Yaru/unity"),
        PathBuf::from("/usr/local/share/unity/icons"),
        PathBuf::from("/usr/local/share/themes/Yaru/unity"),
    ];
    let mut theme_dirs = vec![
        PathBuf::from("/usr/share/icons/Yaru"),
        PathBuf::from("/usr/share/icons/Adwaita"),
        PathBuf::from("/usr/share/icons/hicolor"),
        PathBuf::from("/usr/local/share/icons/hicolor"),
        PathBuf::from("/var/lib/flatpak/exports/share/icons/hicolor"),
    ];
    if let Some(home) = env::var_os("HOME") {
        let local = PathBuf::from(home).join(".local/share");
        direct_dirs.push(local.join("unity/icons"));
        direct_dirs.push(local.join("themes/Yaru/unity"));
        theme_dirs.push(local.join("icons/hicolor"));
        theme_dirs.push(local.join("flatpak/exports/share/icons/hicolor"));
    }
    const FALLBACK_DIRS: &[&str] = &["/usr/share/pixmaps"];

    resolve_icon_path_in(
        icon_name,
        preferred_size,
        direct_dirs.iter().map(PathBuf::as_path),
        theme_dirs.iter().map(PathBuf::as_path),
        FALLBACK_DIRS.iter().map(Path::new),
    )
}

fn resolve_icon_path_in<'a>(
    icon_name: &str,
    preferred_size: u32,
    direct_dirs: impl IntoIterator<Item = &'a Path>,
    theme_dirs: impl IntoIterator<Item = &'a Path>,
    fallback_dirs: impl IntoIterator<Item = &'a Path>,
) -> Option<PathBuf> {
    let trimmed = icon_name.trim();
    if trimmed.is_empty() {
        return None;
    }

    let as_path = Path::new(trimmed);
    if as_path.is_absolute() {
        return as_path.is_file().then(|| as_path.to_path_buf());
    }

    let stem = trimmed
        .strip_suffix(".svg")
        .or_else(|| trimmed.strip_suffix(".png"))
        .or_else(|| trimmed.strip_suffix(".xpm"))
        .unwrap_or(trimmed);

    // 1. Direct Unity / Yaru unity asset directories.
    for dir in direct_dirs {
        if let Some(found) = probe_dir_for_icon(dir, trimmed, stem) {
            return Some(found);
        }
    }

    // 2. Freedesktop icon themes ordered by preferred size and standard contexts.
    let size_order = build_size_order(preferred_size);
    const CONTEXTS: &[&str] = &[
        "apps",
        "places",
        "actions",
        "status",
        "categories",
        "devices",
        "legacy",
    ];

    for theme in theme_dirs {
        if !theme.is_dir() {
            continue;
        }
        for size_dir in &size_order {
            let base = theme.join(size_dir);
            if !base.is_dir() {
                continue;
            }
            for ctx in CONTEXTS {
                let ctx_dir = base.join(ctx);
                if let Some(found) = probe_dir_for_icon(&ctx_dir, trimmed, stem) {
                    return Some(found);
                }
            }
        }
        // Also check flat/symbolic folders in theme root.
        for ctx in CONTEXTS {
            let sym_dir = theme.join("symbolic").join(ctx);
            if let Some(found) = probe_dir_for_icon(&sym_dir, trimmed, stem) {
                return Some(found);
            }
        }
    }

    // 3. `/usr/share/pixmaps` fallback.
    for dir in fallback_dirs {
        if let Some(found) = probe_dir_for_icon(dir, trimmed, stem) {
            return Some(found);
        }
    }

    None
}

fn probe_dir_for_icon(dir: &Path, raw_name: &str, stem: &str) -> Option<PathBuf> {
    if !dir.is_dir() {
        return None;
    }
    // Prefer `.svg`, then `.png`, then exact raw name if it had another extension.
    let svg = dir.join(format!("{stem}.svg"));
    if svg.is_file() {
        return Some(svg);
    }
    let png = dir.join(format!("{stem}.png"));
    if png.is_file() {
        return Some(png);
    }
    if raw_name != stem {
        let exact = dir.join(raw_name);
        if exact.is_file() {
            return Some(exact);
        }
    }
    None
}

fn build_size_order(preferred_size: u32) -> Vec<&'static str> {
    const FIXED: &[(u32, &str)] = &[
        (48, "48x48"),
        (64, "64x64"),
        (32, "32x32"),
        (24, "24x24"),
        (16, "16x16"),
        (128, "128x128"),
        (256, "256x256"),
    ];
    let mut ranked: Vec<(i64, usize, &str)> = FIXED
        .iter()
        .enumerate()
        .map(|(idx, &(sz, name))| {
            let diff = sz as i64 - preferred_size as i64;
            // Prefer exact match, then smallest >= preferred, then largest < preferred.
            let key = if diff == 0 {
                0
            } else if diff > 0 {
                diff
            } else {
                1000 - diff
            };
            (key, idx, name)
        })
        .collect();
    ranked.sort_by_key(|&(k, idx, _)| (k, idx));

    let mut out = Vec::with_capacity(FIXED.len() + 1);
    out.push("scalable");
    for (_, _, name) in ranked {
        out.push(name);
    }
    out
}

fn detect_locale() -> Option<String> {
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(val) = env::var(var) {
            let cleaned = val.split('.').next().unwrap_or("").trim();
            if !cleaned.is_empty() && cleaned != "C" && cleaned != "POSIX" {
                return Some(cleaned.to_string());
            }
        }
    }
    None
}

fn scan_application_dirs(dirs: &[PathBuf], locale: Option<&str>) -> Vec<DesktopApp> {
    let mut seen_ids = HashSet::new();
    let mut apps = Vec::new();

    for dir in dirs {
        collect_desktop_files(dir, "", locale, &mut seen_ids, &mut apps);
    }

    apps.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    apps
}

fn collect_desktop_files(
    dir: &Path,
    prefix: &str,
    locale: Option<&str>,
    seen_ids: &mut HashSet<String>,
    out: &mut Vec<DesktopApp>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();

    for path in paths {
        if path.is_dir() {
            if let Some(sub) = path.file_name().and_then(|n| n.to_str()) {
                let next_prefix = if prefix.is_empty() {
                    format!("{sub}-")
                } else {
                    format!("{prefix}{sub}-")
                };
                collect_desktop_files(&path, &next_prefix, locale, seen_ids, out);
            }
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
            continue;
        }
        let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let id = if prefix.is_empty() {
            fname.to_string()
        } else {
            format!("{prefix}{fname}")
        };
        // Higher-priority directories (user > /usr/local > /usr) claim the ID first,
        // including when they mask a system app with `Hidden=true` or `NoDisplay=true`.
        if !seen_ids.insert(id.clone()) {
            continue;
        }
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        if let Some(app) = parse_desktop_entry(&id, &content, path, locale) {
            out.push(app);
        }
    }
}

/// Parse a Freedesktop `.desktop` file string into a `DesktopApp`.
pub fn parse_desktop_entry(
    id: &str,
    content: &str,
    desktop_path: PathBuf,
    locale: Option<&str>,
) -> Option<DesktopApp> {
    let lang_short = locale.and_then(|l| l.split('_').next());

    let mut in_desktop_entry = false;
    let mut entry_type = String::new();
    let mut no_display = false;
    let mut hidden = false;
    let mut terminal = false;
    let mut exec = String::new();
    let mut icon = String::new();
    let mut wm_class = String::new();
    let mut categories = Vec::new();

    let mut name = String::new();
    let mut name_rank = 0u8;
    let mut generic_name = String::new();
    let mut generic_rank = 0u8;
    let mut comment = String::new();
    let mut comment_rank = 0u8;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_desktop_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_desktop_entry {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();

        match key {
            "Type" => entry_type = val.to_string(),
            "NoDisplay" => no_display = val.eq_ignore_ascii_case("true"),
            "Hidden" => hidden = val.eq_ignore_ascii_case("true"),
            "Terminal" => terminal = val.eq_ignore_ascii_case("true"),
            "Exec" => exec = val.to_string(),
            "Icon" => icon = val.to_string(),
            "StartupWMClass" => wm_class = val.to_string(),
            "Categories" => {
                categories = val
                    .split(';')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            _ => {
                update_localized_field("Name", key, val, locale, lang_short, &mut name, &mut name_rank);
                update_localized_field(
                    "GenericName",
                    key,
                    val,
                    locale,
                    lang_short,
                    &mut generic_name,
                    &mut generic_rank,
                );
                update_localized_field(
                    "Comment",
                    key,
                    val,
                    locale,
                    lang_short,
                    &mut comment,
                    &mut comment_rank,
                );
            }
        }
    }

    if entry_type != "Application" || no_display || hidden || name.is_empty() || exec.is_empty() {
        return None;
    }

    Some(DesktopApp {
        id: id.to_string(),
        name,
        generic_name,
        comment,
        exec,
        icon,
        wm_class,
        categories,
        terminal,
        desktop_path,
    })
}

fn update_localized_field(
    base_key: &str,
    key: &str,
    val: &str,
    locale: Option<&str>,
    lang_short: Option<&str>,
    target: &mut String,
    rank: &mut u8,
) {
    let candidate_rank = if key == base_key {
        1
    } else if let Some(rest) = key.strip_prefix(base_key) {
        if let Some(tag) = rest.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            if locale.is_some_and(|l| l == tag) {
                3
            } else if lang_short.is_some_and(|l| l == tag) {
                2
            } else {
                0
            }
        } else {
            0
        }
    } else {
        0
    };

    if candidate_rank > *rank && !val.is_empty() {
        *target = val.to_string();
        *rank = candidate_rank;
    }
}

fn read_unity_favorites_gsettings() -> Option<String> {
    let output = Command::new("gsettings")
        .args(["get", "com.canonical.Unity.Launcher", "favorites"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

fn parse_unity_favorites_list(raw: &str) -> Vec<String> {
    let mut ids = Vec::new();
    let mut seen = HashSet::new();
    let bytes = raw.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        let quote = bytes[i];
        if quote == b'\'' || quote == b'"' {
            i += 1;
            let start = i;
            while i < bytes.len() && bytes[i] != quote {
                i += 1;
            }
            if let Ok(token) = std::str::from_utf8(&bytes[start..i]) {
                if let Some(desktop_id) = token.strip_prefix("application://") {
                    let trimmed = desktop_id.trim();
                    if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
                        ids.push(trimmed.to_string());
                    }
                }
            }
        }
        i += 1;
    }
    ids
}

fn resolve_favorites(apps: &[DesktopApp], gsettings_raw: Option<&str>) -> Vec<String> {
    let catalog = AppCatalog {
        apps: apps.to_vec(),
        favorites: Vec::new(),
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    if let Some(raw) = gsettings_raw {
        for fav in parse_unity_favorites_list(raw) {
            if let Some(app) = catalog.find_by_app_id(&fav) {
                if seen.insert(app.id.clone()) {
                    out.push(app.id.clone());
                }
            }
        }
    }

    if out.is_empty() {
        for fallback in FALLBACK_FAVORITES {
            if let Some(app) = catalog.find_by_app_id(fallback) {
                if seen.insert(app.id.clone()) {
                    out.push(app.id.clone());
                }
            }
        }
    }

    out
}

fn strip_desktop_suffix(s: &str) -> &str {
    s.strip_suffix(".desktop").unwrap_or(s)
}

fn exec_binary_name(exec: &str) -> Option<&str> {
    let first = exec.split_whitespace().next()?;
    let trimmed = first.trim_matches(|c| c == '"' || c == '\'');
    Path::new(trimmed).file_name().and_then(|n| n.to_str())
}

fn app_matches_category(app: &DesktopApp, filter: &str) -> bool {
    let f = filter.to_ascii_lowercase();
    let aliases: &[&str] = match f.as_str() {
        "internet" | "network" => &["network", "webbrowser", "email", "chat"],
        "media" | "audiovideo" => &["audiovideo", "audio", "video", "music", "photography"],
        "accessories" | "utility" => &["utility", "accessories"],
        "developer" | "development" => &["development", "ide"],
        "graphics" => &["graphics", "2dgraphics", "3dgraphics", "photography"],
        "games" | "game" => &["game"],
        "office" => &["office", "wordprocessor", "spreadsheet", "presentation"],
        "system" | "settings" => &["system", "settings", "desktopsettings"],
        _ => &[],
    };

    app.categories.iter().any(|c| {
        let cl = c.to_ascii_lowercase();
        cl == f || cl.contains(&f) || aliases.iter().any(|a| cl == *a)
    })
}

fn score_app(app: &DesktopApp, needle: &str) -> Option<i32> {
    let mut best: Option<i32> = None;
    let mut consider = |score: i32| {
        best = Some(best.map_or(score, |prev| prev.max(score)));
    };

    let name = app.name.to_lowercase();
    if name == needle {
        consider(1000);
    } else if name.starts_with(needle) {
        consider(850 - (name.len().saturating_sub(needle.len()) as i32).min(100));
    } else if contains_word_prefix(&name, needle) {
        consider(720);
    } else if let Some(pos) = name.find(needle) {
        consider(620 - (pos as i32).min(80));
    } else if let Some(fz) = fuzzy_subsequence_score(&name, needle) {
        consider(340 + fz);
    }

    if !app.generic_name.is_empty() {
        let generic = app.generic_name.to_lowercase();
        if generic == needle {
            consider(760);
        } else if generic.starts_with(needle) {
            consider(660);
        } else if generic.contains(needle) {
            consider(500);
        } else if let Some(fz) = fuzzy_subsequence_score(&generic, needle) {
            consider(260 + fz);
        }
    }

    let id_stem = strip_desktop_suffix(&app.id).to_lowercase();
    if id_stem == needle || id_stem.rsplit('.').next() == Some(needle) {
        consider(740);
    } else if id_stem.starts_with(needle) || id_stem.contains(needle) {
        consider(480);
    } else if let Some(fz) = fuzzy_subsequence_score(&id_stem, needle) {
        consider(220 + fz);
    }

    if !app.comment.is_empty() {
        let comment = app.comment.to_lowercase();
        if comment.contains(needle) {
            consider(380);
        }
    }

    if app
        .categories
        .iter()
        .any(|c| c.to_lowercase().contains(needle))
    {
        consider(320);
    }

    best
}

fn contains_word_prefix(haystack: &str, needle: &str) -> bool {
    haystack
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| word.starts_with(needle))
}

fn fuzzy_subsequence_score(haystack: &str, needle: &str) -> Option<i32> {
    let mut h_chars = haystack.chars().enumerate().peekable();
    let mut score = 0i32;
    let mut last_idx: Option<usize> = None;
    let mut prev_was_sep = true;

    for nc in needle.chars() {
        let mut matched = false;
        for (idx, hc) in h_chars.by_ref() {
            if hc == nc {
                score += 10;
                if prev_was_sep {
                    score += 12;
                }
                if last_idx.is_some_and(|prev| prev + 1 == idx) {
                    score += 15;
                }
                last_idx = Some(idx);
                prev_was_sep = !hc.is_alphanumeric();
                matched = true;
                break;
            }
            prev_was_sep = !hc.is_alphanumeric();
        }
        if !matched {
            return None;
        }
    }

    let span_penalty = last_idx.unwrap_or(0) as i32;
    Some((score - span_penalty).max(1))
}

/// Split a Freedesktop `Exec` line into argv tokens, respecting quotes and stripping `%` field codes.
pub fn split_exec_args(exec: &str) -> Vec<String> {
    let mut raw_tokens = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut has_token = false;

    for ch in exec.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            has_token = true;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current.push(ch);
            }
            has_token = true;
            continue;
        }
        if in_double {
            match ch {
                '"' => in_double = false,
                '\\' => escaped = true,
                _ => current.push(ch),
            }
            has_token = true;
            continue;
        }
        match ch {
            '\\' => {
                escaped = true;
                has_token = true;
            }
            '\'' => {
                in_single = true;
                has_token = true;
            }
            '"' => {
                in_double = true;
                has_token = true;
            }
            c if c.is_whitespace() => {
                if has_token {
                    raw_tokens.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            _ => {
                current.push(ch);
                has_token = true;
            }
        }
    }
    if has_token {
        raw_tokens.push(current);
    }

    let mut cleaned = Vec::with_capacity(raw_tokens.len());
    for token in raw_tokens {
        if let Some(stripped) = strip_field_codes(&token) {
            cleaned.push(stripped);
        }
    }
    cleaned
}

fn strip_field_codes(token: &str) -> Option<String> {
    if !token.contains('%') {
        return Some(token.to_string());
    }
    let mut out = String::with_capacity(token.len());
    let mut chars = token.chars().peekable();
    let mut had_field_code = false;

    while let Some(ch) = chars.next() {
        if ch == '%' {
            match chars.peek().copied() {
                Some('%') => {
                    chars.next();
                    out.push('%');
                }
                Some(
                    'f' | 'F' | 'u' | 'U' | 'd' | 'D' | 'n' | 'N' | 'i' | 'c' | 'k' | 'v' | 'm',
                ) => {
                    chars.next();
                    had_field_code = true;
                }
                _ => out.push('%'),
            }
        } else {
            out.push(ch);
        }
    }

    if out.is_empty() && had_field_code {
        None
    } else {
        Some(out)
    }
}

fn wrap_in_terminal(args: &[String]) -> (String, Vec<String>) {
    let candidates: &[(&str, &str)] = &[
        ("gnome-terminal", "--"),
        ("ptyxis", "--"),
        ("kgx", "--"),
        ("konsole", "-e"),
        ("x-terminal-emulator", "-e"),
        ("foot", "--"),
        ("alacritty", "-e"),
        ("kitty", "--"),
        ("xterm", "-e"),
    ];
    for &(term, flag) in candidates {
        if find_in_path(term) {
            let mut full = Vec::with_capacity(args.len() + 1);
            full.push(flag.to_string());
            full.extend(args.iter().cloned());
            return (term.to_string(), full);
        }
    }
    let mut full = Vec::with_capacity(args.len() + 1);
    full.push("-e".to_string());
    full.extend(args.iter().cloned());
    ("xterm".to_string(), full)
}

fn find_in_path(bin: &str) -> bool {
    let Some(path_var) = env::var_os("PATH") else {
        return false;
    };
    env::split_paths(&path_var).any(|dir| dir.join(bin).is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_app(id: &str, name: &str, generic: &str, comment: &str, cats: &[&str]) -> DesktopApp {
        DesktopApp {
            id: id.to_string(),
            name: name.to_string(),
            generic_name: generic.to_string(),
            comment: comment.to_string(),
            exec: format!("/usr/bin/{}", strip_desktop_suffix(id)),
            icon: id.to_string(),
            wm_class: String::new(),
            categories: cats.iter().map(|s| (*s).to_string()).collect(),
            terminal: false,
            desktop_path: PathBuf::from(format!("/usr/share/applications/{id}")),
        }
    }

    #[test]
    fn parse_desktop_entry_handles_valid_hidden_and_localized() {
        let valid = "\
[Desktop Entry]
Type=Application
Name=Files
Name[tr]=Dosyalar
GenericName=File Manager
Comment=Access and organize files
Exec=nautilus --new-window %U
Icon=org.gnome.Nautilus
StartupWMClass=org.gnome.Nautilus
Categories=GNOME;GTK;Utility;Core;FileManager;
Terminal=false

[Desktop Action new-window]
Name=New Window
Exec=nautilus --new-window
";
        let app = parse_desktop_entry(
            "org.gnome.Nautilus.desktop",
            valid,
            PathBuf::from("/usr/share/applications/org.gnome.Nautilus.desktop"),
            Some("tr_TR"),
        )
        .expect("should parse valid desktop entry");
        assert_eq!(app.name, "Dosyalar");
        assert_eq!(app.generic_name, "File Manager");
        assert_eq!(app.exec, "nautilus --new-window %U");
        assert_eq!(app.wm_class, "org.gnome.Nautilus");
        assert!(app.categories.contains(&"Utility".to_string()));
        assert!(!app.terminal);

        let hidden = "[Desktop Entry]\nType=Application\nName=Hidden\nExec=foo\nNoDisplay=true\n";
        assert!(parse_desktop_entry("h.desktop", hidden, PathBuf::new(), None).is_none());

        let link = "[Desktop Entry]\nType=Link\nName=Docs\nExec=firefox\n";
        assert!(parse_desktop_entry("l.desktop", link, PathBuf::new(), None).is_none());
    }

    #[test]
    fn split_exec_args_strips_field_codes_and_preserves_quotes() {
        assert_eq!(
            split_exec_args(r#"env "FOO=bar baz" /usr/bin/firefox %u --name 'My App' %%literal"#),
            vec!["env", "FOO=bar baz", "/usr/bin/firefox", "--name", "My App", "%literal"]
        );
        assert_eq!(
            split_exec_args("nautilus --new-window %U %F %i %c %k"),
            vec!["nautilus", "--new-window"]
        );
    }

    #[test]
    fn fuzzy_search_ranks_prefix_above_substring_and_subsequence() {
        let catalog = AppCatalog {
            apps: vec![
                sample_app("firefox.desktop", "Firefox Web Browser", "Web Browser", "Browse the web", &["Network"]),
                sample_app("files.desktop", "Files", "File Manager", "Browse folders", &["Utility"]),
                sample_app("terminal.desktop", "Terminal", "Command Line", "Use the command line", &["System"]),
                sample_app("gimp.desktop", "GNU Image Manipulation Program", "Image Editor", "Edit images", &["Graphics"]),
            ],
            favorites: Vec::new(),
        };

        let res = catalog.search("fir", None, 10);
        assert_eq!(res.first().map(|a| a.id.as_str()), Some("firefox.desktop"));

        let fz = catalog.search("fwb", None, 10);
        assert_eq!(fz.first().map(|a| a.id.as_str()), Some("firefox.desktop"));

        let cat = catalog.search("", Some("Graphics"), 10);
        assert_eq!(cat.len(), 1);
        assert_eq!(cat[0].id, "gimp.desktop");

        assert_eq!(
            catalog.find_by_app_id("firefox").map(|a| a.id.as_str()),
            Some("firefox.desktop")
        );
    }

    #[test]
    fn parse_unity_favorites_extracts_applications_only() {
        let raw = "['application://org.gnome.Nautilus.desktop', 'application://firefox.desktop', 'unity://running-apps', 'unity://expo-icon']";
        assert_eq!(
            parse_unity_favorites_list(raw),
            vec![
                "org.gnome.Nautilus.desktop".to_string(),
                "firefox.desktop".to_string()
            ]
        );
    }

    #[test]
    fn icon_resolution_prefers_direct_and_svg_over_png() {
        let base = env::temp_dir().join(format!("unity-rs-icon-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let unity_dir = base.join("unity");
        let theme_svg = base.join("Yaru/scalable/apps");
        let theme_png = base.join("Yaru/48x48/apps");
        let pixmaps = base.join("pixmaps");
        fs::create_dir_all(&unity_dir).unwrap();
        fs::create_dir_all(&theme_svg).unwrap();
        fs::create_dir_all(&theme_png).unwrap();
        fs::create_dir_all(&pixmaps).unwrap();

        let direct_svg = unity_dir.join("launcher_bfb.svg");
        let app_svg = theme_svg.join("firefox.svg");
        let app_png = theme_png.join("firefox.png");
        let pix_png = pixmaps.join("legacy.png");
        fs::write(&direct_svg, "<svg/>").unwrap();
        fs::write(&app_svg, "<svg/>").unwrap();
        fs::write(&app_png, "png").unwrap();
        fs::write(&pix_png, "png").unwrap();

        let yaru = base.join("Yaru");
        assert_eq!(
            resolve_icon_path_in("launcher_bfb", 48, [unity_dir.as_path()], [yaru.as_path()], [pixmaps.as_path()]),
            Some(direct_svg.clone())
        );
        assert_eq!(
            resolve_icon_path_in("firefox", 48, [unity_dir.as_path()], [yaru.as_path()], [pixmaps.as_path()]),
            Some(app_svg)
        );
        assert_eq!(
            resolve_icon_path_in("legacy", 48, [unity_dir.as_path()], [yaru.as_path()], [pixmaps.as_path()]),
            Some(pix_png)
        );
        assert_eq!(
            resolve_icon_path_in(
                direct_svg.to_str().unwrap(),
                48,
                [unity_dir.as_path()],
                [yaru.as_path()],
                [pixmaps.as_path()]
            ),
            Some(direct_svg)
        );

        let _ = fs::remove_dir_all(&base);
    }
}
