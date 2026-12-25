// SPDX-License-Identifier: GPL-3.0-or-later
//! Offline after the first download. Only the last install step touches the host.
#[path="wayland.rs"] mod wayland;
use std::{
    env, fs, io,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
};
type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const SOURCES: &str = include_str!("../vendor/sources.lock");
const BUILD: &str = include_str!("../vendor/build-amd64.lock");
const DESKTOP: &str = include_str!("../vendor/desktop-amd64.lock");
const CACHE: &str = ".unity/debs";
const ROOT: &str = ".unity/sysroot";
const WORK: &str = ".unity/packages";
const REVISION: &str = "+unityrs2";
const LOCAL: &[&str] = &["nux", "compiz", "unity-session", "unity"];

fn run(cmd: &mut Command) -> Result {
    if !cmd.status()?.success() {
        return Err(format!("Failed: {cmd:?}").into());
    }
    Ok(())
}

fn entries(lock: &str) -> impl Iterator<Item = (&str, &str)> {
    lock.lines()
        .map(|l| l.split_once(' ').expect("invalid lock file"))
}

fn leaf(path: &str) -> &str {
    path.rsplit('/').next().unwrap()
}

fn valid(path: &Path, hash: &str) -> Result<bool> {
    if !path.is_file() {
        return Ok(false);
    }
    let out = Command::new("sha256sum").arg(path).output()?;
    Ok(out.status.success() && out.stdout.split(|&b| b == b' ').next() == Some(hash.as_bytes()))
}

fn download(hash: &str, name: &str) -> Result {
    let dest = Path::new(CACHE).join(leaf(name));
    if valid(&dest, hash)? {
        return Ok(());
    }
    let tmp = dest.with_extension("part");
    for host in [
        "archive.ubuntu.com",
        "mirrors.edge.kernel.org",
        "us.archive.ubuntu.com",
    ] {
        let ok = Command::new("curl")
            .args([
                "-q",
                "-fsSL",
                "--proto",
                "=https",
                "--connect-timeout",
                "12",
                "--max-time",
                "180",
                "-o",
            ])
            .arg(&tmp)
            .arg(format!("https://{host}/ubuntu/{name}"))
            .status()?
            .success();
        if ok && valid(&tmp, hash)? {
            fs::rename(tmp, dest)?;
            return Ok(());
        }
    }
    Err(format!("Unable to fetch or verify {name}").into())
}

fn fetch(lock: &str) -> Result {
    fs::create_dir_all(CACHE)?;
    eprintln!("Checking {} Ubuntu packages…", lock.lines().count());
    thread::scope(|s| {
        let jobs: Vec<_> = (0..10)
            .map(|i| {
                s.spawn(move || -> Result {
                    for (hash, name) in entries(lock).skip(i).step_by(10) {
                        download(hash, name)?;
                    }
                    Ok(())
                })
            })
            .collect();
        for j in jobs {
            j.join().unwrap()?;
        }
        Ok(())
    })
}

fn sources(extract: bool) -> Result {
    for (hash, name) in entries(SOURCES) {
        let file = Path::new("vendor/sources").join(leaf(name));
        if !valid(&file, hash)? {
            return Err(format!("Missing or changed: {}", file.display()).into());
        }
    }
    eprintln!("Verified {} source files.", SOURCES.lines().count());
    if !extract {
        return Ok(());
    }
    fs::create_dir_all(".unity/src")?;
    for (_, name) in entries(SOURCES).filter(|(_, n)| n.ends_with(".dsc")) {
        let pkg = leaf(name).split('_').next().unwrap();
        let dest = Path::new(".unity/src").join(pkg);
        if dest.exists() {
            continue;
        } // never overwrite local work
        let tmp = dest.with_extension("new");
        if tmp.exists() {
            fs::remove_dir_all(&tmp)?;
        }
        run(Command::new("dpkg-source")
            .args(["--no-check", "-x"])
            .arg(Path::new("vendor/sources").join(leaf(name)))
            .arg(&tmp))?;
        if pkg == "nux" {
            run(Command::new("patch")
                .args(["-p1", "-d"])
                .arg(&tmp)
                .stdin(fs::File::open("vendor/patches/nux-pcre2.patch")?))?;
        }
        fs::rename(tmp, dest)?;
    }
    Ok(())
}

// Extract without running Ubuntu maintainer scripts. dpkg-shlibdeps needs the
// file ownership lists, shlibs and symbols in addition to the library files.
fn unpack(root: &Path, deb: &Path, status: &mut fs::File) -> Result {
    use io::Write;
    let control = root.join("control");
    run(Command::new("dpkg-deb").arg("-e").arg(deb).arg(&control))?;
    let text = fs::read_to_string(control.join("control"))?;
    let pkg = text
        .lines()
        .next()
        .and_then(|l| l.strip_prefix("Package: "))
        .ok_or("missing Package")?;
    let info = root.join("var/lib/dpkg/info");
    writeln!(
        status,
        "Status: install ok installed\n{}\n",
        text.trim_end()
    )?;
    for suffix in ["shlibs", "symbols"] {
        let src = control.join(suffix);
        if src.exists() {
            fs::rename(src, info.join(format!("{pkg}.{suffix}")))?;
        }
    }
    fs::remove_dir_all(control)?;
    let mut stream = Command::new("dpkg-deb")
        .arg("--fsys-tarfile")
        .arg(deb)
        .stdout(Stdio::piped())
        .spawn()?;
    let files = Command::new("tar")
        .args(["--no-same-owner", "-xvf", "-", "-C"])
        .arg(root)
        .stdin(stream.stdout.take().unwrap())
        .output()?;
    if !stream.wait()?.success() || !files.status.success() {
        return Err(format!(
            "Extracting {pkg}: {}",
            String::from_utf8_lossy(&files.stderr)
        )
        .into());
    }
    let mut list = fs::File::create(info.join(format!("{pkg}.list")))?;
    for f in std::str::from_utf8(&files.stdout)?.lines() {
        let path = f.trim_end_matches('/');
        writeln!(
            list,
            "{}",
            if path == "." {
                "/."
            } else {
                path.trim_start_matches('.')
            }
        )?;
    }
    if text.lines().any(|l| l == "Multi-Arch: same") {
        for ext in ["list", "shlibs", "symbols"] {
            let file = info.join(format!("{pkg}.{ext}"));
            if file.exists() {
                fs::hard_link(file, info.join(format!("{pkg}:amd64.{ext}")))?;
            }
        }
    }
    Ok(())
}

fn sysroot() -> Result {
    let root = Path::new(ROOT);
    let marker = root.join(".packages");
    if fs::read_to_string(&marker).ok().as_deref() == Some(BUILD) {
        return Ok(());
    }
    fetch(BUILD)?;
    if root.exists() {
        fs::remove_dir_all(root)?;
    }
    for dir in [
        "dev",
        "etc",
        "proc",
        "root",
        "run",
        "sys",
        "tmp",
        "usr",
        "work",
        "var/lib/dpkg/info",
        "var/lib/dpkg/updates",
        "var/lib/dpkg/triggers",
    ] {
        fs::create_dir_all(root.join(dir))?;
    }
    for dir in ["bin", "sbin", "lib", "lib64"] {
        symlink(format!("usr/{dir}"), root.join(dir))?;
    }
    let mut status = fs::File::create(root.join("var/lib/dpkg/status"))?;
    eprintln!("Preparing local Ubuntu build environment…");
    for (_, name) in entries(BUILD) {
        unpack(root, &Path::new(CACHE).join(leaf(name)), &mut status)?;
    }
    fs::write(root.join("etc/passwd"), "root:x:0:0:root:/root:/bin/bash\n")?;
    fs::write(root.join("etc/group"), "root:x:0:\n")?;
    symlink("ubuntu", root.join("etc/dpkg/origins/default"))?;
    for (link, target) in [
        ("awk", "mawk"),
        ("cc", "gcc"),
        ("c++", "g++"),
        ("aclocal", "aclocal-1.18"),
        ("automake", "automake-1.18"),
        ("fakeroot", "fakeroot-sysv"),
        ("which", "which.debianutils"),
    ] {
        let path = root.join("usr/bin").join(link);
        if path.symlink_metadata().is_err() {
            symlink(target, path)?;
        }
    }
    fs::write(marker, BUILD)?;
    Ok(())
}

fn sandbox(cmd: &[&str]) -> Command {
    let mut b = Command::new("bwrap");
    let jobs = thread::available_parallelism().map_or(2, |n| n.get().min(12));
    b.args([
        "--die-with-parent",
        "--unshare-all",
        "--uid",
        "0",
        "--gid",
        "0",
        "--bind",
        ROOT,
        "/",
        "--dev",
        "/dev",
        "--proc",
        "/proc",
        "--ro-bind",
        "/sys",
        "/sys",
        "--bind",
        WORK,
        "/work",
        "--clearenv",
        "--setenv",
        "PATH",
        "/usr/sbin:/usr/bin:/sbin:/bin",
        "--setenv",
        "HOME",
        "/root",
        "--setenv",
        "LC_ALL",
        "C.UTF-8",
        "--setenv",
        "DEB_BUILD_OPTIONS",
        &format!("nocheck parallel={jobs} nostrip"),
        "--setenv",
        "DEB_CFLAGS_MAINT_APPEND",
        "-g0",
        "--setenv",
        "DEB_CXXFLAGS_MAINT_APPEND",
        "-g0",
        "--chdir",
        "/work",
    ])
    .args(cmd);
    b
}

fn package(pkg: &str) -> Result {
    let dst = Path::new(WORK).join(pkg);
    if pkg == "unity" {
        fs::create_dir(&dst)?;
        let mut copy = Command::new("cp");
        copy.arg("-a");
        for f in fs::read_dir(".")? {
            let f = f?;
            if !matches!(f.file_name().to_str(), Some(".unity" | ".git" | "vendor")) {
                copy.arg(f.path());
            }
        }
        run(copy.arg(&dst))?;
    } else {
        run(Command::new("cp")
            .arg("-a")
            .arg(Path::new(".unity/src").join(pkg))
            .arg(&dst))?;
    }
    // Keep local binaries distinguishable from the archive versions in APT.
    let path = dst.join("debian/changelog");
    let old = fs::read_to_string(&path)?;
    let header = old
        .lines()
        .next()
        .ok_or("missing changelog")?
        .replacen(") ", &format!("{REVISION}) "), 1);
    let date = old
        .lines()
        .find_map(|l| l.strip_prefix(" -- ")?.split_once(">  ").map(|p| p.1))
        .ok_or("missing date")?;
    fs::write(path,format!("{header}\n\n  * Local Unity workspace build.\n\n -- Unity Workspace <build@localhost>  {date}\n\n{old}"))?;
    let log = format!(".unity/{pkg}-build.log");
    eprintln!("Building {pkg} → {log}");
    let f = fs::File::create(&log)?;
    let result = sandbox(&["env", "-C", pkg, "dpkg-buildpackage", "-b", "-us", "-uc"])
        .stdout(f.try_clone()?)
        .stderr(f)
        .status()?;
    if !result.success() {
        run(Command::new("tail").args(["-n", "15", &log]))?;
        return Err(format!("{pkg} build failed. See {log}").into());
    }
    Ok(())
}

fn build() -> Result {
    if env::consts::ARCH != "x86_64" {
        return Err("Requires Linux amd64".into());
    }
    sources(true)?;
    sysroot()?;
    let work = Path::new(WORK);
    if work.exists() {
        fs::remove_dir_all(work)?;
    }
    fs::create_dir_all(work)?;
    run(&mut sandbox(&["ldconfig"]))?;
    for &pkg in LOCAL {
        package(pkg)?;
        if pkg == "nux" || pkg == "compiz" {
            run(&mut sandbox(&[
                "bash",
                "-ec",
                "for f in ./*.deb; do dpkg-deb -x \"$f\" /; done; ldconfig",
            ]))?;
        }
    }
    Ok(())
}

const SYSTEM: &str = include_str!("../vendor/system-amd64.lock");
const DIST: &str = ".unity/Unity-7.7.1-ubuntu-26.04-amd64";
const RUNTIME: &str = "
libnux-4.0-0 libnux-4.0-common nux-tools compiz compiz-core compiz-gnome
compiz-plugins-default libcompizconfig0 libdecoration0t64 unity-session
unity unity-services unity-schemas libunity-core-6.0-9 unity-uwidgets";

fn test_bundle() -> Result {
    // Do not allow the build environment's installed packages to satisfy
    // dependencies that should have been shipped in the archive.
    fs::write(".unity/empty-status", "")?;
    let plan = sandbox(&[
        "--ro-bind",
        DIST,
        "/bundle",
        "--ro-bind",
        ".unity/empty-status",
        "/var/lib/dpkg/status",
        "/bundle/install",
        "--simulate",
        "--offline",
    ])
    .output()?;
    fs::write(".unity/apt-plan.log", &plan.stdout)?;
    if !plan.status.success() {
        return Err(format!(
            "Offline APT simulation failed: {}",
            String::from_utf8_lossy(&plan.stderr)
        )
        .into());
    }
    let output = std::str::from_utf8(&plan.stdout)?;
    for name in ["unity", "unity-session", "compiz", "libnux-4.0-0"] {
        let prefix = format!("Inst {name} ");
        if !output
            .lines()
            .any(|l| l.starts_with(&prefix) && l.contains(REVISION))
        {
            return Err(format!("APT did not select the local build of {name}").into());
        }
    }
    eprintln!("Offline APT simulation passed.");
    Ok(())
}

fn bundle() -> Result {
    let mut files = Vec::<PathBuf>::new();
    for name in RUNTIME.split_whitespace() {
        let src = fs::read_dir(WORK)?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .find(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(&format!("{name}_"))
                    && p.extension().is_some_and(|e| e == "deb")
            })
            .ok_or_else(|| format!("Missing {name}. Run ./unity-rs build"))?;
        // Older builds launched a second, incompatible C++ shell in --session.
        if !src.file_name().unwrap().to_string_lossy().contains(REVISION) {
            return Err(format!("Stale {name} package. Run ./unity-rs build before bundling").into());
        }
        files.push(src);
    }
    for lock in [DESKTOP, SYSTEM, wayland::RUNTIME] {
        fetch(lock)?;
        files.extend(entries(lock).map(|(_, n)| Path::new(CACHE).join(leaf(n))));
    }
    let dir = Path::new(DIST);
    if dir.exists() {
        fs::remove_dir_all(dir)?;
    }
    let pool = dir.join("pool");
    fs::create_dir_all(&pool)?;
    let sums = dir.join("SHA256SUMS");
    let mut hash = Command::new("sha256sum");
    for file in files {
        let name = file.file_name().unwrap();
        fs::copy(&file, pool.join(name))?;
        hash.arg(Path::new("pool").join(name));
    }
    run(hash.current_dir(dir).stdout(fs::File::create(&sums)?))?;
    let wayland_sum_file = dir.join("WAYLAND.sha256");
    let bin_path = wayland::compositor_release()?;
    fs::copy(&bin_path, dir.join("unity-wayland"))?;
    run(Command::new("sha256sum")
        .arg("unity-wayland")
        .current_dir(dir)
        .stdout(fs::File::create(&wayland_sum_file)?))?;
    run(Command::new("rustc")
        .args([
            "--edition=2021",
            "-C",
            "target-feature=+crt-static",
            "-C",
            "strip=symbols",
            "tools/install.rs",
            "-o",
        ])
        .arg(dir.join("install"))
        .env("UNITY_SUMS", sums.canonicalize()?)
        .env("UNITY_WAYLAND_SUM", wayland_sum_file.canonicalize()?))?;
    test_bundle()?;
    let archive = format!("{DIST}.tar");
    let tmp = format!("{archive}.part");
    run(Command::new("tar").args(["-cf", &tmp, "-C", ".unity", leaf(DIST)]))?;
    fs::rename(tmp, &archive)?;
    eprintln!("Created {archive}");
    Ok(())
}

fn main() -> Result {
    match env::args().nth(1).as_deref() {
        Some("wayland") => wayland::preview(wayland::Mode::Unity),
        Some("wayland-session") => wayland::preview(wayland::Mode::Session),
        Some("wayland-test") => wayland::preview(wayland::Mode::Test),
        Some("verify") => sources(false).and_then(|_| wayland::verify()),
        Some("sources") => sources(true),
        Some("bundle") => bundle(),
        Some("build") => {
            build()?;
            bundle()
        }
        Some("install") => {
            build()?;
            bundle()?;
            run(&mut Command::new(Path::new(DIST).join("install")))
        }
        _ => Err("Invalid command".into()),
    }
}
