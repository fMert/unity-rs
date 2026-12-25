# Unity 7.7.1 görsel ve davranışsal doğrulama

## Referans

`unity7-original` (6f01ccb7) ile tam X11/Compiz oturumu aç. Karşılaştırılan oturumlarda aynı GTK ve Qt temalarını, ikonları, fontları, yazı yumuşatmayı, duvar kâğıdını, dili, Compiz profilini ve GSettings değerlerini kullan. Tema ve paket sürümlerini kaydet. Saati ve göstergeleri karşılaştırırken değişen içeriği ayrıca işaretle.

İlk örnek 1920×1080, %100 ve 96 DPI olsun. Küçük ekran, %150, %200 ve farklı ölçekli iki monitörle tekrarla. Normal ve düşük grafik profillerini ayrı karşılaştır. Durağan kareleri kayıpsız PNG olarak sakla. Animasyonları aynı kare hızında kaydet. Piksel farklarını ve zamanlama sapmalarını açıklamadan onay verme.

## Kontrol listesi

Her madde için referans ve aday görüntülerini, kullanılan ayarları ve sonucu birlikte sakla. Ayrıntılı etkileşim senaryoları [manual-tests](../manual-tests/) altında.

- [ ] Panelin %100 ölçekte 30 piksel yükseklik, saydamlık ve maksimize pencereyle birleşme davranışını kontrol et. Başlık, düğmeler, göstergeler, Alt ve yerel menüleri de karşılaştır.
- [ ] Launcher'ı solda ve altta dene. Duvar kâğıdından türeyen renk, çalışan pencere işaretleri, kenar baskısı, otomatik gizlenme, sağ tık ve sürükle bırak davranışını karşılaştır.
- [ ] Dash arama, filtreler, önizleme, kaydırma, parıltı, doku, kenarlar ve üç bulanıklık modunu karşılaştır. Hareketli bir pencere üzerinde de dene.
- [ ] HUD, Super tuşunun kısa ve uzun basışları, kısayol ekranı, Alt+Tab ve pencere önizlemelerini dene. Uzun Türkçe başlıkları ve odak dönüşünü kontrol et.
- [ ] Normal ve maksimize GTK ve Qt pencerelerini dene. Uygulamanın kendi çizdiği başlıkların çift görünmediğini ve desteklenen menülerin doğru pencereye ait olduğunu kontrol et.
- [ ] Gölgeler, aktif/pasif düğmeler, taşıma, yeniden boyutlandırma, çalışma alanları, Spread ve masaüstünü göster efektlerini karşılaştır.
- [ ] Monitör çıkarma, ölçek değişimi ve ekranlar arası geçişte panel, Launcher, imleç ve metin hizasını denetle.
- [ ] Kilit, uykudan dönüş ve oturum kapatma ekranlarını tüm monitörlerde kontrol et. Kilitliyken alttaki uygulamalar görünmemeli ve giriş almamalı.

## Yanıltıcı sonuçlar

`unity-standalone/StandaloneUnity.cpp` bulanıklığı kapatır ve kısayol yönetimini taklit eder. Xvfb de gerçek GPU, oturum servisleri ve monitörleri temsil etmez. İkisi de ilk çalıştırma kontrolü sağlar. Görsel eşitlik için tam oturum gerekir.

`unity-shared/ThemeSettings.cpp` kullanıcı ve sistem tema dizinlerini tarar. `UnityPanelWidget` ve `UnityDecoration` için GTK stillerini, harici düğme dosyalarını, `unity-icon-theme` ve `resources/dash-widgets.json` kaynaklarını kontrol et. Eksik bir harici tema sessizce varsayılan çizime dönülmesine yol açabilir.
