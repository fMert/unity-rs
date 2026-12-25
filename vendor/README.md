# Yerel bağımlılıklar

`sources/` dizininde Ubuntu 26.04 (resolute) sürüm arşivinden 52 kaynak paketin özgün dosyaları bulunur. Git alt modülü yoktur. `./unity-rs sources` SHA-256 değerlerini denetler, kaynakları `.unity/src/<ad>` altına açar ve Nux PCRE2 yamasını uygular. Lisans ve yazar bilgileri her paketin `debian/copyright` dosyasındadır.

Kilit dosyalarının her satırı SHA-256 ve [Ubuntu arşivine](https://archive.ubuntu.com/ubuntu/) göre göreli yolu içerir. Kaynak ve ikili paket dizinleri [imzalı sürüm dizinindeki](https://archive.ubuntu.com/ubuntu/dists/resolute/InRelease) SHA-256 kayıtlarıyla doğrulandı. [Ubuntu arşiv anahtarı](https://wiki.ubuntu.com/SecurityTeam/FAQ) için kullanılan parmak izi `F6ECB3762474EDA9D21B7022871920D1991BC93C`.

| Dosya | İçerik |
|---|---|
| sources.lock | main ve universe kaynak dizinlerinden 147 dosya |
| build-amd64.lock | Ubuntu araç zinciri ve Nux, Compiz, Unity derleme bağımlılıkları |
| desktop-amd64.lock | BAMF, HUD, göstergeler, lensler ve diğer masaüstü paketleri |
| wayland-amd64.lock | Önizleme için XWayland, sanal ekran, GTK 3 örneği ve yardımcı paketler |
| system-amd64.lock | Kurulum için APT'nin seçtiği diğer sistem bağımlılıkları |

Nux, Compiz, unity-session ve ana Unity kaynakları derlenir. Diğer bileşenler için kilitli Ubuntu ikilileri kullanılır. Bunların kaynaklarını düzenlemek tek başına kurulum paketini değiştirmez. Nux'un Ubuntu yaması kodu PCRE2'ye taşıyor. Yerel yama eksik kalan pkg-config bildirimini düzeltir.

Kilitler ilk sürümün anlık görüntüsüdür. Güncelleme sırasında main ve universe için hem source/Sources.xz hem binary-amd64/Packages.xz dizinlerini imzalı InRelease ile kontrol et. Paketleri boş APT durumuyla ve önerilen paketleri hariç tutarak yeniden çöz. Kurulum hedefleri `tools/install.rs` içinde. Yerel derlenen paketleri çalışma zamanı listelerinden çıkar. Kilitleri ve arşivleri birlikte güncelle. Açılmış kaynaklar korunur. Kaynak sürümü veya yama değiştiğinde ilgili `.unity/src/<ad>` dizinini yedekleyip temiz kopya aç. Eski önbellek olmadan derlemeyi ve kurulum simülasyonunu tekrarla.

## Wayland

`wayland-crates.tar.xz`, `wayland/Cargo.lock` ile sabitlenmiş Rust kaynaklarını ve paketlerin lisans dosyalarını içerir. `./unity-rs verify` arşivin SHA-256 değerini denetler. Derleme için Cargo kaynaklarını ağdan çekmek gerekmez. Smithay örnek kodunun kaynağı ve güncelleme adımları [Wayland notlarında](../wayland/README.md).
