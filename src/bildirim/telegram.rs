//! Telegram Bot API bildirim kanalı (`sendMessage`, HTML biçimi).

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};

use crate::ag::{HttpIstek, HttpIstemci};
use crate::cekirdek::DurumSinifi;

use super::{BildirimHatasi, BildirimKanali, BildirimMesaji, istek_gonder_tekrarli};

pub const VARSAYILAN_TELEGRAM_URL: &str = "https://api.telegram.org";
const KANAL_ADI: &str = "telegram";

/// Telegram HTML parse modunda özel anlamı olan karakterleri kaçışlar.
pub fn html_kacis(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

/// Telegram botuna `sendMessage` isteği gönderen bildirim kanalı.
pub struct TelegramBildirim {
    http: Arc<dyn HttpIstemci>,
    taban_url: String,
    token: SecretString,
    chat_id: String,
    zaman_asimi: Duration,
}

impl fmt::Debug for TelegramBildirim {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TelegramBildirim")
            .field("taban_url", &self.taban_url)
            .field("token", &"[GİZLİ]")
            .field("chat_id", &self.chat_id)
            .finish()
    }
}

impl TelegramBildirim {
    pub fn yeni(
        http: Arc<dyn HttpIstemci>,
        taban_url: &str,
        token: SecretString,
        chat_id: String,
        zaman_asimi: Duration,
    ) -> Self {
        Self {
            http,
            taban_url: taban_url.trim_end_matches('/').to_owned(),
            token,
            chat_id,
            zaman_asimi,
        }
    }

    fn govde_olustur(&self, mesaj: &BildirimMesaji) -> Value {
        let simge = match mesaj.sinif() {
            DurumSinifi::Saglikli => "\u{1F7E2}",
            DurumSinifi::Uyari => "\u{1F7E0}",
            DurumSinifi::Kritik => "\u{1F534}",
            DurumSinifi::Bilinmiyor => "\u{26AA}",
        };
        let mut metin = format!(
            "{simge} <b>{}</b>\n\n{}",
            html_kacis(&mesaj.baslik),
            html_kacis(&mesaj.govde)
        );
        if !mesaj.olay.yeni_durum.detaylar.is_empty() {
            metin.push('\n');
            for (k, v) in &mesaj.olay.yeni_durum.detaylar {
                metin.push_str(&format!(
                    "\n• <b>{}</b>: <code>{}</code>",
                    html_kacis(k),
                    html_kacis(v)
                ));
            }
        }
        json!({
            "chat_id": self.chat_id,
            "text": metin,
            "parse_mode": "HTML",
            "disable_web_page_preview": true
        })
    }
}

#[async_trait]
impl BildirimKanali for TelegramBildirim {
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
        let url = format!(
            "{}/bot{}/sendMessage",
            self.taban_url,
            self.token.expose_secret()
        );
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
    async fn telegram_html_kacisli_mesaj_gonderir_ve_token_sizdirmaz() {
        let server = MockServer::start().await;
        let token = "123456:GizliBotToken";
        Mock::given(method("POST"))
            .and(path(format!("/bot{token}/sendMessage")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true})))
            .mount(&server)
            .await;

        let http = Arc::new(ReqwestHttpIstemci::yeni().unwrap());
        let bildirim = TelegramBildirim::yeni(
            http,
            &server.uri(),
            SecretString::from(token.to_owned()),
            "777".to_owned(),
            Duration::from_secs(3),
        );
        let yeni = Durum::yeni("hata", "Hata <500> & Uyarı", DurumSinifi::Kritik);
        let olay = Olay::durum_degisti("api", "http", None, yeni, Utc::now());
        let mesaj = BildirimMesaji::olaydan(&olay, "{kaynak}: {yeni}");

        bildirim.gonder(&mesaj).await.unwrap();
        let reqs = server.received_requests().await.unwrap();
        let body: Value = serde_json::from_slice(&reqs[0].body).unwrap();
        assert_eq!(body["chat_id"], "777");
        let text = body["text"].as_str().unwrap();
        assert!(text.contains("Hata &lt;500&gt; &amp; Uyarı"));
        assert!(!format!("{bildirim:?}").contains(token));
    }
}
