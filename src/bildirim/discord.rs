//! Discord webhook bildirim kanalı.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};

use crate::ag::{HttpIstek, HttpIstemci};
use crate::cekirdek::DurumSinifi;

use super::{BildirimHatasi, BildirimKanali, BildirimMesaji, istek_gonder_tekrarli};

const KANAL_ADI: &str = "discord";
const RENK_SAGLIKLI: u32 = 0x2E_CC_71;
const RENK_UYARI: u32 = 0xF3_9C_12;
const RENK_KRITIK: u32 = 0xE7_4C_3C;
const RENK_BILINMIYOR: u32 = 0x95_A5_A6;

/// Discord webhook'una embed gönderen bildirim kanalı.
pub struct DiscordBildirim {
    http: Arc<dyn HttpIstemci>,
    webhook_url: SecretString,
    mention: Option<String>,
    zaman_asimi: Duration,
}

impl fmt::Debug for DiscordBildirim {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DiscordBildirim")
            .field("webhook_url", &"[GİZLİ]")
            .field("mention", &self.mention)
            .finish()
    }
}

impl DiscordBildirim {
    pub fn yeni(
        http: Arc<dyn HttpIstemci>,
        webhook_url: SecretString,
        mention: Option<String>,
        zaman_asimi: Duration,
    ) -> Self {
        Self {
            http,
            webhook_url,
            mention: mention.filter(|m| !m.trim().is_empty()),
            zaman_asimi,
        }
    }

    fn govde_olustur(&self, mesaj: &BildirimMesaji) -> Value {
        let renk = match mesaj.sinif() {
            DurumSinifi::Saglikli => RENK_SAGLIKLI,
            DurumSinifi::Uyari => RENK_UYARI,
            DurumSinifi::Kritik => RENK_KRITIK,
            DurumSinifi::Bilinmiyor => RENK_BILINMIYOR,
        };
        let onceki = mesaj
            .olay
            .onceki_durum
            .as_ref()
            .map_or("-", |d| d.etiket.as_str());
        let mut alanlar = vec![
            json!({"name": "Kaynak", "value": format!("`{}`", mesaj.olay.kaynak_adi), "inline": true}),
            json!({"name": "Tür", "value": mesaj.olay.kaynak_turu, "inline": true}),
            json!({"name": "Geçiş", "value": format!("{onceki} -> {}", mesaj.olay.yeni_durum.etiket), "inline": false}),
        ];
        for (k, v) in &mesaj.olay.yeni_durum.detaylar {
            alanlar.push(json!({"name": k, "value": v, "inline": true}));
        }

        let mut payload = json!({
            "embeds": [{
                "title": mesaj.baslik,
                "description": mesaj.govde,
                "color": renk,
                "fields": alanlar,
                "timestamp": mesaj.olay.zaman.to_rfc3339(),
            }]
        });
        if let Some(m) = &self.mention {
            payload["content"] = Value::String(m.clone());
        }
        payload
    }
}

#[async_trait]
impl BildirimKanali for DiscordBildirim {
    fn ad(&self) -> &'static str {
        KANAL_ADI
    }

    async fn gonder(&self, mesaj: &BildirimMesaji) -> Result<(), BildirimHatasi> {
        let bytes = serde_json::to_vec(&self.govde_olustur(mesaj)).map_err(|e| {
            BildirimHatasi::Yapilandirma {
                kanal: KANAL_ADI,
                mesaj: e.to_string(),
            }
        })?;
        let url = self.webhook_url.expose_secret().to_owned();
        let zaman_asimi = self.zaman_asimi;
        istek_gonder_tekrarli(&*self.http, KANAL_ADI, || {
            HttpIstek::post_json(&url, bytes.clone(), zaman_asimi)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::ag::ReqwestHttpIstemci;
    use crate::cekirdek::{Durum, Olay};

    #[tokio::test]
    async fn discord_embed_gonderir_ve_429_yeniden_dener() {
        let server = MockServer::start().await;
        let token = "GIZLI_WEBHOOK_TOKEN";
        Mock::given(method("POST"))
            .and(path(format!("/api/webhooks/1/{token}")))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "0"))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("/api/webhooks/1/{token}")))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        let http = Arc::new(ReqwestHttpIstemci::yeni().unwrap());
        let bildirim = DiscordBildirim::yeni(
            http,
            SecretString::from(format!("{}/api/webhooks/1/{token}", server.uri())),
            Some("<@999>".to_owned()),
            Duration::from_secs(3),
        );
        let onceki = Durum::yeni("alinmis", "Alınmış", DurumSinifi::Saglikli);
        let yeni = Durum::yeni("bosta", "BOŞTA", DurumSinifi::Kritik);
        let olay = Olay::durum_degisti("oyun", "discord_vanity", Some(onceki), yeni, Utc::now());
        let mesaj = BildirimMesaji::olaydan(&olay, "{kaynak}: {onceki} -> {yeni}");

        bildirim.gonder(&mesaj).await.unwrap();
        let istekler = server.received_requests().await.unwrap();
        assert_eq!(istekler.len(), 2);
        let govde: Value = serde_json::from_slice(&istekler[1].body).unwrap();
        assert_eq!(govde["content"], "<@999>");
        assert_eq!(govde["embeds"][0]["description"], "oyun: Alınmış -> BOŞTA");
    }
}
