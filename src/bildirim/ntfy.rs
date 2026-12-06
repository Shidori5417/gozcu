//! ntfy.sh / self-hosted ntfy bildirim kanalı.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};

use crate::ag::{HttpIstemci, HttpIstek};
use crate::cekirdek::DurumSinifi;

use super::{BildirimHatasi, BildirimKanali, BildirimMesaji, istek_gonder_tekrarli};

const KANAL_ADI: &str = "ntfy";

/// ntfy sunucusuna HTTP POST ile bildirim gönderen kanal.
pub struct NtfyBildirim {
    http: Arc<dyn HttpIstemci>,
    sunucu: String,
    konu: String,
    token: Option<SecretString>,
    zaman_asimi: Duration,
}

impl fmt::Debug for NtfyBildirim {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NtfyBildirim")
            .field("sunucu", &self.sunucu)
            .field("konu", &self.konu)
            .field("token", &self.token.as_ref().map(|_| "[GİZLİ]"))
            .finish()
    }
}

impl NtfyBildirim {
    pub fn yeni(
        http: Arc<dyn HttpIstemci>,
        sunucu: &str,
        konu: String,
        token: Option<SecretString>,
        zaman_asimi: Duration,
    ) -> Self {
        Self {
            http,
            sunucu: sunucu.trim_end_matches('/').to_owned(),
            konu: konu.trim_start_matches('/').to_owned(),
            token,
            zaman_asimi,
        }
    }
}

#[async_trait]
impl BildirimKanali for NtfyBildirim {
    fn ad(&self) -> &'static str {
        KANAL_ADI
    }

    async fn gonder(&self, mesaj: &BildirimMesaji) -> Result<(), BildirimHatasi> {
        let url = format!("{}/{}", self.sunucu, self.konu);
        let (oncelik, etiket) = match mesaj.sinif() {
            DurumSinifi::Saglikli => ("default", "white_check_mark"),
            DurumSinifi::Uyari => ("default", "warning"),
            DurumSinifi::Kritik => ("high", "rotating_light"),
            DurumSinifi::Bilinmiyor => ("low", "grey_question"),
        };
        let govde = mesaj.govde.as_bytes().to_vec();
        let baslik = http_baslik_degeri(&mesaj.baslik);
        let zaman_asimi = self.zaman_asimi;
        let auth = self
            .token
            .as_ref()
            .map(|t| format!("Bearer {}", t.expose_secret()));

        istek_gonder_tekrarli(&*self.http, KANAL_ADI, || {
            let mut req = HttpIstek::post_raw(&url, govde.clone(), zaman_asimi)
                .baslik_ekle("Title", baslik.clone())
                .baslik_ekle("Priority", oncelik)
                .baslik_ekle("Tags", etiket);
            if let Some(ref bearer) = auth {
                req = req.baslik_ekle("Authorization", bearer.clone());
            }
            req
        })
        .await
    }
}

/// HTTP `Title` başlığı yalnızca ASCII karakter kabul ettiği için Türkçe/Unicode
/// başlıkları RFC 2047 (`=?UTF-8?B?...?=`) biçiminde kodlar ve satır sonlarını temizler.
fn http_baslik_degeri(metin: &str) -> String {
    let tek_satir: String = metin
        .chars()
        .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
        .collect();
    if tek_satir.bytes().all(|b| (0x20..=0x7E).contains(&b)) {
        tek_satir
    } else {
        format!("=?UTF-8?B?{}?=", base64_kodla(tek_satir.as_bytes()))
    }
}

fn base64_kodla(girdi: &[u8]) -> String {
    const ALFABE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut cikti = String::with_capacity(girdi.len().div_ceil(3) * 4);
    for parca in girdi.chunks(3) {
        let b0 = parca[0];
        let b1 = parca.get(1).copied().unwrap_or(0);
        let b2 = parca.get(2).copied().unwrap_or(0);
        let n = (u32::from(b0) << 16) | (u32::from(b1) << 8) | u32::from(b2);
        cikti.push(ALFABE[((n >> 18) & 0x3F) as usize] as char);
        cikti.push(ALFABE[((n >> 12) & 0x3F) as usize] as char);
        cikti.push(if parca.len() > 1 {
            ALFABE[((n >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        cikti.push(if parca.len() > 2 {
            ALFABE[(n & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    cikti
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::ag::ReqwestHttpIstemci;
    use crate::cekirdek::{Durum, Olay};

    #[tokio::test]
    async fn ntfy_baslik_oncelik_ve_bearer_token_gonderir() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/sunucu-uyarilari"))
            .and(header("Priority", "high"))
            .and(header("Authorization", "Bearer tk_gizli"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;

        let http = Arc::new(ReqwestHttpIstemci::yeni().unwrap());
        let bildirim = NtfyBildirim::yeni(
            http,
            &server.uri(),
            "sunucu-uyarilari".to_owned(),
            Some(SecretString::from("tk_gizli".to_owned())),
            Duration::from_secs(3),
        );
        let yeni = Durum::yeni("cevrimdisi", "Çevrimdışı", DurumSinifi::Kritik);
        let olay = Olay::durum_degisti("mc", "minecraft", None, yeni, Utc::now());
        let mesaj = BildirimMesaji::olaydan(&olay, "{kaynak} -> {yeni}");

        bildirim.gonder(&mesaj).await.unwrap();
        let reqs = server.received_requests().await.unwrap();
        assert_eq!(String::from_utf8_lossy(&reqs[0].body), "mc -> Çevrimdışı");
    }
}
