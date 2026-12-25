# Unity 7 geliştirme ilkeleri

- Görsel ve davranışsal referans `unity7-original` etiketi (6f01ccb7) ile tam X11/Compiz oturumudur. Tema, panel geometrisi, ikonlar, yazı, animasyon zamanları, gölgeler, bulanıklık, global menü ve GTK/Qt davranışları korunur. Görsel bir değişikliği modernleştirme gerekçesiyle kabul etme.
- Çalışan özgün kodu koru. Yeni veya yeniden yazılması gereken uygulama kodunu Rust ile geliştir. C/C++ tarafındaki değişiklikleri gerekli bağlantılarla sınırla. Wayland önizlemesi Rust ve Smithay kullanır.
- Yeni işlevlerde önce mevcut projeleri incele. Lisansları uyumluysa hazır bileşeni veya gereken bölümünü yeniden kullan. Kaynağı, sürümü, lisansı ve gereken bildirimleri depoda sakla.
- Wayland değişikliklerinde `./unity-rs wayland-test` çalıştır. Bu test aktarım sırasında piksel farkı arar. Gerçek oturum eşdeğerliği için ayrıca özgün X11 referansını kullan. Ayrıntılar [Wayland notlarında](wayland/README.md).
- Önce `./unity-rs verify`, bağımlılıkları incelemek için `./unity-rs sources` kullan. `.unity/src` içindeki yerel düzenlemeleri kaybetme. Kalıcı değişiklikleri `vendor/patches` altında tut ve kaynak açma adımına bağla. Yeni yamayı temiz kaynakla test et.
- `./unity-rs build` ağdan doğrulanmış paketleri alır ve yalıtılmış ortamda derler. `./unity-rs bundle` son başarılı paketleri yeniden arşivler. Her ikisi de çevrimdışı APT çözümlemesini test eder. Ana sistemde `install` çalıştırmak, oturumu değiştirmek veya Compiz'i başlatmak test yöntemi değildir.
- Görsel çalışma için [kontrol listesine](docs/visual-parity.md) uy. Derleme, sanal ekran testi ve gerçek oturum karşılaştırmasını ayrı ayrı raporla.
- Kullanıcı kısa Türkçe özet ve düşük token tüketimi istiyor. Yeni ajan çalıştırmadan önce verilen model ve bütçeyi kontrol et.
