# Gözcü

**Tek bir TOML yapılandırması ve tek bir Rust ikilisiyle domain, Minecraft sunucusu, HTTP ucu ve Discord vanity URL'lerini izleyen genel amaçlı durum değişimi ve bildirim daemon'u.**

## Neden var?

Aynı *"periyodik kontrol → durum değişince bildirim"* döngüsünü tekrarlayan beş ayrı proje yerine tüm kaynakları ortak bir zamanlayıcı, ortak SQLite geçmişi ve ortak bildirim boru hattında toplamak için yazıldı:

| Referans proje | Kapsadığı alan | Gözcü'deki karşılığı |
|---|---|---|
| `DomainSniper` (`domain-gozcu`) | Domain kayıt durumu (RDAP) | `tur = "domain"` |
| `VanityGozcu` | Discord vanity URL izleme | `tur = "discord_vanity"` |
| `mcstat` | Minecraft Server List Ping (SLP + SRV) | `tur = "minecraft"` |
| `canli-bekci` | TikTok canlı yayın tespiti | `tur = "tiktok"` *(iskelet + TODO)* |
| `nobetci` | Agentless SSH sunucu izleme | `tur = "ssh"` *(iskelet + TODO)* |
| — | Genel web / sağlık ucu izleme | `tur = "http"` |

## Desteklenen kaynaklar

- **`domain` (RDAP)**: IANA RDAP bootstrap (`data.iana.org/rdap/dns.json`, disk önbellekli) veya özel `rdap_sunucusu` üzerinden sorgular; `aktif`, `bitis_yakin`, `suresi_doldu`, `redemption`, `pending_delete`, `askida` ve `bosta` durumlarını tespit eder.
- **`minecraft` (SLP)**: Gerçek Java Edition Server List Ping ikili protokolü (VarInt, Handshake, Status JSON, Ping/Pong RTT) + opsiyonel `_minecraft._tcp` SRV çözümlemesi. `cevrimici` / `cevrimdisi` geçişlerini (ve istenirse oyuncu sayısı değişimini) izler.
- **`http`**: `GET` veya `HEAD` isteğiyle beklenen HTTP durum kodlarını, SHA-256 içerik değişimini (`icerik_izle = true`) ve isteğe bağlı regex eşleşmesini (`icerik_deseni`) takip eder.
- **`discord_vanity`**: `GET /api/v10/invites/{kod}` yanıtlarını sınıflandırır (`alinmis`, `bosta`, HTTP 429 hız sınırı).
- **`tiktok` ve `ssh`**: `Kaynak` trait'ini uygulayan hazır iskelet + ayrıntılı `TODO` adımları içerir.

## Bildirim kanalları ve şablonlama

Durum değiştiğinde (veya ardışık hata eşiği aşıldığında) aşağıdaki kanallara şablonlu bildirim gönderilir; HTTP 429 yanıtlarında `Retry-After` başlığına uyulur:

- **Discord Webhook** (durum sınıfına göre renkli embed + opsiyonel `mention`)
- **Telegram Bot API** (`sendMessage`, HTML kaçışlı)
- **ntfy** (`ntfy.sh` veya kendi sunucunuz; `Title`, `Priority`, `Tags` ve opsiyonel Bearer token)

Örnek şablon:
```toml
sablon = "[{tur}] {kaynak}: {onceki} -> {yeni}\n{ozet}\nZaman: {zaman}"
```
Desteklenen yer tutucular: `{kaynak}`, `{tur}`, `{onceki}`, `{yeni}`, `{onceki_kod}`, `{yeni_kod}`, `{sinif}`, `{ozet}`, `{zaman}`, `{detay.<anahtar>}`.

## Mimari diyagram

```text
  gozcu.toml + ENV ──▶ Zamanlayıcı (aralık + jitter + backoff + Semaphore)
                              │
                              ▼
                        Kaynak::kontrol()  ──▶  Durum (PartialEq)
                              │
              ┌───────────────┴───────────────┐
              │ değişim / hata eşiği           │ değişim yok
              ▼                               ▼
     SQLite (WAL + retention)        sonraki_kontrol_at güncelle
              │
              ▼
   BildirimDagitici (Şablon) ──▶ Discord | Telegram | ntfy
```

Daha fazla ayrıntı için [docs/MIMARI.md](docs/MIMARI.md) ve [AGENTS.md](AGENTS.md) dosyalarına bakın.

## Yapılandırma örneği

Tam açıklamalı şablon: [gozcu.example.toml](gozcu.example.toml).

```toml
[zamanlayici]
varsayilan_aralik_sn = 60
jitter_yuzde = 10
backoff_taban_sn = 15
backoff_azami_sn = 600
ardisik_hata_uyarisi = 3

[veritabani]
yol = "data/gozcu.db"
saklama_gun = 30
azami_kayit = 50000

[bildirim.discord]
etkin = true
webhook_env = "GOZCU_DISCORD_WEBHOOK"

[[kaynaklar]]
ad = "api-saglik"
tur = "http"
url = "https://example.com/health"
beklenen_durumlar = [200]
icerik_izle = true
aralik_sn = 30

[[kaynaklar]]
ad = "ornek-domain"
tur = "domain"
domain = "example.com"
aralik_sn = 3600
onay_sayisi = 2
```

## CLI kullanımı

```bash
cargo build --release

# Yapılandırmayı ve ortam değişkenindeki sırları doğrular
./target/release/gozcu -c gozcu.toml dogrula

# Tek bir kaynağı anlık kontrol eder
./target/release/gozcu -c gozcu.toml kontrol api-saglik

# Kayıtlı son durumları tablo (veya --json / --gecmis <ad>) olarak gösterir
./target/release/gozcu -c gozcu.toml durum
./target/release/gozcu -c gozcu.toml durum --gecmis api-saglik

# Arka plan daemon'unu başlatır (SIGTERM / SIGINT ile güvenli kapanış)
./target/release/gozcu -c gozcu.toml calistir

# Etkileşimli ratatui TUI ekranını açar
./target/release/gozcu -c gozcu.toml izle
```

## Kurulum (systemd ve Docker)

- **systemd**: Örnek birim dosyası [deploy/gozcu.service](deploy/gozcu.service) ve gizli değişken şablonu [deploy/gozcu.env.example](deploy/gozcu.env.example) içinde yer alır.
- **Docker**: Çok aşamalı [Dockerfile](Dockerfile) ile `/config/gozcu.toml` ve `/data` hacimleri üzerinden root olmayan `gozcu` kullanıcısıyla çalışır.

## Yeni kaynak nasıl yazılır?

1. `src/kaynaklar/` altında yeni bir modül oluşturun (ör. `ornek.rs`).
2. Dış ağ çağrısı yapıyorsanız test edilebilirlik için `HttpIstemci` veya kendi ağ trait'inizi constructor üzerinden alın.
3. [`Kaynak`](src/cekirdek.rs) trait'ini uygulayın:
   ```rust
   #[async_trait]
   impl Kaynak for YeniKaynak {
       fn ad(&self) -> &str { &self.ad }
       fn tur(&self) -> &str { "yeni_tur" }
       async fn kontrol(&self) -> Result<Durum, KaynakHatasi> {
           // Kontrol sonucu Durum::yeni(kod, etiket, sinif) döndürün.
           // Geçici ağ hatalarında KaynakHatasi::gecici(...) döndürün.
           todo!()
       }
   }
   ```
4. `src/yapilandirma.rs` içindeki `KaynakTuruYapilandirma` enum'una yeni varyantı ve doğrulama kuralını ekleyin.
5. `src/kaynaklar/mod.rs` içindeki `kaynak_olustur` eşlemesine yeni türü bağlayın.
6. `wiremock` veya yerel mock sunucu ile gerçek ağa çıkmayan test ekleyin.

## Test ve doğrulama

```bash
cargo build
cargo test
cargo clippy --all-targets -- -D warnings
```

## Lisans

[MIT](LICENSE)
