# Unity 7 Wayland önizlemesi

Depo kökünde `./unity-rs wayland` komutunu açık bir Wayland oturumundan çalıştır. Yerel Wayland + köksüz (rootless) XWayland oturumu denemek için `./unity-rs wayland-session` kullanılabilir. Pencereyi ana masaüstünün kapatma kısayoluyla veya terminalde Ctrl+C ile kapat. İlk çalıştırma için Rust 1.85 veya üstü, Cargo, libxkbcommon geliştirme dosyaları ve ana projenin derleme araçları gerekir. Başlatıcı eksik araçları APT ile kurmayı teklif eder.

Smithay ayrı bir Wayland soketi açar. Winit ana masaüstünde bir pencere oluşturur. `./unity-rs wayland` modunda XWayland bu sokete bağlanır ve Compiz ile Unity'ye ayrı bir X ekranı verir; böylece mevcut Unity, Nux ve tema kodu birebir çalışır. `./unity-rs wayland-session` modunda ise Smithay'in köksüz `X11Wm` pencere yöneticisi yerel Wayland istemcileriyle (`xdg-shell`, `xdg-decoration`, `wlr-layer-shell`, `primary-selection`, `viewporter`, `fractional-scale`, `xdg-activation`, `cursor-shape`) X11 uygulamalarını yan yana yönetir ve `$UNITY_WAYLAND_IPC` Unix soketi üzerinden Unity'nin `WaylandWindowManager` köprüsüne pencere olaylarını yayınlar. Bubblewrap içinde geçici bir ev dizini ve ayrı D-Bus oturumu kullanılır. Günlük `.unity/wayland-session.log` dosyasına yazılır.

Etkileşimli önizleme `/dev/dri/renderD128` erişilebilirse donanım hızlandırmasını kullanır (yazılımsal çizime zorlamak için `UNITY_WAYLAND_SOFTWARE=1`). Test modu deterministik piksel karşılaştırması için yazılımsal çizim ve sabit 1280×800 kullanır. Giriş yöneticisindeki Unity seçeneği X11 kullanmaya devam eder. Bu arşivde Winit için bir ana ekran oturumu gerekir. DRM/KMS arka ucunun bağımlılıkları henüz çevrimdışı arşivde bulunmadığı için doğrudan TTY oturumu desteklenmez.

Unity bazı kısayolları fiziksel tuşların birbirine göre konumundan hesaplar. Compiz önizlemesinde XWayland için `-nokeymap` kullanarak XKB geometrisini koruyoruz. Etkileşimli oturum `XKB_DEFAULT_*` ortam değişkenlerini aktarır; otomatik test deterministik düzen kullanır.

## Doğrulama

`./unity-rs wayland-test` komutu Xvfb içinde üç sınama yapar.

1. GTK 3'ün hazır `gtk3-demo` uygulaması `DISPLAY` olmadan yerel Wayland üzerinden bir pencere çizer.
2. `--session` modu köksüz XWayland (`X11Wm`) ve `$UNITY_WAYLAND_IPC` soketini açar; [IPC iletilerini ve olaylarını](tests/check-ipc.py), `xclock` ile büyütme, küçültme, geri yükleme, masaüstünü gösterme ve çalışma alanı geçişlerini, yerel Rust kabuğunun 30px panel / kısayol ekranı / anlık GTK global menü güncellemesini ve X11 GTK 3 uygulamasının (`GDK_BACKEND=x11 gtk3-demo`) köksüz XWayland üzerinde çalışmasını doğrular.
3. Önizleme ikinci bir Smithay örneğine yerel Wayland istemcisi olarak bağlanır. Test Unity kabuğunun kaydını doğrular. ImageMagick son kareyi hem XWayland içindeki görüntüyle hem de önceden doğrudan Xvfb üzerinde Compiz ve Unity ile alınan [X11 referansıyla](tests/unity-x11-1280x800.png) karşılaştırır. 1280×800 kısayol ekranında tek piksel farkı bile testi durdurur. Sonuçlar `.unity/captures/` altında saklanır.

Referans yalnızca İngilizce kısayol ekranını kapsar. Tam X11 oturumuyla görsel eşdeğerlik için [görsel kontrol listesi](../docs/visual-parity.md) ayrıca uygulanmalı.

## Kaynak ve lisanslar

Pencere yönetimi, giriş, protokol işleyicileri ve durum yönetiminde [Smithay Smallvil v0.7.0](https://github.com/Smithay/smithay/tree/a166cf4c94b5aedc332a65aa1dd753e8148829c3/smallvil) kaynakları uyarlandı. [MIT lisansı ve telif bildirimi](LICENSE.smithay) korunur. Derlemede kullanılan Smithay sürümü 0.7.1 (`backend_winit`, `backend_drm`, `backend_gbm`, `backend_libinput`, `backend_udev`, `backend_session_libseat`, `renderer_multi`, `desktop`, `wayland_frontend`, `xwayland` özellikleri; ek olarak MIT/Apache-2.0 lisanslı `encoding_rs`, `scopeguard`, `png`, `image` 0.25.8, `futures-lite` 2.7.0, MIT lisanslı `xcursor` 0.3.12, Apache-2.0 lisanslı `ab_glyph`, BSD-3-Clause lisanslı `tiny-skia`, MPL-2.0 lisanslı `resvg`, MIT lisanslı `zbus` ve `wayland-protocols-plasma` 0.3.12 [`appmenu.xml` LGPL-2.1-or-later], `wayland-scanner`/`wayland-server` ve GTK 3'ten alınan LGPL-2.1-or-later lisanslı `protocols/gtk-shell.xml` dosyası `vendor/wayland-crates.tar.xz` ile birlikte saklanır). Saf Rust Unity 7 kabuğu (Panel, Launcher, Dash, HUD, Switcher, Kısayollar, Oturum Diyaloğu, Spread/Expo ve 0-kopya GPU Dual-Kawase bulanıklık) doğrudan `unity-wayland` içinde çalışır; kabuk için Nux veya XWayland gerekmez. GTK 3 örneği, XWayland ve ImageMagick ayrı programlar olarak çalıştırılır.

Rust bağımlılıklarını güncellerken kilit dosyasını ve lisansları kontrol et. Depo kökünden aşağıdaki komutlarla arşivi yeniden oluştur. Ardından `./unity-rs verify` ve `./unity-rs wayland-test` çalıştır.

```sh
mkdir -p .unity/repack
cargo vendor --versioned-dirs --locked --manifest-path wayland/Cargo.toml .unity/repack/wayland-vendor
tar --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner -C .unity/repack -cJf vendor/wayland-crates.tar.xz wayland-vendor
sha256sum vendor/wayland-crates.tar.xz > vendor/wayland-crates.sha256
```
