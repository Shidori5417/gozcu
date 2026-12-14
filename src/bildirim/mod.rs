//! Bildirim soyutlaması (`BildirimKanali`), çoklu kanal dağıtıcısı ve ortak HTTP 429 yeniden denemesi.

pub mod discord;
pub mod ntfy;
pub mod sablon;
pub mod telegram;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use thiserror::Error;
use tracing::warn;

use crate::ag::{HttpIstek, HttpIstemci, HttpYanit};
use crate::cekirdek::{DurumSinifi, Olay};
use crate::yapilandirma::Yapilandirma;

pub use discord::DiscordBildirim;
pub use ntfy::NtfyBildirim;
pub use sablon::sablon_uygula;
pub use telegram::TelegramBildirim;

const AZAMI_DENEME: u32 = 3;
const AZAMI_RETRY_BEKLEME: Duration = Duration::from_secs(30);
const VARSAYILAN_ZAMAN_ASIMI: Duration = Duration::from_secs(8);

#[derive(Debug, Error)]
pub enum BildirimHatasi {
    #[error("{kanal}: taşıma hatası: {mesaj}")]
    Tasima { kanal: &'static str, mesaj: String },
    #[error("{kanal}: sunucu HTTP {durum} döndürdü")]
    HttpDurum { kanal: &'static str, durum: u16 },
    #[error("{kanal}: hız sınırı aşıldı (retry-after {bekleme_sn:.1}s)")]
    HizSiniri {
        kanal: &'static str,
        bekleme_sn: f64,
    },
    #[error("{kanal}: yapılandırma hatası: {mesaj}")]
    Yapilandirma { kanal: &'static str, mesaj: String },
}

impl BildirimHatasi {
    /// Aynı bildirimi yeniden denemenin anlamsız olduğu kalıcı hata mı?
    ///
    /// Silinmiş webhook (404), geçersiz token (401/403) gibi 4xx yanıtları ve
    /// yapılandırma hataları kalıcıdır: kuyrukta bekletmek arkasındaki tüm
    /// bildirimleri sonsuza dek bloklar. Ağ hataları, 5xx, 408/425 ve hız sınırı
    /// (429) geçicidir; satır kuyrukta kalır ve sonraki kontrolde yeniden denenir.
    pub fn kalici_mi(&self) -> bool {
        match self {
            Self::Tasima { .. } | Self::HizSiniri { .. } => false,
            Self::HttpDurum { durum, .. } => {
                (400..500).contains(durum) && !matches!(durum, 408 | 425 | 429)
            }
            Self::Yapilandirma { .. } => true,
        }
    }
}

/// Kanaldan bağımsız bildirim içeriği.
#[derive(Debug, Clone)]
pub struct BildirimMesaji {
    pub olay: Olay,
    /// Varsayılan veya kanala özel şablondan üretilmiş gövde metni.
    pub govde: String,
    pub baslik: String,
}

impl BildirimMesaji {
    /// Bir [`Olay`] ve şablondan bildirim mesajı oluşturur.
    pub fn olaydan(olay: &Olay, sablon: &str) -> Self {
        let baslik = format!(
            "[{}] {}: {}",
            olay.kaynak_turu, olay.kaynak_adi, olay.yeni_durum.etiket
        );
        let govde = sablon_uygula(sablon, olay);
        Self {
            olay: olay.clone(),
            govde,
            baslik,
        }
    }

    /// Durum sınıfına göre renk kodu (Discord embed için).
    pub fn sinif(&self) -> DurumSinifi {
        self.olay.yeni_durum.sinif
    }
}

/// Her bildirim sağlayıcısının (Discord, Telegram, ntfy, ...) uyguladığı trait.
#[async_trait]
pub trait BildirimKanali: Send + Sync {
    /// Kanalın kısa adı (`discord`, `telegram`, `ntfy`).
    fn ad(&self) -> &'static str;

    /// Mesajı ilgili kanala iletir.
    async fn gonder(&self, mesaj: &BildirimMesaji) -> Result<(), BildirimHatasi>;
}

/// Yapılandırılmış tüm etkin bildirim kanallarını tutar ve fan-out yapar.
pub struct BildirimDagitici {
    kanallar: Vec<(String, Box<dyn BildirimKanali>)>,
    varsayilan_sablon: String,
}

impl BildirimDagitici {
    /// Yapılandırmadaki etkin kanallardan dağıtıcı oluşturur.
    pub fn yapilandirmadan(
        cfg: &Yapilandirma,
        http: Arc<dyn HttpIstemci>,
    ) -> Result<Self, BildirimHatasi> {
        let zaman_asimi = Duration::from_millis(cfg.genel.istek_zaman_asimi_ms.max(1_000));
        let mut kanallar: Vec<(String, Box<dyn BildirimKanali>)> = Vec::new();

        if cfg.bildirim.discord.etkin {
            let webhook = cfg
                .discord_webhook_sirri()
                .ok_or(BildirimHatasi::Yapilandirma {
                    kanal: "discord",
                    mesaj: "webhook URL tanımlı değil".to_owned(),
                })?;
            let sablon = cfg
                .bildirim
                .discord
                .sablon
                .clone()
                .unwrap_or_else(|| cfg.bildirim.sablon.clone());
            let kanal = DiscordBildirim::yeni(
                http.clone(),
                webhook,
                cfg.bildirim.discord.mention.clone(),
                zaman_asimi,
            );
            kanallar.push((sablon, Box::new(kanal)));
        }

        if cfg.bildirim.telegram.etkin {
            let token = cfg
                .telegram_token_sirri()
                .ok_or(BildirimHatasi::Yapilandirma {
                    kanal: "telegram",
                    mesaj: "bot token tanımlı değil".to_owned(),
                })?;
            let base = cfg
                .bildirim
                .telegram
                .api_taban_url
                .as_deref()
                .unwrap_or(telegram::VARSAYILAN_TELEGRAM_URL);
            let sablon = cfg
                .bildirim
                .telegram
                .sablon
                .clone()
                .unwrap_or_else(|| cfg.bildirim.sablon.clone());
            let kanal = TelegramBildirim::yeni(
                http.clone(),
                base,
                token,
                cfg.bildirim.telegram.chat_id.clone(),
                zaman_asimi,
            );
            kanallar.push((sablon, Box::new(kanal)));
        }

        if cfg.bildirim.ntfy.etkin {
            let sablon = cfg
                .bildirim
                .ntfy
                .sablon
                .clone()
                .unwrap_or_else(|| cfg.bildirim.sablon.clone());
            let kanal = NtfyBildirim::yeni(
                http,
                &cfg.bildirim.ntfy.sunucu,
                cfg.bildirim.ntfy.konu.clone(),
                cfg.ntfy_token_sirri(),
                zaman_asimi,
            );
            kanallar.push((sablon, Box::new(kanal)));
        }

        Ok(Self {
            kanallar,
            varsayilan_sablon: cfg.bildirim.sablon.clone(),
        })
    }

    /// Testlerde özel kanallarla dağıtıcı oluşturmak için kullanılır.
    pub fn kanallardan(
        varsayilan_sablon: impl Into<String>,
        kanallar: Vec<(Option<String>, Box<dyn BildirimKanali>)>,
    ) -> Self {
        let varsayilan = varsayilan_sablon.into();
        let hazir = kanallar
            .into_iter()
            .map(|(s, k)| (s.unwrap_or_else(|| varsayilan.clone()), k))
            .collect();
        Self {
            kanallar: hazir,
            varsayilan_sablon: varsayilan,
        }
    }

    /// Etkin kanal adlarını döner.
    pub fn etkin_kanallar(&self) -> Vec<&'static str> {
        self.kanallar.iter().map(|(_, k)| k.ad()).collect()
    }

    pub(crate) async fn kanala_gonder(&self, ad: &str, olay: &Olay) -> Result<(), BildirimHatasi> {
        let Some((sablon, kanal)) = self.kanallar.iter().find(|(_, k)| k.ad() == ad) else {
            return Err(BildirimHatasi::Yapilandirma {
                kanal: "dagitici",
                mesaj: "kanal bulunamadı".into(),
            });
        };
        let sablon = if sablon.is_empty() {
            &self.varsayilan_sablon
        } else {
            sablon
        };
        kanal.gonder(&BildirimMesaji::olaydan(olay, sablon)).await
    }

    /// Olayı tüm etkin kanallara gönderir; bir kanalın hatası diğerlerini durdurmaz.
    pub async fn olay_gonder(&self, olay: &Olay) -> Vec<(&'static str, BildirimHatasi)> {
        let mut hatalar = Vec::new();
        for (sablon, kanal) in &self.kanallar {
            let aktif_sablon = if sablon.is_empty() {
                &self.varsayilan_sablon
            } else {
                sablon
            };
            let mesaj = BildirimMesaji::olaydan(olay, aktif_sablon);
            if let Err(err) = kanal.gonder(&mesaj).await {
                warn!(kanal = kanal.ad(), hata = %err, "bildirim gönderilemedi");
                hatalar.push((kanal.ad(), err));
            }
        }
        hatalar
    }
}

#[derive(Deserialize)]
struct RetryGovde {
    retry_after: Option<f64>,
    parameters: Option<TelegramRetryParametre>,
}

#[derive(Deserialize)]
struct TelegramRetryParametre {
    retry_after: Option<f64>,
}

fn retry_after_coz(yanit: &HttpYanit) -> Option<Duration> {
    if let Some(d) = yanit.retry_after() {
        return Some(d);
    }
    let parsed: RetryGovde = serde_json::from_slice(&yanit.govde).ok()?;
    let secs = parsed
        .retry_after
        .or_else(|| parsed.parameters.and_then(|p| p.retry_after))?;
    Duration::try_from_secs_f64(secs.max(0.0)).ok()
}

/// HTTP 429 hız sınırını sınırlı sayıda tekrarlayarak istek gönderir.
pub(crate) async fn istek_gonder_tekrarli(
    http: &dyn HttpIstemci,
    kanal: &'static str,
    istek_olustur: impl Fn() -> HttpIstek,
) -> Result<(), BildirimHatasi> {
    for deneme in 1..=AZAMI_DENEME {
        let istek = istek_olustur();
        let yanit = http
            .gonder(istek)
            .await
            .map_err(|e| BildirimHatasi::Tasima {
                kanal,
                mesaj: e.to_string(),
            })?;

        if (200..300).contains(&yanit.durum) {
            return Ok(());
        }

        if yanit.durum == 429 {
            let bekleme = retry_after_coz(&yanit).unwrap_or(Duration::from_secs(1));
            if bekleme > AZAMI_RETRY_BEKLEME || deneme == AZAMI_DENEME {
                return Err(BildirimHatasi::HizSiniri {
                    kanal,
                    bekleme_sn: bekleme.as_secs_f64(),
                });
            }
            tokio::time::sleep(bekleme).await;
            continue;
        }

        return Err(BildirimHatasi::HttpDurum {
            kanal,
            durum: yanit.durum,
        });
    }
    unreachable!("döngü en az bir kez çalışır ve döner")
}

#[allow(dead_code)]
pub(crate) fn varsayilan_zaman_asimi() -> Duration {
    VARSAYILAN_ZAMAN_ASIMI
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kalici_ve_gecici_hatalar_ayrilir() {
        let http = |durum| BildirimHatasi::HttpDurum {
            kanal: "discord",
            durum,
        };
        for kalici in [400, 401, 403, 404, 410] {
            assert!(http(kalici).kalici_mi(), "{kalici} kalıcı olmalı");
        }
        for gecici in [408, 425, 429, 500, 502, 503] {
            assert!(!http(gecici).kalici_mi(), "{gecici} geçici olmalı");
        }
        let tasima = BildirimHatasi::Tasima {
            kanal: "ntfy",
            mesaj: "bağlantı reddedildi".into(),
        };
        assert!(!tasima.kalici_mi());
        let hiz = BildirimHatasi::HizSiniri {
            kanal: "telegram",
            bekleme_sn: 60.0,
        };
        assert!(!hiz.kalici_mi());
        let yapilandirma = BildirimHatasi::Yapilandirma {
            kanal: "dagitici",
            mesaj: "kanal bulunamadı".into(),
        };
        assert!(yapilandirma.kalici_mi());
    }
}
