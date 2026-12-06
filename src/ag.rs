//! Ağ çağrılarını soyutlayan trait'ler ve gerçek `reqwest` uygulaması.
//!
//! Testler [`HttpIstemci`] ve [`SlpBaglayici`] arkasında sahte/yerel sunucularla çalışır.

use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use thiserror::Error;

/// Desteklenen HTTP metodları.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMetod {
    Get,
    Post,
    Head,
}

/// Soyut HTTP isteği.
#[derive(Debug, Clone)]
pub struct HttpIstek {
    pub metod: HttpMetod,
    pub url: String,
    pub basliklar: Vec<(String, String)>,
    pub govde: Option<Vec<u8>>,
    pub zaman_asimi: Duration,
}

impl HttpIstek {
    /// Basit bir `GET` isteği oluşturur.
    pub fn get(url: impl Into<String>, zaman_asimi: Duration) -> Self {
        Self {
            metod: HttpMetod::Get,
            url: url.into(),
            basliklar: Vec::new(),
            govde: None,
            zaman_asimi,
        }
    }

    /// JSON gövdeli bir `POST` isteği oluşturur.
    pub fn post_json(url: impl Into<String>, govde: Vec<u8>, zaman_asimi: Duration) -> Self {
        Self {
            metod: HttpMetod::Post,
            url: url.into(),
            basliklar: vec![("content-type".to_owned(), "application/json".to_owned())],
            govde: Some(govde),
            zaman_asimi,
        }
    }

    /// Düz metin veya ham gövdeli `POST` isteği oluşturur.
    pub fn post_raw(url: impl Into<String>, govde: Vec<u8>, zaman_asimi: Duration) -> Self {
        Self {
            metod: HttpMetod::Post,
            url: url.into(),
            basliklar: Vec::new(),
            govde: Some(govde),
            zaman_asimi,
        }
    }

    /// İsteğe başlık ekler.
    pub fn baslik_ekle(mut self, ad: impl Into<String>, deger: impl Into<String>) -> Self {
        self.basliklar.push((ad.into(), deger.into()));
        self
    }
}

/// Soyut HTTP yanıtı.
#[derive(Debug, Clone)]
pub struct HttpYanit {
    pub durum: u16,
    /// Küçük harfe çevrilmiş yanıt başlıkları.
    pub basliklar: BTreeMap<String, String>,
    pub govde: Vec<u8>,
}

impl HttpYanit {
    /// Gövdeyi UTF-8 metin olarak döndürür (kayıplı).
    pub fn metin(&self) -> String {
        String::from_utf8_lossy(&self.govde).into_owned()
    }

    /// Başlık değerini büyük/küçük harf duyarsız olarak okur.
    pub fn baslik(&self, ad: &str) -> Option<&str> {
        self.basliklar
            .get(&ad.to_ascii_lowercase())
            .map(String::as_str)
    }

    /// `Retry-After` başlığını saniye cinsinden okur.
    pub fn retry_after(&self) -> Option<Duration> {
        let raw = self.baslik("retry-after")?.trim();
        let secs = raw.parse::<f64>().ok()?;
        Duration::try_from_secs_f64(secs.max(0.0)).ok()
    }
}

/// HTTP taşıma hatası. Token veya gizli URL parçalarını dışarı sızdırmaz.
#[derive(Debug, Error)]
pub enum AgHatasi {
    #[error("istek zaman aşımına uğradı")]
    ZamanAsimi,
    #[error("ağ hatası: {0}")]
    Tasima(String),
}

/// Tüm HTTP tabanlı kaynaklar ve bildirim kanalları bu trait üzerinden konuşur.
#[async_trait]
pub trait HttpIstemci: Send + Sync {
    async fn gonder(&self, istek: HttpIstek) -> Result<HttpYanit, AgHatasi>;
}

/// `reqwest::Client` tabanlı gerçek HTTP istemcisi.
#[derive(Debug, Clone)]
pub struct ReqwestHttpIstemci {
    client: reqwest::Client,
}

impl ReqwestHttpIstemci {
    /// Varsayılan `User-Agent` ile istemci oluşturur.
    pub fn yeni() -> Result<Self, AgHatasi> {
        let client = reqwest::Client::builder()
            .user_agent(concat!("gozcu/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| AgHatasi::Tasima(e.without_url().to_string()))?;
        Ok(Self { client })
    }
}

#[async_trait]
impl HttpIstemci for ReqwestHttpIstemci {
    async fn gonder(&self, istek: HttpIstek) -> Result<HttpYanit, AgHatasi> {
        let metod = match istek.metod {
            HttpMetod::Get => reqwest::Method::GET,
            HttpMetod::Post => reqwest::Method::POST,
            HttpMetod::Head => reqwest::Method::HEAD,
        };
        let mut req = self
            .client
            .request(metod, &istek.url)
            .timeout(istek.zaman_asimi);
        for (ad, deger) in istek.basliklar {
            req = req.header(ad, deger);
        }
        if let Some(govde) = istek.govde {
            req = req.body(govde);
        }

        let resp = req.send().await.map_err(|e| {
            if e.is_timeout() {
                AgHatasi::ZamanAsimi
            } else {
                // Gizli webhook URL'leri veya bot token'ları asla hata mesajına girmez.
                AgHatasi::Tasima(e.without_url().to_string())
            }
        })?;

        let durum = resp.status().as_u16();
        let mut basliklar = BTreeMap::new();
        for (k, v) in resp.headers() {
            if let Ok(val) = v.to_str() {
                basliklar.insert(k.as_str().to_ascii_lowercase(), val.to_owned());
            }
        }
        let govde = resp
            .bytes()
            .await
            .map_err(|e| AgHatasi::Tasima(e.without_url().to_string()))?
            .to_vec();

        Ok(HttpYanit {
            durum,
            basliklar,
            govde,
        })
    }
}
