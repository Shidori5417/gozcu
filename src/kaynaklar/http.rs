//! HTTP durum kodu ve içerik değişimi kaynağı.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use regex::Regex;
use sha2::{Digest, Sha256};

use crate::ag::{HttpIstek, HttpIstemci, HttpMetod};
use crate::cekirdek::{Durum, DurumSinifi, Kaynak, KaynakHatasi};

/// Bir HTTP ucunun durum kodunu, içerik özetini (SHA-256) ve/veya regex eşleşmesini izler.
pub struct HttpKaynak {
    ad: String,
    url: String,
    metod: HttpMetod,
    beklenen_durumlar: Vec<u16>,
    icerik_izle: bool,
    icerik_deseni: Option<Regex>,
    zaman_asimi: Duration,
    http: Arc<dyn HttpIstemci>,
}

impl HttpKaynak {
    #[allow(clippy::too_many_arguments)]
    pub fn yeni(
        ad: String,
        url: String,
        metod: &str,
        beklenen_durumlar: Vec<u16>,
        icerik_izle: bool,
        icerik_deseni: Option<&str>,
        zaman_asimi: Duration,
        http: Arc<dyn HttpIstemci>,
    ) -> Result<Self, KaynakHatasi> {
        let http_metod = match metod.to_ascii_uppercase().as_str() {
            "GET" => HttpMetod::Get,
            "HEAD" => HttpMetod::Head,
            diger => {
                return Err(KaynakHatasi::kalici(format!(
                    "desteklenmeyen HTTP metodu: {diger}"
                )));
            }
        };
        let desen = match icerik_deseni {
            Some(p) => Some(
                Regex::new(p)
                    .map_err(|e| KaynakHatasi::kalici(format!("geçersiz regex deseni: {e}")))?,
            ),
            None => None,
        };
        Ok(Self {
            ad,
            url,
            metod: http_metod,
            beklenen_durumlar,
            icerik_izle,
            icerik_deseni: desen,
            zaman_asimi,
            http,
        })
    }
}

#[async_trait]
impl Kaynak for HttpKaynak {
    fn ad(&self) -> &str {
        &self.ad
    }

    fn tur(&self) -> &str {
        "http"
    }

    async fn kontrol(&self) -> Result<Durum, KaynakHatasi> {
        let istek = HttpIstek {
            metod: self.metod,
            url: self.url.clone(),
            basliklar: Vec::new(),
            govde: None,
            zaman_asimi: self.zaman_asimi,
        };
        let yanit = self
            .http
            .gonder(istek)
            .await
            .map_err(|e| KaynakHatasi::gecici(format!("HTTP isteği başarısız: {e}")))?;

        let durum_uygun = self.beklenen_durumlar.contains(&yanit.durum);
        let govde_ozeti = if self.icerik_izle {
            let mut hasher = Sha256::new();
            hasher.update(&yanit.govde);
            let digest = hasher.finalize();
            Some(hex_kisa(&digest))
        } else {
            None
        };

        let desen_uygun = self
            .icerik_deseni
            .as_ref()
            .is_none_or(|re| re.is_match(&yanit.metin()));

        let (kod, etiket, sinif) = if !durum_uygun {
            (
                format!("durum_{}", yanit.durum),
                format!("Beklenmeyen HTTP {}", yanit.durum),
                DurumSinifi::Kritik,
            )
        } else if !desen_uygun {
            (
                "icerik_eslesmedi".to_owned(),
                format!("HTTP {} ama beklenen içerik yok", yanit.durum),
                DurumSinifi::Uyari,
            )
        } else {
            (
                "erisim_var".to_owned(),
                format!("HTTP {} OK", yanit.durum),
                DurumSinifi::Saglikli,
            )
        };

        let parmak_izi = match &govde_ozeti {
            Some(ozet) => format!("{}:{ozet}:{desen_uygun}", yanit.durum),
            None => format!("{}:{desen_uygun}", yanit.durum),
        };

        let mut d = Durum::yeni(kod, etiket, sinif)
            .parmak_izi_ile(parmak_izi)
            .detay_ekle("url", &self.url)
            .detay_ekle("http_durum", yanit.durum.to_string());
        if let Some(ozet) = govde_ozeti {
            d = d.detay_ekle("icerik_sha256", ozet);
        }
        Ok(d)
    }
}

fn hex_kisa(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(16);
    for b in bytes.iter().take(8) {
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::ag::ReqwestHttpIstemci;

    #[tokio::test]
    async fn http_durum_ve_icerik_degisimini_yakalar() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/sayfa"))
            .respond_with(ResponseTemplate::new(200).set_body_string("v1"))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/sayfa"))
            .respond_with(ResponseTemplate::new(200).set_body_string("v2"))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/sayfa"))
            .respond_with(ResponseTemplate::new(503).set_body_string("bakım"))
            .mount(&server)
            .await;

        let http = Arc::new(ReqwestHttpIstemci::yeni().unwrap());
        let kaynak = HttpKaynak::yeni(
            "web".into(),
            format!("{}/sayfa", server.uri()),
            "GET",
            vec![200],
            true,
            None,
            Duration::from_secs(3),
            http,
        )
        .unwrap();

        let d1 = kaynak.kontrol().await.unwrap();
        let d2 = kaynak.kontrol().await.unwrap();
        let d3 = kaynak.kontrol().await.unwrap();

        assert_eq!(d1.kod, "erisim_var");
        assert_eq!(d2.kod, "erisim_var");
        assert_ne!(d1, d2); // içerik değişti -> parmak_izi farklı
        assert_eq!(d3.kod, "durum_503");
        assert_eq!(d3.sinif, DurumSinifi::Kritik);
    }
}
