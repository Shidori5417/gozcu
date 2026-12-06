# Gözcü — Mimari Belgesi

## 1. Amaç ve Tasarım İlkesi

Gözcü, beş ayrı tek amaçlı izleme aracının (`DomainSniper`, `VanityGozcu`, `canli-bekci`, `mcstat`, `nobetci`) ortak çekirdeğini tek bir modüler çatı altında birleştirir:

> **Her kaynak `Kaynak` trait'ini uygular → `Durum` üretir → önceki `Durum` ile karşılaştırılır → değişim varsa `Olay` üretilip SQLite geçmişine yazılır ve `BildirimKanali` uygulamalarına şablonlu gönderilir.**

## 2. Veri Akış Diyagramı

```text
                    ┌─────────────────────────────┐
                    │       gozcu.toml + ENV       │
                    │  (yapilandirma + sırlar)     │
                    └──────────────┬──────────────┘
                                   │
                                   ▼
┌─────────────┐           ┌─────────────────┐           ┌────────────────────┐
│  SQLite WAL │◄─────────►│   Zamanlayıcı   │◄─────────►│   Semaphore (N)    │
│ kaynak_durum│           │  (aralık+jitter │           └─────────┬──────────┘
│ durum_gecmis│           │   + backoff)    │                     │
└──────▲──────┘           └────────┬────────┘                     ▼
       │                           │                    ┌────────────────────┐
       │ geçiş varsa               │                    │   Kaynak trait'i   │
       │                           │                    │  • domain (RDAP)   │
       └───────────────────────────┼────────────────────┤  • minecraft (SLP) │
                                   │                    │  • http            │
                                   ▼                    │  • discord_vanity  │
                        ┌─────────────────────┐         │  • tiktok (TODO)   │
                        │  BildirimDagitici   │         │  • ssh (TODO)      │
                        │ (Sablon + Retry429) │         └────────────────────┘
                        └──┬───────┬───────┬──┘
                           │       │       │
                           ▼       ▼       ▼
                       Discord  Telegram  ntfy
```

## 3. Çekirdek Soyutlamalar (`src/cekirdek.rs`)

### `Kaynak` Trait'i

```rust
#[async_trait]
pub trait Kaynak: Send + Sync {
    fn ad(&self) -> &str;
    fn tur(&self) -> &str;
    async fn kontrol(&self) -> Result<Durum, KaynakHatasi>;
}
```

### `Durum` ve Karşılaştırma

`Durum` yapısı 5 alandan oluşur:
- `kod`: Makine dostu kısa durum kodu (ör. `aktif`, `bosta`, `cevrimici`, `durum_503`).
- `etiket`: İnsan tarafından okunabilir kısa açıklama.
- `sinif`: `Saglikli`, `Uyari`, `Kritik`, `Bilinmiyor`.
- `parmak_izi`: İsteğe bağlı yapısal karşılaştırma anahtarı (ör. HTTP içerik SHA-256 özeti veya Minecraft sürümü).
- `detaylar`: `BTreeMap<String, String>` — şablon yer tutucuları (`{detay.*}`) ve TUI görünümü içindir; `PartialEq` karşılaştırmasına katılmaz.

### Hata ve Backoff Semantiği (`src/zamanlayici.rs`)

- Geçici hata (`KaynakHatasi::Gecici`) geldiğinde önceki `Durum` korunur, `hata_sayaci` artırılır.
- Sonraki deneme zamanı üstel backoff ile hesaplanır:
  `min(backoff_taban_sn * 2^(hata_sayaci - 1), backoff_azami_sn)`
  Eğer sunucu `Retry-After` döndürdüyse ve bu süre hesaplanandan büyükse o süre esas alınır.
- `ardisik_hata_uyarisi > 0` ise eşiğe ulaşıldığında bir kez uyarı olayı üretilir; kaynak düzeldiğinde sayaç ve uyarı bayrağı sıfırlanır.
- `onay_sayisi > 1` yapılandırılmışsa (ör. domain boşta tespiti veya vanity URL için çift doğrulama), yeni durum art arda `onay_sayisi` kez görülmeden geçiş kesinleşmez.

## 4. Veritabanı Şeması (`src/depo.rs`)

SQLite `PRAGMA journal_mode=WAL` ve `foreign_keys=ON` ile açılır:

- `kaynak_durumlari`: Her kaynak için tek satır; son bilinen durum, `son_kontrol_at`, `sonraki_kontrol_at`, `hata_sayaci`, `son_hata`, `uyari_gonderildi`.
- `durum_gecmisi`: Tüm durum geçişlerinin zaman sıralı kaydı (`onceki_kod -> yeni_kod`, `ozet`, `detaylar_json`).
- **Saklama (Retention)**: `saklama_gun` günden eski satırlar ve `azami_kayit` sınırını aşan en eski satırlar `saklama_temizle` ile periyodik olarak temizlenir.

## 5. Ağ Soyutlaması ve Test Edilebilirlik (`src/ag.rs`)

- Tüm HTTP kaynakları (`domain`, `http`, `discord_vanity`) ve bildirim kanalları (`discord`, `telegram`, `ntfy`) `Arc<dyn HttpIstemci>` üzerinden çalışır.
- Minecraft SLP kaynağı `Arc<dyn SlpBaglayici>` üzerinden çalışır.
- Testlerde `wiremock::MockServer` ve yerel `127.0.0.1:0` `TcpListener` kullanılarak gerçek ağa çıkmadan uçtan uca doğrulama yapılır.
