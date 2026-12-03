# FrameFix

AI ile üretilen videolarda (Seedance 2.5 vb.) görülen **çift kare** ve **kare atlama** takılmalarını bulan, önizleten ve düzelten macOS uygulaması. Rust ile yazıldı. Arayüzü Türkçedir.

![FrameFix](docs/ekran.png)

## Kurulum: hazır DMG

1. `FrameFix.dmg` dosyasını çift tıklayıp açın.
2. `FrameFix.app`'i yanındaki **Applications** klasörüne sürükleyin.
3. Terminal'de şu satırı bir kez çalıştırın:

   ```bash
   xattr -cr /Applications/FrameFix.app
   ```

   Uygulama Apple'ın ücretli geliştirici imzasıyla imzalı olmadığı için macOS ilk açılışta engeller; bu satır engeli yalnızca FrameFix için kaldırır. Terminal kullanmak istemezseniz uygulamayı bir kez açmayı deneyin, ardından **Sistem Ayarları → Gizlilik ve Güvenlik → Yine de Aç** deyin.

ffmpeg 7.1 uygulamanın içinde gelir, ayrıca bir şey kurmak gerekmez. macOS 12 veya üstü gerekir; Apple Silicon ve Intel Mac'lerde çalışır.

DMG, Linux üzerinde `tools/macos-dmg/build_dmg.sh` ile üretilir (zig ile çapraz derleme, ad-hoc imza).

## Şirket hesabıyla giriş

FrameFix yalnızca şirket içinde kullanılır. Uygulama açılınca şirket Google hesabıyla giriş ister; giriş yapılmadan hiçbir ekranı açılmaz. DMG başkasına geçse bile şirket hesabı olmayan biri uygulamayı kullanamaz.

1. **Google ile giriş yap**'a basın. Tarayıcıda Google'ın kendi giriş sayfası açılır.
2. Şirket hesabınızı seçin. Sekmede "Giriş tamamlandı" yazınca FrameFix'e dönün.

- Yalnızca şirket alan adındaki Google Workspace hesapları kabul edilir. Kişisel Gmail ya da başka bir şirketin hesabı uygulama tarafından reddedilir.
- Giriş bir kez yapılır. Oturum Mac'in Anahtar Zinciri'nde saklanır; her açılışta ve uygulama açıkken saatte bir Google'a sorulur. Hesap kapatılırsa ya da izni kaldırılırsa uygulama kilitlenir (süren bir analiz ya da kayıt varsa o bittikten sonra).
- İnternet yoksa son doğrulamadan sonra 7 gün açılmaya devam eder; sonra internete bağlanmak gerekir.
- Sağ üstteki hesap adına tıklayıp **Çıkış yap** diyebilirsiniz.
- Komut satırı aracı aynı oturumu kullanır. Uygulamada giriş yapmadıysanız `framefix-cli login` ile giriş yapabilirsiniz.

### Yöneticiler için: Google kurulumu ve derleme

Giriş, şirketin Google Cloud projesindeki bir OAuth istemcisiyle çalışır (bir kez kurulur):

1. console.cloud.google.com'da bir proje açın.
2. **Google Auth Platform → Get started**: uygulama adı FrameFix. **Audience:**
   - Proje şirketin Google Workspace organizasyonu altındaysa **Internal** seçin; Google da yalnızca şirket hesaplarını kabul eder.
   - Proje kişisel bir hesapta açıldıysa Internal seçilemez (girişte `403 org_internal` hatası). **External** seçip **Testing** durumunda bırakın. Uygulama yalnızca temel bilgileri (`openid email profile`) istediği için test kullanıcısı listesi ve 7 günlük oturum sınırı uygulanmaz; şirket dışı hesapları uygulamanın kendisi reddeder.
3. **Clients → Create client → Desktop app**. Client ID ve Client secret'ı alın.

Bu değerler repoya girmez. Derleme yapan bilgisayarda `tools/macos-dmg/auth.env` dosyasına yazılır (`.gitignore`'da):

```
FRAMEFIX_GOOGLE_CLIENT_ID=123-abc.apps.googleusercontent.com
FRAMEFIX_GOOGLE_CLIENT_SECRET=GOCSPX-...
FRAMEFIX_ALLOWED_DOMAINS=sirket.com
```

`build_dmg.sh` bu dosya ya da ortam değişkenleri olmadan derlemez (bilerek girişsiz derlemek için `FRAMEFIX_NO_AUTH=1`). Masaüstü uygulamalarında client secret Google'ın tanımıyla gerçek bir gizli bilgi değildir; asıl koruma uygulamadaki alan adı denetimidir (Internal kitlede Google da ayrıca denetler). Yine de herkese açık bir yere koymayın.

Bilinen sınır: uygulamayı tersine mühendislikle kırmayı bilen biri girişi atlatabilir; kaynak koda erişen biri girişsiz derleyebilir. Bu yüzden kaynak kodu yalnızca geliştirecek kişilerle paylaşın, diğerlerine DMG verin.

## Güncellemeler

Yeni bir sürüm yayımlanınca uygulamanın sağ üstünde yeşil **Yeni sürüm** düğmesi görünür. Tıklayınca sürüm notları açılır; **Şimdi güncelle** denince FrameFix yeni sürümü indirir, SHA-256 ile doğrular, kendi yerine kurar ve yeniden açılır. Analiz ya da kayıt sürerken güncelleme başlatılamaz.

- Yeni sürüme açılışta ve uygulama açıkken 6 saatte bir bakılır. Elle bakmak için: hesap menüsü ya da **Ayarlar → Güncellemeleri denetle**.
- Güncelleme için FrameFix'in bulunduğu klasöre (genelde Uygulamalar) yazılabilmesi gerekir; Mac'te yönetici hesabı yeterlidir. Yazılamazsa pencere indirilen dosyayı Finder'da gösterir, elle kurulur.
- Uygulamanın kendi indirdiği güncellemede macOS karantina işareti olmaz; `xattr` satırı yalnızca ilk DMG kurulumunda gerekir.
- Komut satırından: `framefix-cli update` (bakar), `framefix-cli update --install` (indirip kurar).

### Yöneticiler için: iki depo ve yayımlama

Kaynak kod ile sürüm dosyaları ayrı, ikisi de gizli iki GitHub deposundadır:

| Depo | İçerik | Kim erişir |
|---|---|---|
| `framefix` | kaynak kod | yalnızca geliştirenler |
| `framefix-releases` | yalnızca sürüm dosyaları (Releases) | uygulama, gömülü salt okunur anahtarla |

Uygulamaya gömülen anahtar, GitHub'da yalnızca `framefix-releases` deposuna **Contents: Read-only** izinli bir *fine-grained personal access token*'dır. Kaynak koda erişemez, hiçbir şeyi değiştiremez. `auth.env`'e eklenir:

```
FRAMEFIX_UPDATE_TOKEN=github_pat_...
FRAMEFIX_UPDATE_REPO=kullanici/framefix-releases
```

Anahtarın süresi dolarsa ya da silinirse uygulamalar yeni sürümleri göremez (hesap menüsündeki elle denetim bunu söyler); yeni anahtarla derlenen sürüm elle (DMG ile) kurulur. Bu yüzden anahtarı süresiz ya da uzun süreli oluşturun.

Yeni sürüm yayımlamak:

1. `Cargo.toml`'daki sürümü artırın (ör. `1.7.1`) ve `tools/macos-dmg/Kurulum.txt`'ye o sürümün notlarını ekleyin (`1.7.1` başlığı, altında `-----`).
2. `bash tools/macos-dmg/build_dmg.sh` çalıştırın. DMG'nin yanında `dist/release-<sürüm>/` klasörü oluşur:
   - `FrameFix-<sürüm>-mac.zip`: uygulama içi güncellemenin indirdiği paket
   - `FrameFix-<sürüm>-mac.zip.sha256`: doğrulama özeti
   - `FrameFix-<sürüm>.dmg.zip`: elle kurulum için DMG
   - `notlar.md`: sürüm notları
3. `framefix-releases` deposunda **Releases → Draft a new release**: etiket `v<sürüm>` (ör. `v1.7.1`), başlık `FrameFix <sürüm>`, açıklamaya `notlar.md`'nin içeriği, dosyalara ilk üçü. **Publish release**. (`gh` kuruluysa: `bash tools/release.sh`.)

Uygulamalar yeni sürümü birkaç saat içinde, ya da bir sonraki açılışta görür. Etiket, paketteki sürümle aynı olmalıdır; değilse güncelleme kurulmadan durur.

## Kurulum: kaynaktan derleme

Terminal'i açıp bu klasöre geçin ve çalıştırın:

```bash
cd ~/Downloads/framefix
bash scripts/build_mac_app.sh --install
```

Betik şunları kendisi yapar:

- Xcode komut satırı araçlarını kontrol eder; yoksa kurulum penceresini açar.
- Rust yoksa kurar, eskiyse günceller.
- ffmpeg yoksa Homebrew ile kurar.
- Uygulamayı derleyip `FrameFix.app` olarak `/Applications` klasörüne koyar.

İlk derleme birkaç dakika sürer. `--install` vermezseniz uygulama `dist/FrameFix.app` olarak kalır. Apple Silicon ve Intel için tek paket isterseniz `--universal` ekleyin.

Homebrew kurulu değilse önce https://brew.sh adresindeki komutu çalıştırın. Ya da ffmpeg'i başka yoldan kurup uygulamadaki **Ayarlar → ffmpeg klasörü seç** ile gösterin.

## Kullanım

1. **Videoları ekleyin.** Bir ya da birden çok videoyu (veya bir klasörü) FrameFix'e sürükleyip bırakın ya da **Video Ekle…** ile seçin. Videolar alttaki **Kaynaklar** şeridine dizilir ve sırayla analiz edilir. İncelemek istediğiniz videonun kartına tıklayın (bkz. *Kaynaklar ve toplu dışa aktarma*).
2. **Tespitlere bakın.**
   - Üstteki grafik her kare geçişindeki hareketi gösterir. Normal geçiş 1×, çift kare 0×, bir kare atlama 2× seviyesindedir.
   - Tespitler renkli noktalarla işaretlidir. Noktaya tıklamak o tespite gider.
3. **Önizleyin.**
   - Bir tespit seçince sağda *Önce* (orijinal) ve *Sonra* (düzeltilmiş) kareler görünür.
   - **▶ Oynat** ile o bölümü gerçek hızda döngüde izleyin. Takılmanın gidip gitmediğini gözünüzle görürsünüz.
   - Yavaş inceleme için ½× ya da ¼× hızı seçin.
   - **Yan yana** modu iki versiyonu birlikte oynatır.
4. **Hatalı tespiti kapatın.** Kartın solundaki onay kutusunu kaldırın ya da `E` tuşuna basın. Kapalı tespitlere dokunulmaz. İsterseniz her tespit için düzeltme yöntemini de değiştirebilirsiniz.
5. **Kaçan bir takılmayı elle düzeltin.** Uygulamanın bulamadığı bir takılma gözünüze çarptıysa:
   - Tespitler listesinin üstündeki **+ Elle ara kare** düğmesine basın, grafikte o noktaya çift tıklayın ya da önizleme şeridinde bir kareye sağ tıklayıp **A karesi yap / B karesi yap** deyin.
   - Açılan pencerede A ve B karelerini seçin (ikisinin görüntüsü yan yana gösterilir) ve kaç yeni kare üretileceğini belirleyin. Ardışık kareler seçilirse, uygulama o geçişte ölçülen hareketten bir sayı önerir (ör. hareket normalin 2 katıysa 1 kare).
   - A ile B ardışıksa aralarına yeni kare eklenir. Arada kare varsa (ör. bozuk bir kare), aradakiler çıkarılır ve yerlerine A ile B'den üretilen kareler gelir; sayı aynı kalırsa süre değişmez.
   - **Ekle ve önizle** ile düzeltme listeye pembe "Elle ara kare" kartı olarak eklenir ve önce/sonra önizlemesi açılır. Karttan **Düzenle** ya da **Kaldır** diyebilir, eylemi **Yumuşat** yaparak süreyi koruyabilirsiniz.
   - A ile B arası en fazla 10 kare, üretilecek kare sayısı en fazla 10 olabilir; sahne kesmesinin iki yanı seçilemez. Seçilen aralıkla çakışan otomatik tespit kapatılır.
6. **Kaydedin.**
   - Çıktı formatını seçin. Varsayılan **Kayıpsız — kaynakla aynı codec**'tir (bkz. *Kayıpsız dışa aktarma*). İsterseniz ProRes 422 HQ, ProRes 422, H.264 ya da HEVC ile yeniden kodlayabilirsiniz.
   - **Bu videoyu kaydet…** incelediğiniz videoyu seçtiğiniz yere kaydeder. **Tümünü dışa aktar** kuyruktaki bütün videoları sırayla kaydeder.
   - **Süreyi koru** (alt çubuktaki kutu, varsayılan açık): çıktı kaynakla aynı sayıda kare olur; süre, zaman kodu (timecode) ve ses birebir aynı kalır, dudak senkronu bozulmaz (bkz. *Süreyi koru*).
   - **Ses senkronu** (yalnızca *Süreyi koru* kapalıyken): kare atılan ya da eklenen yerlerde ses de pitch'i değişmeden aynı miktarda kısaltılır ya da uzatılır (bkz. *Ses senkronu*). Kapalıyken ses orijinalden olduğu gibi aktarılır.
   - İşlem bitince yapılan her düzeltme listelenir.
   - **Rapor** (alt çubuktaki kutu, varsayılan kapalı): açıksa kayıt bittikten sonra rapor dosyaları yazılır. Tek videoda videonun yanına `ad.framefix.txt` ve `ad.framefix.json`; toplu dışa aktarmada bütün videolar için **tek bir rapor**: `FrameFix_toplu_rapor_<tarih>.txt` ve `.json` (kayıt klasörüne; klasör seçilmediyse videoların klasörüne). Kapalıyken hiçbir rapor dosyası yazılmaz.

Kısayollar:

| Tuş | İşlev |
|---|---|
| Boşluk | Oynat / durdur |
| ← → | Kare kare ilerle |
| ↑ ↓ | Önceki / sonraki tespit |
| E | Seçili düzeltmeyi aç / kapat |

## Kaynaklar ve toplu dışa aktarma

Alttaki **Kaynaklar** şeridi kuyruktaki videoları küçük görüntüleriyle gösterir. Her kartta videonun durumu yazar: *Sırada*, *Analiz %…*, *N düzeltme*, *Kuyrukta*, *Kaydediliyor %…*, *✔ Kaydedildi*.

- **Otomatik mod (OTO):** Videoyu incelemeniz gerekmez. Üstteki **Hassasiyet** ile bulunan tespitler varsayılan düzeltmeleriyle uygulanır. Hassasiyeti değiştirdiğinizde otomatik moddaki bütün videolar anında güncellenir.
- **Elle mod (ELLE):** Bir videoda bir tespiti kapattığınız, eylemini değiştirdiğiniz ya da elle ara kare eklediğiniz anda o video elle moda geçer. Değişiklikleriniz korunur; hassasiyet değişikliği o videoya dokunmaz (açıkken değiştirmediğiniz sürece). Kartın sağ tık menüsündeki **Otomatik moda döndür** ile geri alınır.
- Kartın sağ üstündeki kutu videonun **toplu dışa aktarmaya** dahil olup olmadığını belirler.
- **Tümünü dışa aktar (N)** dahil edilen, henüz kaydedilmemiş (ya da kaydedildikten sonra değiştirilmiş) videoları sırayla kaydeder. Analizi süren videolar analiz bitince sıraya girer. Bu sırada başka bir videoyu incelemeye devam edebilirsiniz.
- **Kayıt yeri:** varsayılan olarak her video kendi klasörüne `ad_framefix.uzantı` adıyla kaydedilir; isterseniz tek bir klasör seçebilirsiniz. Var olan dosyaların üzerine yazılmaz (`_2`, `_3` eklenir).
- Sağ tık menüsü: İncele, Bu videoyu dışa aktar, Dışa aktarmayı iptal et, Otomatik moda döndür, Kaydedilen dosyayı Finder'da göster, Kaynaklardan kaldır.
- Şeridin başlığına tıklayarak şeridi daraltabilir, önizlemeye yer açabilirsiniz.
- Toplu dışa aktarma bitince her videonun sonucunu gösteren bir özet açılır. **Rapor** açıksa tüm videolar için tek bir rapor yazılır; özet penceresinden açılabilir.

## Kayıpsız dışa aktarma

ProRes dahil her yeniden kodlama, renkleri ve ayrıntıyı az da olsa değiştirir. **Kayıpsız** modda kaynak videonun sıkıştırılmış akışı olduğu gibi kullanılır. Dokunulmayan kareler bayt bayt kopyalanır ve çözüldüklerinde kaynakla **bit-bit aynıdır**. Yalnızca eklenen ya da değişen kareler yenidir. Dosya boyutu, eklenen kareler kadar artar.

Nasıl yapılır:

- **Eksik kare (kare atlama):** Üretilen ara kare, akışa tek başına çözülebilen ve hiçbir karenin başvurmadığı yeni bir kare olarak eklenir. Gösterim sırası kodlayıcının kare sayacıyla (POC) belirlenir. Komşu kareler ve onlara dayanan kareler hiç değişmez.
- **Fazla kare (çift kare / kare değişimi):** Başka karelerin dayanmadığı kare akıştan çıkarılır. HEVC'de başka karelerin dayandığı kare akışta kalır ama "gösterme" olarak işaretlenir.
- **Bunların mümkün olmadığı yerler:** Örneğin H.264'te başka karelerin dayandığı bir karenin çıkarılması gerekiyorsa, o bölüm aynı codec, profil, piksel biçimi ve renk etiketleriyle, görsel olarak ayırt edilemez kalitede yeniden kodlanır. Yeniden kodlama o GOP'un başından değil, ilk etkilenen kareden önceki uygun noktadan başlar; öncesi kaynaktan aynen kopyalanır.
- **Zaman kodu:** Kaynaktaki zaman kodu izi (tmcd) korunur; yeniden kodlanan çıktılarda (ProRes, H.264, HEVC) da aynı başlangıç zaman kodu yazılır.
- **Doğrulama:** Her kayıttan sonra çıktı ffmpeg ile çözülür ve kare kare karşılaştırılır. Kaynaktan gelen her kare kaynaktakiyle, eklenen her kare kodlayıcının ürettiğiyle aynı olmalıdır. Tutmazsa dosya silinir ve video yeniden kodlanarak kaydedilir; durum sonuçta yazar.
- Alt çubukta, incelenen video için kaç karenin aynen geleceği ve kaçının ekleneceği önceden gösterilir.

Destek: MP4/MOV içinde **H.264**, **HEVC (8/10 bit)** ve **ProRes**. MKV/WebM, VP9/AV1, döndürme bilgisi taşıyan telefon videoları, değişken kare hızlı videolar ve geçmeli (interlaced) videolar desteklenmez. Bunlar seçilen yedek codec ile yeniden kodlanır ve sonuçta belirtilir.

Seedance kliplerinde ölçülen sonuçlar:

| Klip | Kaynaktan aynen | Eklenen | Çıkarılan | Yeniden kodlanan | Boyut |
|---|---|---|---|---|---|
| Metro, 4K H.264 | 124 / 124 | 6 | 0 | 0 | 23,0 → 24,6 MB (+%6,9) |
| Viyadükte tren, HEVC 10 bit | 186 / 193 | 8 | 7 | 0 | 3,6 → 3,9 MB (+%7) |
| Test klibi, ProRes 422 HQ | 166 / 168 | 4 | 0 | 0 | 73,7 → 74,5 MB (+%1,1) |

Eklenen kareler, kaynağın anahtar karelerine yakın boyut ve kalitede kodlanır (üretilen ara kareye göre ~50 dB). Teknik ayrıntılar `src/lossless/` içindedir.

Ses: *Süreyi koru* açıkken, ses senkronu kapalıyken ya da videoda süreyi değiştiren düzeltme yoksa ses bayt bayt kopyalanır. Ses ayarlandığında PCM ses (MOV) yine kayıpsız PCM olarak yazılır. AAC gibi sıkıştırılmış ses aynı formatta yüksek bit hızıyla (stereo 320 kbps) yeniden kodlanır.

## Süreyi koru

Varsayılan moddur. Çıktı **kaynakla aynı sayıda kare** içerir: video süresi, zaman kodu ve ses değişmez, ses bayt bayt kopyalanır. Her düzeltme şöyle yapılır:

| Durum | Ne yapılır | Süre |
|---|---|---|
| **Kare değişimi** (kopya kare + hemen ardından iki katlık sıçrama) | Kopya kare, komşularından üretilen ara kareyle değiştirilir | aynı |
| **Çift kare + birkaç kare sonra atlama** (en fazla 8 kare arayla) | Kopya atılır, aradaki kareler bir kare öne kayar, atlamaya tek ara kare eklenir. İkisi birbirini dengeler | aynı |
| **Dengelenemeyen çift kare ya da atlama** | Hata çevresindeki ~10 kareye yayılır: hareket o kısa bölgede ~%11 yavaşlar ya da hızlanır (2 karelik hatada pencere uzar, hız değişimi %12'yi geçmez) | aynı |
| **Elle ara kare** (süreyi değiştiren) | Aynı kurallarla dengelenir ya da yayılır | aynı |

Görüntü kaynağa göre en fazla bir kare kayar ve bu yalnızca dengelenen iki düzeltmenin arasındaki birkaç karede olur; yayılan bölgelerde kayma yarım karenin altındadır. Bu yüzden ses hiç değiştirilmeden dudak senkronu korunur.

Tespit kartlarındaki eylem bu modda **Otomatik (süre korunur)** olarak görünür; kartın altındaki satır o noktada tam olarak ne yapılacağını yazar. **Her zaman yay (yumuşat)** seçilirse o hata dengelenmeden yayılır. Kutu kapatılırsa eski davranışa dönülür: kare atılır/eklenir, süre değişir ve isterseniz *Ses senkronu* sesi buna göre ayarlar.

**Düzenli eksik kare deseni (kadans):** Bazı Seedance kliplerinde her 4 karede bir kare eksiktir; yerinde bir önceki kare tekrar edilir ve hemen ardından hareket iki kat sıçrar. Bu klipler eski sürümde "çift kare" sayılıp atılıyordu: 10 saniyelik bir klip ~1,4 sn kısalıyor, ses 34 noktada kayıyordu. Artık güçlü tespitlerden 2–8 karelik kısa periyotlu bir desen bulunursa desenin her yuvası incelenir (hareketin çok az olduğu yerler dahil). Tekrarların çoğunun ardından sıçrama varsa hepsi **kare değişimi** olarak düzeltilir: kopya ara kareyle değiştirilir, süre ve zamanlama kaynakla aynı kalır. Sıçrama yoksa (gerçek kare tekrarı, ör. 18→24 fps) *Süreyi koru* tekrarları tek bir pencerede eşit adımlara yayar.

Örnek (konuşan yüz, 24 fps, 241 kare, H.264):

| | Kaynak | 1.4 (kare atarak) | 1.5, Süreyi koru |
|---|---|---|---|
| Kare sayısı / süre | 241 / 10,04 sn | 207 / 8,63 sn (34 kopya atıldı) | **241 / 10,04 sn** |
| Ses | — | 1,4 sn kısaltılmak zorunda | **bayt bayt aynı** |
| Hareketli bölümde duran adım / iki kat sıçrama | 55 / 49 | 20 / 35 | **0 / 5** (kalan 5'i kaynaktaki doğal hızlanmalar) |
| Görüntünün kaynağa göre zamanı | — | sona doğru 1,4 sn önde | 225 karede aynı; 16 karede (son 1,5 sn'de 8 nokta) en fazla 1 kare |
| Kayıpsız çıktı | — | — | 153 kare bit-bit aynı, 50 ara kare akışa eklendi, son 38 kare (ara kareleri dahil) yeniden kodlandı; 17,6 → 16,2 MB |

Ara kareler yüz ve ağız bölgesinde (açılan ağız, dişler) yakından kontrol edildi; hayalet ya da kırık parça yok.

## Ses senkronu

*Süreyi koru* kapalıyken kullanılır. Çift kare atıldığında görüntü bir kare (24 fps'de ~42 ms) kısalır, eksik kare eklendiğinde bir kare uzar. Ses aynı kalırsa o noktadan sonra görüntü sesin önüne ya da arkasına düşer ve birkaç düzeltme üst üste binince dudak senkronu gözle görülür biçimde kayar.

**Ses senkronu** açıkken (varsayılan) ses, görüntüdeki her değişikliğe göre ayarlanır:

- Kare atılan/eklenen her noktanın çevresinde yaklaşık **0,8 saniyelik** bir pencerede ses, pitch'i (ses tonu) değişmeden **en fazla %6** hızlandırılır ya da yavaşlatılır. Böylece fark tek bir yerde kesilip atılmaz; kulağa duyulmayacak kadar yavaş yayılır ve "tık" ya da atlama olmaz. Birden çok kare aynı yerde değişiyorsa pencere gerektiği kadar uzar.
- Yöntem WSOLA'dır: ses 30 ms'lik parçalara bölünür, her parça dalga biçimi en iyi tutacak şekilde ±12 ms içinde kaydırılarak yeniden birleştirilir. Pencerelerin dışındaki ses değiştirilmeden, yalnızca yeni yerine kaydırılarak aktarılır.
- Kare değişimi ve **Yumuşat** gibi süreyi değiştirmeyen düzeltmelerde sese dokunulmaz.
- Sonuçta kaç noktada ayarlandığı ve sesin toplam ne kadar kısalıp uzadığı yazar.

Ölçülen sonuçlar (tık sesli test klipleri, 24 fps; hata = sesin görüntüye göre kayması):

| Klip | Ses olduğu gibi | Ses senkronu açık |
|---|---|---|
| Kamera pan'ı, 3 düzeltme (+2 kare) | en fazla 83 ms | pencerelerin dışında 0 ms, içinde en fazla 37 ms |
| Viyadükte tren, HEVC, 9 düzeltme (+1 kare) | en fazla 42 ms | ortalama 7 ms, en fazla 34 ms |

Pencerelerin içinde kalan kayma bir kareden azdır ve yalnızca o kısa sürede vardır; dudak senkronu kaymasının fark edilme eşiği ses öndeyken ~45 ms, gerideyken ~125 ms'dir (ITU-R BT.1359). Kayıpsız, ProRes ve H.264/HEVC çıktılarında sonuç aynıdır.

## Tespit edilen sorunlar ve düzeltmeler

| Sorun | Ne demek | Varsayılan düzeltme | Diğer seçenek |
|---|---|---|---|
| **Çift kare** | Aynı kare art arda iki kez gelmiş, hareket bir an duruyor | Fazla kare atılır (süre 1 kare kısalır) | **Yumuşat**: süre korunur |
| **Kare atlama** | Bir kare ilerlemesi gereken yerde iki (veya üç) karelik hareket var | Eksik kare yapay olarak üretilip eklenir (süre 1 kare uzar) | **Yumuşat**: süre korunur |
| **Kare değişimi** | Doğru kare yerine önceki kare tekrarlanmış, ardından sıçrama var | Kopya kare, ara kareyle değiştirilir (süre değişmez) | — |
| **Elle ara kare** | Sizin seçtiğiniz iki kare (A, B) | A ile B arasına seçtiğiniz sayıda kare üretilir; aradaki kareler varsa onların yerine geçer | **Yumuşat**: süre korunur |

Tablodaki "varsayılan düzeltme" *Süreyi koru* kapalıyken geçerlidir; açıkken (varsayılan) çift kare ve atlamalar birbirini dengeler ya da kısa bir bölgeye yayılır (bkz. *Süreyi koru*).

**Yumuşat** seçeneği, hatayı çevresindeki yaklaşık 10 kareye eşit dağıtır. Bu bölgedeki kareler yeniden üretilir ve toplam süre değişmez.

Üst bilgi satırı, çıktının kare sayısını ve süre değişimini gösterir (*Süreyi koru* açıkken "Süre korunuyor").

**Hassasiyet:**

- **Normal** çoğu video için uygundur.
- **Yüksek** daha zayıf adayları da gösterir. Bu adaylar kapalı gelir; isterseniz açarsınız.
- **Düşük** yalnızca çok belirgin sorunları gösterir.

Hassasiyeti değiştirmek videoyu yeniden okumaz, sonuç anında güncellenir.

## Ara kare üretimi

Varsayılan yöntem **hibrittir**: hareketin net olduğu yerde klasik optik akış, örtülme ve hızlı bulanık ön planda uygulamaya gömülü yapay zekâ modeli (RIFE 4.26) kullanılır. Ek kurulum gerekmez.

- **Optik akış (temel katman):**
  - İki kare arasında çift yönlü optik akış hesaplanır. Desensiz bölgeler (düz duvar, gökyüzü, koyu kumaş) arama yapmaz; hareketlerini desenli komşulardan alır. Sonra alan varyasyonel olarak pürüzsüzleştirilir ve ışık titremesine dayanıklı hale getirilir.
  - **Yörünge denetimi:** Her bölge için birkaç aday hareket karşılaştırılır (doğrudan akış, komşu karelerin hızından gelen ve yerel olarak inceltilen tahminler, ters yönden çevrilen akış, sahnedeki baskın hareketler). Seçim yalnızca iki kareye değil, hareketin bir önceki ve bir sonraki karede de tutup tutmadığına göre yapılır. Tren pencereleri, korkuluk, puantiye, tuğla gibi **tekrarlı desenlerde** yanlış periyoda kayan eşleşme iki karede kusursuz görünür ama komşu karelerde tutmaz; bu sayede ayıklanır ve pencereler çift görünmez.
  - Bir yönde doğru bulunan hareket, ters çevrilip diğer yöne aday olarak verilir; iki yön birbirini düzeltir.
  - Kareler ara zamana taşınır, önde olan yüzey kazanır. Açığa çıkan boşluklar arka planla doldurulur.
- **Güven haritası ve RIFE:** İki kareden taşınan görüntülerin birbirini tutmadığı yerler (örtülme), hareket sınırları ve taşınan akışın pürüzlü olduğu yerler, gömülü RIFE ağının sonucuyla doldurulur. Ağ yalnızca hareket alanını ve karışım maskesini üretir; görüntü orijinal YUV düzlemlerinden tam çözünürlük ve bit derinliğiyle oluşturulur. Kadrajdan çıkan içerikte ağın sınır hatalarına karşı koruma vardır. Geçişler yumuşak ağırlıklarla yapılır; dikiş oluşmaz.
  - Örnek: hızla geçen bulanık bir elin arkasındaki çanta tokası ya da yüzün arkasındaki ışık çubuğu artık hayalet/uzama yapmaz.
  - Önizlemede her ara karenin ne kadarında RIFE kullanıldığı yazar.
- **Dokunulmayan kareler** bit-bit aynı kalır. Yalnızca kodlama aşamasının kaybı vardır.
- Alt çubuktaki **Ara kare** menüsü:
  - **Hibrit: optik akış + RIFE 4.26** (önerilen, varsayılan)
  - **Yalnızca optik akış**: daha hızlı; zor örtülmelerde yumuşak geçişe düşer.
  - **Harici rife-ncnn-vulkan**: kendi kurulumunuzu denemek için (Ayarlar'dan seçilir). Gerekli değildir.

RIFE ağı uygulamada saf Rust ile çalışır (Mac'te varsa Accelerate hızlandırması kullanılır); model dosyası `Resources/models/rife426.ffm`, lisansı `Resources/RIFE-LISANS.txt` (MIT, [hzwer/Practical-RIFE](https://github.com/hzwer/Practical-RIFE)).

## Komut satırı

Uygulama paketinde bir de komut satırı aracı vardır. Toplu iş için kullanılabilir:

```bash
CLI=/Applications/FrameFix.app/Contents/MacOS/framefix-cli

$CLI login                                   # şirket hesabıyla giriş (uygulamada yaptıysanız gerekmez)
$CLI update                                  # yeni sürüm var mı (--install: indirip kurar)
$CLI analyze video.mp4                       # tespitleri listele
$CLI analyze video.mp4 --json rapor.json     # raporu JSON olarak yaz
$CLI fix video.mp4                           # düzelt → video_framefix.mov (ProRes 422 HQ)
$CLI fix video.mp4 --lossless                # kayıpsız: kaynakla aynı codec → video_framefix.mp4
$CLI fix video.mp4 --report                  # videonun yanına rapor da yaz (.framefix.txt + .json)
$CLI fix video.mp4 --duration free           # süreyi koruma: kare at/ekle (varsayılan: keep)
$CLI fix video.mp4 --duration free --audio-asis  # süre serbest, ses olduğu gibi
$CLI fix video.mp4 -o cikti.mp4 --codec h264 # H.264 çıktı
$CLI fix video.mp4 --disable 2,5             # 2 ve 5 numaralı tespitleri uygulama
$CLI fix video.mp4 --action 3=smooth         # 3 numarada süreyi koruyarak yumuşat
$CLI fix video.mp4 --interp flow                 # yalnızca optik akış (RIFE'siz)
$CLI fix video.mp4 --manual 412-413              # elle: kare 412 ile 413 arasına ara kare
$CLI fix video.mp4 --manual 200-204:3            # elle: 201–203'ü çıkar, yerine 3 yeni kare üret
$CLI preview video.mp4 --event 1 --out kareler/   # önce/sonra karelerini PNG olarak yaz
```

Bir klasördeki bütün videolar için (arayüzdeki *Tümünü dışa aktar*'ın komut satırı karşılığı):

```bash
for f in ~/Videolar/*.mp4; do $CLI fix "$f" --lossless; done   # süre varsayılan olarak korunur
```

## Nasıl çalışır (kısaca)

1. Her kare yaklaşık 384 piksele küçültülür. Ardışık her kare çifti için yoğun optik akış (DIS yöntemi) hesaplanır.
2. Her geçişin hareket alanı, komşu geçişlerin (±3) medyan hareket alanına izdüşürülür. Bu işlem sağlam (aykırı değerlere dayanıklı) bir şekilde yapılır ve **adım oranı** elde edilir. Vektör alanı karşılaştırıldığı için pan, dolly/zoom ve dönüşte de çalışır.
3. Bir karenin birebir kopya olup olmadığı ayrıca piksel farkının gürültü tabanıyla kıyaslanmasıyla anlaşılır. Bu sayede kamera sabitken yalnızca nesne hareket etse de çift kare yakalanır.
4. Sahne kesmeleri ayrıca tespit edilip dışlanır. Elde çekim gibi düzensiz hareketlerde eşikler yerel düzensizliğe göre yükseltilir. Her tespite bir güven yüzdesi verilir; düşük güvenliler kapalı gelir.
   - Oran, birkaç aday (en küçük kareler, hücre oranlarının ağırlıklı medyanı, 0/1/2/3) arasından en çok hücrenin desteklediği seçilerek bulunur. Komşu karelerde kendi içinde tutarsız hücreler (çerçeveden çıkan nesne, tekrarlı desen) oylamada sayılmaz. Böylece tren gibi hızlı ve desenli nesnelerde atlama gözden kaçmaz.
   - **Düzenli hata deseni:** Yapay zekâ videolarında hatalar çoğu zaman üretim parçalarının sınırında sabit aralıkla tekrar eder (ör. her 24 karede bir). Güçlü tespitlerden bir periyot bulunursa desenin beklediği noktalardaki zayıf adaylar daha esnek eşiklerle yeniden değerlendirilir. Kanıt yoksa hiçbir şey uydurulmaz. Bulunan desen üst satırda ve tespit açıklamasında yazar.
5. Düzeltme, "içerik zaman çizgisi" modeliyle planlanır:
   - Her kareye bir içerik konumu verilir: kopya kare 0 adım, atlama 2 adım sayılır.
   - Çıktı bu çizgiden eşit aralıklarla örneklenir.
   - Kare atma, ekleme, değiştirme ve yumuşatma tek tutarlı mantıkla yapılır. Yakın tespitler birbirini bozmaz.

Testler:

- **Tespit:** Sentetik test videolarına eklenen 13 hatanın tamamı doğru yerde ve doğru türde bulundu. Bu videolar şunları içeriyor: pan + paralaks, zoom, sahne kesmesi, sabit kamera, gökyüzü, elde çekim titremesi + gren + titreşen parlaklık, puantiyeli kumaş + hızlı el + cam yansıması. Hatasız üç videoda yanlış alarm çıkmadı.
- **Gerçek kayıt:** Gerçek bir örnek videoda (Big Buck Bunny) 24→25 fps dönüşümünden kalan gerçek çift kareler %95-98 güvenle bulundu.
- **Ara kare:** Gerçek sokak çekimi ve animasyondan karelerin çıkarılıp yeniden üretilmesiyle ölçüldü; ayrıntılar aşağıda.

Testler `tools/` klasöründedir: `gen_tests.py`, `gen_dots.py`, `run_tests.sh`.

Ara kare kalitesi, gerçek videolardan bir kare çıkarılıp yeniden üretilerek ölçüldü (ortalama PSNR, yüksek daha iyi):

| Test | İlk sürüm | 1.0 | 1.1 | 1.2 (hibrit) |
|---|---|---|---|---|
| Sokak çekimi (bikes, 57 kare) | 34,7 dB | 35,4 dB | 36,2 dB | 37,6 dB |
| Animasyon (Big Buck Bunny, 43 kare) | 40,8 dB | 40,7 dB | 40,6 dB | 41,3 dB |
| Puantiyeli kumaş + hızlı el | 32,0 dB | 34,3 dB | 37,2 dB | 38,2 dB |
| Paralakslı pan | 27,8 dB | 30,0 dB | 31,9 dB | 33,0 dB |
| Seedance: viyadükte tren (17 kare) | — | 35,2 dB | 36,6 dB | 37,2 dB |
| Seedance: metro, 4K (20 kare) | — | 33,0 dB | 34,1 dB | 34,0 dB |

Metro klibinin ortalaması 1.1 ile aynı kalsa da (34 dB), ortalama küçük bölgeleri yansıtmaz: kullanıcı ekran görüntülerindeki morf izleri (hızlı elin arkasındaki çanta tokası, yüzün arkasındaki ışık çubuğu) 1.2'de görünmüyor. Gömülü model, tekrarlı desende (metro camındaki ızgara) yanlış periyoda kaydığında bunu komşu karelerle yakalayan bir koruma da içerir.

İlk sürümün zor karelerde ürettiği kırık parçalar 1.0'dan beri hiçbir test karesinde görülmüyor. 1.1'de tekrarlı desenlerdeki (tren pencereleri, korkuluk, puantiye) çift görüntü, 1.2'de hızlı bulanık ön planın arkasındaki hayalet/uzama izleri giderildi.

**Seedance klipleriyle doğrulama (1.1):**

- *Metro (25 fps, 4K):* ~20 karede bir tekrarlayan 6 kare atlama bulundu. 1.0 altıncısını (kamera neredeyse dururken, kare 112) kaçırıyordu; düzenli desen sayesinde artık yakalanıyor.
- *Tren (24 fps):* 24 karede bir tekrarlayan 13 sorun bulundu. 1.0, kare 120'deki atlamayı tren pencerelerinin tekrarlı deseni yüzünden kaçırıyordu.
- Düzeltilmiş çıktılar yeniden analiz edildiğinde iki klipte de takılma kalmadı. Metro'nun ilk 4 karesindeki yavaş başlangıç düşük güvenli aday olarak kapalı gösterilir.

## Sınırlamalar

- Kayıpsız modda dokunulmayan kareler kaynakla bit-bit aynıdır. Yeniden kodlama seçilirse (ya da kayıpsız mod o dosyada kullanılamazsa) video yeniden kodlanır; ProRes 422 HQ kurgu için neredeyse kayıpsızdır.
- Kayıpsız modda gizlenen kareler (HEVC) dosyada kalır ama gösterilmez. Bu yüzden kapsayıcıdaki örnek sayısı gösterilen kare sayısından biraz fazla olabilir. Düzenleme listesini (edit list) yok sayan eski oynatıcılar videonun sonunda son kareyi birkaç kare süresi kadar fazla gösterebilir. Doğrulama ffmpeg ile yapılır; QuickTime ve kurgu programları standart HEVC/H.264 kurallarını izlediği için aynı sonucu verir.
- *Süreyi koru* açıkken dengelenemeyen hatalar ~10 karelik bir bölgeye yayılır; o bölgedeki kareler ara kare olarak üretilir. Çok hızlı, karmaşık harekette bu kareleri önizlemeden kontrol edin. Sahne kesmesine çok yakın bir hata için yer yoksa süre birkaç kare değişebilir; üst satır ve sonuç bunu yazar.
- Kayıpsız modda H.264 kaynaklarda, başka karelerin dayandığı bir kare değişmek zorundaysa (ör. çift kare + atlama dengelemesi) GOP'un o noktadan sonrası yeniden kodlanır; öncesi bit-bit aynı kalır.
- *Süreyi koru* kapalıyken kare atma/ekleme süreyi bir kare (24 fps'de ~42 ms) değiştirir. **Ses senkronu** açıkken ses de aynı miktarda ayarlanır; kayma yalnızca düzeltmenin çevresindeki ~0,8 saniyede ve bir kareden az kalır. Ses senkronu sesi kısa pencerelerde %6'ya kadar hızlandırıp yavaşlatır; konuşmada duyulmaz.
- Çok hızlı, bulanık hareketlerde (kameranın önünden hızla geçen bacak, kol, araba) ara kare o bölgede gerçek kareden biraz daha yumuşak olabilir. Önizlemeden kontrol edin; gerekirse **Yumuşat** seçin ya da o tespiti kapatın.
- Ara kare üretimi, komşu karelerin incelenmesi ve gömülü yapay zekâ modeli nedeniyle 1.0'a göre birkaç kat uzun sürer (yalnızca düzeltilen noktalarda; dokunulmayan kareler hızlıca kopyalanır). Daha hızlı sonuç için **Ara kare → Yalnızca optik akış** seçilebilir.
- Finder'da "Birlikte Aç" ile video açma desteklenmiyor; sürükle-bırak ya da Video Ekle kullanın.

## Sorun giderme

- **Düzeltilen karelerde titreme / koyulaşma (1.5.1 ve öncesi, renk etiketli videolar):** ffmpeg 7.1, renk bilgisi verilmeyen ham kareleri çıktıdaki renk etiketine (ör. BT.709) göre dönüştürüyordu; eklenen ve yeniden kodlanan kareler ~2 seviye koyu çıkıyor, kopyalanan karelerle yan yana titreme görünüyordu. 1.5.2'den itibaren ham karelere kaynağın renk bilgisi verilir.
- **"Video beklenenden kısa: … kare okundu, … gerekiyordu" (1.5.0 ve öncesi):** Bazı MOV dosyalarında görünür alanı birkaç satır küçük gösteren "temiz alan" (clap) etiketi bulunur. ffmpeg 7.1 bu etikete göre kareleri kırptığı için kareler beklenen boyutta gelmiyordu. 1.5.1'den itibaren kareler videonun gerçek boyutunda okunur; boyut yine de tutmazsa kayıt bozuk çıktı üretmek yerine açık bir hata mesajıyla durur.
- **"FrameFix hasarlı" / "açılamadı" uyarısı (DMG ile kurulumda):** Terminal'de `xattr -cr /Applications/FrameFix.app` çalıştırın.
- **"ffmpeg bulundu ama çalıştırılamadı":** Aynı `xattr -cr` satırı çözer.
- **"ffmpeg bulunamadı" (kaynaktan derlemede):** `brew install ffmpeg` çalıştırın. ffmpeg başka bir yerdeyse **Ayarlar → ffmpeg klasörü seç** ile gösterin.
- **Uygulama açılmıyor / çöküyor:** Hata kaydı `~/.framefix-crash.log` dosyasındadır. Terminalden `/Applications/FrameFix.app/Contents/MacOS/framefix` ile açarsanız mesajları görürsünüz.
- **Derleme hatası:** `rustup update stable` çalıştırıp betiği tekrar deneyin.

## Proje yapısı

```
src/
  analyze.rs     analiz ve sınıflandırma (adım oranı, güven, olaylar)
  plan.rs        içerik zaman çizgisi ve çıktı planı
  interp.rs      ara kare üretimi (yerleşik optik akış + RIFE)
  render.rs      dışa aktarma ve önizleme
  lossless/      kayıpsız dışa aktarma: MP4/MOV okuma-yazma, H.264/HEVC
                 parametre setleri ve dilim başlıkları, kare ekleme, doğrulama
  report.rs      açıklamalar ve rapor dosyaları
  auth.rs        şirket Google hesabıyla giriş (OAuth + PKCE, alan adı denetimi, Anahtar Zinciri)
  update.rs      uygulama içi güncelleme (GitHub Releases, SHA-256, paketi değiştirip yeniden açma)
  flow/          DIS optik akış, görüntü yardımcıları
  video/         ffmpeg ile okuma/yazma, kare tipi, atlamalı okuma
  gui/           arayüz (egui): giriş ekranı, güncelleme penceresi, kaynaklar şeridi, zaman çizgisi, önizleme, ayarlar
  bin/framefix-cli.rs   komut satırı aracı
scripts/build_mac_app.sh  Mac'te kaynaktan derleyip .app paketleme
tools/macos-dmg/ Linux'ta çapraz derleyip DMG ve sürüm dosyalarını üretme
tools/release.sh sürüm dosyalarını framefix-releases'e yükleme (gh ile)
tools/           sentetik test videosu üretici ve test betiği
```
