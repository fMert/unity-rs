# Unity 7 Wayland önizlemesi

Depo kökünde `./unity-rs wayland` komutunu açık bir Wayland oturumundan çalıştır. Pencereyi ana masaüstünün kapatma kısayoluyla veya terminalde Ctrl+C ile kapat. İlk çalıştırma için Rust 1.85 veya üstü, Cargo, libxkbcommon geliştirme dosyaları ve ana projenin derleme araçları gerekir. Başlatıcı eksik araçları APT ile kurmayı teklif eder.

Smithay ayrı bir Wayland soketi açar. Winit ana masaüstünde tek bir pencere oluşturur. XWayland bu sokete bağlanır ve Compiz ile Unity'ye ayrı bir X ekranı verir. Böylece mevcut Unity, Nux ve tema kodu aynı şekilde çalışır. Bubblewrap içinde geçici bir ev dizini ve ayrı D-Bus oturumu kullanılır. Günlük `.unity/wayland-session.log` dosyasına yazılır.

Önizleme yazılımsal çizim ve tek ekran kullanır. Tam oturum hizmetleri çalışmadığı için duvar kâğıdı ve panel göstergeleri eksik kalabilir. Yerel Wayland pencerelerini Unity başlatıcısı ve global menüyle bütünleştirme henüz yapılmadı. Giriş yöneticisindeki Unity seçeneği X11 kullanmaya devam eder.

Unity bazı kısayolları fiziksel tuşların birbirine göre konumundan hesaplar. XWayland için `-nokeymap` kullanarak XKB geometrisini koruyoruz. Bu ilk sürüm varsayılan ABD klavye düzenini kullanır. Ana oturumun klavye düzeni değişiklikleri aktarılmaz.

## Doğrulama

`./unity-rs wayland-test` komutu Xvfb içinde iki sınama yapar.

1. GTK 3'ün hazır `gtk3-demo` uygulaması `DISPLAY` olmadan Wayland üzerinden bir pencere çizer.
2. Önizleme ikinci bir Smithay örneğine yerel Wayland istemcisi olarak bağlanır. Test Unity kabuğunun kaydını doğrular. ImageMagick son kareyi hem XWayland içindeki görüntüyle hem de önceden doğrudan Xvfb üzerinde Compiz ve Unity ile alınan [X11 referansıyla](tests/unity-x11-1280x800.png) karşılaştırır. 1280×800 kısayol ekranında tek piksel farkı bile testi durdurur. Sonuçlar `.unity/captures/` altında saklanır.

Referans yalnızca İngilizce kısayol ekranını kapsar. Tam X11 oturumuyla görsel eşdeğerlik için [görsel kontrol listesi](../docs/visual-parity.md) ayrıca uygulanmalı.

## Kaynak ve lisanslar

Pencere yönetimi, giriş, protokol işleyicileri ve durum yönetiminde [Smithay Smallvil v0.7.0](https://github.com/Smithay/smithay/tree/a166cf4c94b5aedc332a65aa1dd753e8148829c3/smallvil) kaynakları uyarlandı. [MIT lisansı ve telif bildirimi](LICENSE.smithay) korunur. Derlemede kullanılan Smithay sürümü 0.7.1. GTK 3 örneği, XWayland ve ImageMagick ayrı programlar olarak çalıştırılır.

Rust bağımlılıklarını güncellerken kilit dosyasını ve lisansları kontrol et. Depo kökünden aşağıdaki komutlarla arşivi yeniden oluştur. Ardından `./unity-rs verify` ve `./unity-rs wayland-test` çalıştır.

```sh
mkdir -p .unity/repack
cargo vendor --versioned-dirs --locked --manifest-path wayland/Cargo.toml .unity/repack/wayland-vendor
tar --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner -C .unity/repack -cJf vendor/wayland-crates.tar.xz wayland-vendor
sha256sum vendor/wayland-crates.tar.xz > vendor/wayland-crates.sha256
```
