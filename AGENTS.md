# AGENTS.md — Gözcü Geliştirici ve Ajan Rehberi

Bu dosya, `gozcu` deposunda çalışacak AI kodlama ajanları ve geliştiriciler için mimari sınırları, sözleşmeleri ve test kurallarını özetler.

## Mimari Özeti

`gozcu`, "periyodik kontrol → durum değişimi tespiti → bildirim" kalıbını tek bir `tokio` tabanlı Rust (edition 2024) daemon'unda birleştirir:

- `src/cekirdek.rs`: `Kaynak` trait'i (`async fn kontrol(&self) -> Result<Durum, KaynakHatasi>`), karşılaştırılabilir `Durum`, `DurumSinifi`, `Olay`.
- `src/ag.rs`: Tüm HTTP çağrılarını soyutlayan `HttpIstemci` trait'i ve `ReqwestHttpIstemci`. Sırların (`webhook_url`, `bot_token`, `ntfy token`) loglara veya hata metinlerine sızmaması için `reqwest::Error::without_url()` ve `secrecy::SecretString` zorunludur.
- `src/yapilandirma.rs`: Tek TOML yapılandırması (`gozcu.toml`), `GOZCU_*` ortam değişkeni çözümü ve `dogrula()`.
- `src/depo.rs`: `rusqlite` (`bundled`, WAL modu) ile son durum (`kaynak_durumlari`), durum geçiş geçmişi (`durum_gecmisi`) ve saklama temizliği (`saklama_temizle`).
- `src/zamanlayici.rs`: Kaynak başına aralık, `jitter_yuzde`, `onay_sayisi`, `hata_sayaci`, üstel backoff, `ardisik_hata_uyarisi`, `Semaphore` eşzamanlılık sınırı ve `SIGTERM`/`SIGINT` ile temiz kapanış.
- `src/bildirim/`: `BildirimKanali` trait'i, şablon motoru (`sablon.rs`), `DiscordBildirim`, `TelegramBildirim`, `NtfyBildirim`.
- `src/kaynaklar/`: `domain` (RDAP), `minecraft` (SLP + SRV), `http` (status + SHA-256 + regex), `discord_vanity`, ve `tiktok` / `ssh` iskeletleri.
- `src/cli.rs` ve `src/tui.rs`: `calistir`, `kontrol`, `durum`, `dogrula` ve `izle` (`ratatui`).

## Değişmez Kurallar

1. **Ağ izolasyonu**: Gerçek ağ çağrısı yapan kaynaklar ve bildirim kanalları mutlaka trait (`HttpIstemci` veya `SlpBaglayici`) üzerinden konuşmalıdır.
2. **Testler internete çıkmaz**: Birim ve entegrasyon testleri `wiremock::MockServer`, yerel `tokio::net::TcpListener` (`127.0.0.1:0`) ve `tempfile::tempdir()` kullanır.
3. **Durum eşitliği**: `Durum::PartialEq` yalnızca `kod`, `sinif` ve `parmak_izi` alanlarını karşılaştırır. Gecikme (`gecikme_ms`) gibi sürekli oynayan değerleri `parmak_izi` yerine `detaylar` haritasına koyun.
4. **Hata semantiği**: Geçici hatalar (`KaynakHatasi::Gecici`) kayıtlı durumu değiştirmez; yalnızca `hata_sayaci`nı artırır ve backoff uygular.
5. **Doğrulama**: Her değişiklikten sonra aşağıdaki dört komut temiz geçmelidir:
   ```bash
   cargo fmt --check
   cargo build
   cargo test
   cargo clippy --all-targets -- -D warnings
   ```
