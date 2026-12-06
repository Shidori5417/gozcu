//! Discord vanity URL (`discord.gg/<kod>`) izleme kaynağı.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;

use crate::ag::{HttpIstemci, HttpIstek};
use crate::cekirdek::{Durum, DurumSinifi, Kaynak, KaynakHatasi};

pub const VARSAYILAN_DISCORD_API: &str = "https://discord.com";
const BILINMEYEN_DAVET_KODU: u64 = 10006;

#[derive(Deserialize)]
struct DavetYaniti {
    guild: Option<SunucuBilgisi>,
}

#[derive(Deserialize)]
struct SunucuBilgisi {
    id: Option<String>,
    name: Option<String>,
}

#[derive(Deserialize)]
struct HataGovdesi {
    code: Option<u64>,
    retry_after: Option<f64>,
}

/// Discord `GET /api/v10/invites/{kod}` ucu üzerinden vanity URL durumunu izler.
pub struct DiscordVanityKaynak {
    ad: String,
    kod: String,
    taban_url: String,
    zaman_asimi: Duration,
    http: Arc<dyn HttpIstemci>,
}

impl DiscordVanityKaynak {
    pub fn yeni(
        ad: String,
        kod: String,
        taban_url: Option<String>,
        zaman_asimi: Duration,
        http: Arc<dyn HttpIstemci>,
    ) -> Self {
        let base = taban_url
            .unwrap_or_else(|| VARSAYILAN_DISCORD_API.to_owned())
            .trim_end_matches('/')
            .to_owned();
        Self {
            ad,
            kod: kod.trim().to_ascii_lowercase(),
            taban_url: base,
            zaman_asimi,
            http,
        }
    }
}

#[async_trait]
impl Kaynak for DiscordVanityKaynak {
    fn ad(&self) -> &str {
        &self.ad
    }

    fn tur(&self) -> &str {
        "discord_vanity"
    }

    async fn kontrol(&self) -> Result<Durum, KaynakHatasi> {
        let url = format!("{}/api/v10/invites/{}", self.taban_url, self.kod);
        let yanit = self
            .http
            .gonder(HttpIstek::get(url, self.zaman_asimi))
            .await
            .map_err(|e| KaynakHatasi::gecici(format!("Discord isteği başarısız: {e}")))?;

        match yanit.durum {
            200 => {
                let sunucu = serde_json::from_slice::<DavetYaniti>(&yanit.govde)
                    .ok()
                    .and_then(|b| b.guild);
                let sunucu_adi = sunucu
                    .as_ref()
                    .and_then(|g| g.name.as_deref())
                    .unwrap_or("Bilinmeyen sunucu");
                let mut d = Durum::yeni(
                    "alinmis",
                    format!("discord.gg/{} alınmış ({sunucu_adi})", self.kod),
                    DurumSinifi::Saglikli,
                )
                .detay_ekle("kod", &self.kod)
                .detay_ekle("sunucu", sunucu_adi);
                if let Some(id) = sunucu.and_then(|g| g.id) {
                    d = d.detay_ekle("sunucu_id", id);
                }
                Ok(d)
            }
            404 => match serde_json::from_slice::<HataGovdesi>(&yanit.govde) {
                Ok(HataGovdesi {
                    code: Some(BILINMEYEN_DAVET_KODU),
                    ..
                }) => Ok(Durum::yeni(
                    "bosta",
                    format!("discord.gg/{} BOŞTA!", self.kod),
                    DurumSinifi::Kritik,
                )
                .detay_ekle("kod", &self.kod)),
                _ => Ok(Durum::yeni(
                    "belirsiz",
                    format!("discord.gg/{} belirsiz HTTP 404", self.kod),
                    DurumSinifi::Bilinmiyor,
                )
                .detay_ekle("kod", &self.kod)),
            },
            429 => {
                let govde_retry = serde_json::from_slice::<HataGovdesi>(&yanit.govde)
                    .ok()
                    .and_then(|b| b.retry_after)
                    .and_then(|s| Duration::try_from_secs_f64(s.max(0.0)).ok());
                Err(KaynakHatasi::hiz_siniri(
                    "Discord API hız sınırı (429)",
                    govde_retry.or_else(|| yanit.retry_after()),
                ))
            }
            500..=599 => Err(KaynakHatasi::gecici(format!(
                "Discord API HTTP {}",
                yanit.durum
            ))),
            diger => Err(KaynakHatasi::kalici(format!(
                "Discord beklenmeyen HTTP {diger}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::ag::ReqwestHttpIstemci;

    #[tokio::test]
    async fn vanity_alinmis_bosta_ve_429_siniflandirir() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v10/invites/oyun"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"code": "oyun", "guild": {"id": "10", "name": "Oyun"}})),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v10/invites/oyun"))
            .respond_with(
                ResponseTemplate::new(404)
                    .set_body_json(json!({"code": 10006, "message": "Unknown Invite"})),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v10/invites/oyun"))
            .respond_with(
                ResponseTemplate::new(429).set_body_json(json!({"retry_after": 2.5})),
            )
            .mount(&server)
            .await;

        let http = Arc::new(ReqwestHttpIstemci::yeni().unwrap());
        let k = DiscordVanityKaynak::yeni(
            "vanity".into(),
            "oyun".into(),
            Some(server.uri()),
            Duration::from_secs(3),
            http,
        );

        let d1 = k.kontrol().await.unwrap();
        assert_eq!(d1.kod, "alinmis");
        assert_eq!(d1.sinif, DurumSinifi::Saglikli);

        let d2 = k.kontrol().await.unwrap();
        assert_eq!(d2.kod, "bosta");
        assert_eq!(d2.sinif, DurumSinifi::Kritik);

        let err = k.kontrol().await.unwrap_err();
        assert!(err.gecici_mi());
        assert_eq!(err.retry_after(), Some(Duration::from_millis(2500)));
    }
}
