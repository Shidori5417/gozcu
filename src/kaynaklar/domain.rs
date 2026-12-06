//! Domain kayıt durumu kaynağı (RDAP + IANA bootstrap).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::Mutex;

use crate::ag::{HttpIstek, HttpIstemci};
use crate::cekirdek::{Durum, DurumSinifi, Kaynak, KaynakHatasi};

pub const VARSAYILAN_BOOTSTRAP_URL: &str = "https://data.iana.org/rdap/dns.json";
const ONBELLEK_AZAMI_YAS: Duration = Duration::from_secs(24 * 60 * 60);
const RDAP_ACCEPT: &str = "application/rdap+json";

#[derive(Debug, Default)]
struct BootstrapHaritasi {
    sunucular: HashMap<String, String>,
}

#[derive(Deserialize)]
struct BootstrapDosyasi {
    services: Vec<(Vec<String>, Vec<String>)>,
}

impl BootstrapHaritasi {
    fn coz(json: &str) -> Result<Self, KaynakHatasi> {
        let dosya: BootstrapDosyasi = serde_json::from_str(json)
            .map_err(|e| KaynakHatasi::kalici(format!("RDAP bootstrap geçersiz JSON: {e}")))?;
        let mut sunucular = HashMap::new();
        for (tldler, urller) in dosya.services {
            let Some(ilk) = urller.first() else {
                continue;
            };
            let taban = if ilk.ends_with('/') {
                ilk.clone()
            } else {
                format!("{ilk}/")
            };
            for tld in tldler {
                sunucular.insert(tld.to_ascii_lowercase(), taban.clone());
            }
        }
        Ok(Self { sunucular })
    }

    fn taban_url(&self, ascii_domain: &str) -> Option<&str> {
        let parcalar: Vec<&str> = ascii_domain.trim_end_matches('.').split('.').collect();
        (1..parcalar.len())
            .find_map(|bas| self.sunucular.get(&parcalar[bas..].join(".")))
            .map(String::as_str)
    }
}

struct YukluBootstrap {
    harita: BootstrapHaritasi,
    zaman: SystemTime,
}

impl YukluBootstrap {
    fn taze_mi(&self) -> bool {
        SystemTime::now()
            .duration_since(self.zaman)
            .is_ok_and(|yas| yas < ONBELLEK_AZAMI_YAS)
    }
}

/// Ayrıştırılmış RDAP kayıt bilgisi.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RdapKayit {
    pub durumlar: Vec<String>,
    pub kayit_tarihi: Option<DateTime<Utc>>,
    pub bitis_tarihi: Option<DateTime<Utc>>,
    pub registrar: Option<String>,
    pub nameserverlar: Vec<String>,
}

/// RDAP üzerinden domain durumunu izleyen kaynak.
pub struct DomainKaynak {
    ad: String,
    ascii_domain: String,
    gorunen_domain: String,
    bitis_uyari_gun: i64,
    rdap_sunucusu: Option<String>,
    bootstrap_url: String,
    onbellek_yolu: PathBuf,
    zaman_asimi: Duration,
    http: Arc<dyn HttpIstemci>,
    bootstrap: Mutex<Option<YukluBootstrap>>,
}

impl DomainKaynak {
    #[allow(clippy::too_many_arguments)]
    pub fn yeni(
        ad: String,
        domain: &str,
        bitis_uyari_gun: i64,
        rdap_sunucusu: Option<String>,
        bootstrap_url: Option<String>,
        onbellek_yolu: PathBuf,
        zaman_asimi: Duration,
        http: Arc<dyn HttpIstemci>,
    ) -> Result<Self, KaynakHatasi> {
        let temiz = domain.trim().trim_end_matches('.').to_lowercase();
        let ascii = idna::domain_to_ascii(&temiz)
            .map_err(|_| KaynakHatasi::kalici(format!("geçersiz domain adı: {domain}")))?;
        Ok(Self {
            ad,
            ascii_domain: ascii,
            gorunen_domain: temiz,
            bitis_uyari_gun,
            rdap_sunucusu: rdap_sunucusu.map(
                |u| {
                    if u.ends_with('/') { u } else { format!("{u}/") }
                },
            ),
            bootstrap_url: bootstrap_url.unwrap_or_else(|| VARSAYILAN_BOOTSTRAP_URL.to_owned()),
            onbellek_yolu,
            zaman_asimi,
            http,
            bootstrap: Mutex::new(None),
        })
    }

    async fn rdap_tabani_bul(&self) -> Result<String, KaynakHatasi> {
        if let Some(ref sabit) = self.rdap_sunucusu {
            return Ok(sabit.clone());
        }
        let mut guard = self.bootstrap.lock().await;
        if !guard.as_ref().is_some_and(YukluBootstrap::taze_mi) {
            if let Some(yuklu) = self.onbellekten_oku().filter(YukluBootstrap::taze_mi) {
                *guard = Some(yuklu);
            } else {
                let indirilen = self.bootstrap_indir().await?;
                *guard = Some(indirilen);
            }
        }
        guard
            .as_ref()
            .and_then(|b| b.harita.taban_url(&self.ascii_domain))
            .map(str::to_owned)
            .ok_or_else(|| {
                KaynakHatasi::kalici(format!(
                    "{} TLD için RDAP sunucusu bulunamadı",
                    self.ascii_domain
                ))
            })
    }

    fn onbellekten_oku(&self) -> Option<YukluBootstrap> {
        let zaman = std::fs::metadata(&self.onbellek_yolu)
            .ok()?
            .modified()
            .ok()?;
        let metin = std::fs::read_to_string(&self.onbellek_yolu).ok()?;
        let harita = BootstrapHaritasi::coz(&metin).ok()?;
        Some(YukluBootstrap { harita, zaman })
    }

    async fn bootstrap_indir(&self) -> Result<YukluBootstrap, KaynakHatasi> {
        let istek = HttpIstek::get(&self.bootstrap_url, self.zaman_asimi);
        let yanit = self
            .http
            .gonder(istek)
            .await
            .map_err(|e| KaynakHatasi::gecici(format!("RDAP bootstrap alınamadı: {e}")))?;
        if !(200..300).contains(&yanit.durum) {
            return Err(KaynakHatasi::hiz_siniri(
                format!("RDAP bootstrap HTTP {}", yanit.durum),
                yanit.retry_after(),
            ));
        }
        let metin = yanit.metin();
        let harita = BootstrapHaritasi::coz(&metin)?;
        if let Some(ebeveyn) = self
            .onbellek_yolu
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
        {
            let _ = std::fs::create_dir_all(ebeveyn);
        }
        let _ = std::fs::write(&self.onbellek_yolu, &metin);
        Ok(YukluBootstrap {
            harita,
            zaman: SystemTime::now(),
        })
    }
}

#[async_trait]
impl Kaynak for DomainKaynak {
    fn ad(&self) -> &str {
        &self.ad
    }

    fn tur(&self) -> &str {
        "domain"
    }

    async fn kontrol(&self) -> Result<Durum, KaynakHatasi> {
        let taban = self.rdap_tabani_bul().await?;
        let url = format!("{taban}domain/{}", self.ascii_domain);
        let istek = HttpIstek::get(url, self.zaman_asimi).baslik_ekle("Accept", RDAP_ACCEPT);
        let yanit = self
            .http
            .gonder(istek)
            .await
            .map_err(|e| KaynakHatasi::gecici(format!("RDAP sorgu hatası: {e}")))?;

        match yanit.durum {
            200 => {
                let kayit = rdap_coz(&self.ascii_domain, &yanit.metin())?;
                Ok(durumu_hesapla(
                    &self.gorunen_domain,
                    &kayit,
                    self.bitis_uyari_gun,
                    Utc::now(),
                ))
            }
            404 => Ok(Durum::yeni(
                "bosta",
                format!("{} boşta görünüyor", self.gorunen_domain),
                DurumSinifi::Kritik,
            )
            .detay_ekle("domain", &self.gorunen_domain)),
            429 => Err(KaynakHatasi::hiz_siniri(
                "RDAP hız sınırı (429)",
                yanit.retry_after(),
            )),
            500..=599 => Err(KaynakHatasi::gecici(format!("RDAP HTTP {}", yanit.durum))),
            diger => Err(KaynakHatasi::kalici(format!(
                "RDAP beklenmeyen HTTP durumu: {diger}"
            ))),
        }
    }
}

fn durumu_hesapla(
    domain: &str,
    kayit: &RdapKayit,
    bitis_uyari_gun: i64,
    simdi: DateTime<Utc>,
) -> Durum {
    let durumlar = &kayit.durumlar;
    let has = |aranan: &str| durumlar.iter().any(|s| s == aranan);

    let (kod, etiket, sinif) = if has("pending delete") {
        (
            "pending_delete",
            "PendingDelete (düşmek üzere)",
            DurumSinifi::Kritik,
        )
    } else if has("redemption period") {
        ("redemption", "Redemption dönemi", DurumSinifi::Uyari)
    } else if has("client hold") || has("server hold") {
        ("askida", "Askıda (hold)", DurumSinifi::Uyari)
    } else if let Some(bitis) = kayit.bitis_tarihi {
        let kalan_gun = (bitis - simdi).num_days();
        if kalan_gun < 0 {
            ("suresi_doldu", "Süresi dolmuş", DurumSinifi::Uyari)
        } else if kalan_gun <= bitis_uyari_gun {
            ("bitis_yakin", "Bitiş tarihi yakın", DurumSinifi::Uyari)
        } else {
            ("aktif", "Kayıtlı (Aktif)", DurumSinifi::Saglikli)
        }
    } else {
        ("aktif", "Kayıtlı (Aktif)", DurumSinifi::Saglikli)
    };

    let mut d = Durum::yeni(kod, format!("{domain}: {etiket}"), sinif).detay_ekle("domain", domain);
    if let Some(ref reg) = kayit.registrar {
        d = d.detay_ekle("registrar", reg);
    }
    if let Some(bitis) = kayit.bitis_tarihi {
        d = d.detay_ekle("bitis", bitis.format("%Y-%m-%d").to_string());
    }
    if !kayit.nameserverlar.is_empty() {
        d = d.detay_ekle("nameservers", kayit.nameserverlar.join(", "));
    }
    d
}

/// RDAP domain yanıtını ayrıştırır.
pub fn rdap_coz(beklenen_domain: &str, json: &str) -> Result<RdapKayit, KaynakHatasi> {
    let doc: Value = serde_json::from_str(json)
        .map_err(|e| KaynakHatasi::kalici(format!("RDAP geçersiz JSON: {e}")))?;
    if !doc.is_object() {
        return Err(KaynakHatasi::kalici("RDAP yanıtı JSON nesnesi değil"));
    }
    if let Some(sinif) = doc.get("objectClassName").and_then(Value::as_str)
        && !sinif.eq_ignore_ascii_case("domain")
    {
        return Err(KaynakHatasi::kalici(format!(
            "RDAP yanıtı domain nesnesi değil: {sinif}"
        )));
    }
    let ldh = doc
        .get("ldhName")
        .and_then(Value::as_str)
        .map(|s| s.trim().trim_end_matches('.').to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| KaynakHatasi::kalici("RDAP yanıtında ldhName yok"))?;
    let beklenen = beklenen_domain
        .trim()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if ldh != beklenen {
        return Err(KaynakHatasi::kalici(format!(
            "RDAP yanıtı başka domain için: {ldh}"
        )));
    }

    let liste = |anahtar: &str| doc[anahtar].as_array().cloned().unwrap_or_default();
    let olaylar = liste("events");

    let mut durumlar: Vec<String> = liste("status")
        .iter()
        .filter_map(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .collect();
    durumlar.sort();
    durumlar.dedup();

    let mut nameserverlar: Vec<String> = liste("nameservers")
        .iter()
        .filter_map(|ns| ns["ldhName"].as_str())
        .map(|s| s.trim().trim_end_matches('.').to_ascii_lowercase())
        .collect();
    nameserverlar.sort();
    nameserverlar.dedup();

    let registrar = liste("entities")
        .iter()
        .find(|e| {
            e["roles"]
                .as_array()
                .is_some_and(|r| r.iter().any(|x| x.as_str() == Some("registrar")))
        })
        .and_then(|e| {
            e["vcardArray"][1]
                .as_array()
                .and_then(|arr| arr.iter().find(|p| p[0].as_str() == Some("fn")))
                .and_then(|p| p[3].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| e["handle"].as_str().filter(|h| !h.is_empty()))
                .map(str::to_owned)
        });

    Ok(RdapKayit {
        durumlar,
        kayit_tarihi: olay_tarihi(&olaylar, "registration"),
        bitis_tarihi: olay_tarihi(&olaylar, "expiration"),
        registrar,
        nameserverlar,
    })
}

fn olay_tarihi(olaylar: &[Value], aksiyon: &str) -> Option<DateTime<Utc>> {
    olaylar
        .iter()
        .find(|e| {
            e["eventAction"]
                .as_str()
                .is_some_and(|a| a.eq_ignore_ascii_case(aksiyon))
        })
        .and_then(|e| e["eventDate"].as_str())
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::ag::ReqwestHttpIstemci;

    #[tokio::test]
    async fn rdap_bootstrap_ile_aktif_ve_bosta_tespit_eder() {
        let server = MockServer::start().await;
        let dir = tempdir().unwrap();

        let bootstrap = serde_json::json!({
            "services": [
                [["com"], [format!("{}/rdap/", server.uri())]]
            ]
        });
        Mock::given(method("GET"))
            .and(path("/dns.json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(bootstrap))
            .mount(&server)
            .await;

        let aktif_rdap = serde_json::json!({
            "objectClassName": "domain",
            "ldhName": "ornek.com",
            "status": ["client transfer prohibited"],
            "events": [
                {"eventAction": "expiration", "eventDate": "2035-01-01T00:00:00Z"}
            ],
            "entities": [
                {"roles": ["registrar"], "vcardArray": ["vcard", [["fn", {}, "text", "TestRegistrar"]]]}
            ],
            "nameservers": [{"ldhName": "ns1.ornek.com"}]
        });
        Mock::given(method("GET"))
            .and(path("/rdap/domain/ornek.com"))
            .respond_with(ResponseTemplate::new(200).set_body_json(aktif_rdap))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rdap/domain/bosta-alan.com"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;

        let http = Arc::new(ReqwestHttpIstemci::yeni().unwrap());
        let k1 = DomainKaynak::yeni(
            "ornek".into(),
            "ornek.com",
            30,
            None,
            Some(format!("{}/dns.json", server.uri())),
            dir.path().join("dns.json"),
            Duration::from_secs(3),
            http.clone(),
        )
        .unwrap();
        let d1 = k1.kontrol().await.unwrap();
        assert_eq!(d1.kod, "aktif");
        assert_eq!(d1.sinif, DurumSinifi::Saglikli);
        assert_eq!(
            d1.detaylar.get("registrar").map(String::as_str),
            Some("TestRegistrar")
        );

        let k2 = DomainKaynak::yeni(
            "bosta".into(),
            "bosta-alan.com",
            30,
            None,
            Some(format!("{}/dns.json", server.uri())),
            dir.path().join("dns.json"),
            Duration::from_secs(3),
            http,
        )
        .unwrap();
        let d2 = k2.kontrol().await.unwrap();
        assert_eq!(d2.kod, "bosta");
        assert_eq!(d2.sinif, DurumSinifi::Kritik);
    }

    #[tokio::test]
    async fn rdap_pending_delete_durumunu_kritik_isaretler() {
        let server = MockServer::start().await;
        let dir = tempdir().unwrap();
        let rdap = serde_json::json!({
            "objectClassName": "domain",
            "ldhName": "dusecek.com",
            "status": ["pending delete"]
        });
        Mock::given(method("GET"))
            .and(path("/domain/dusecek.com"))
            .respond_with(ResponseTemplate::new(200).set_body_json(rdap))
            .mount(&server)
            .await;

        let http = Arc::new(ReqwestHttpIstemci::yeni().unwrap());
        let k = DomainKaynak::yeni(
            "dusecek".into(),
            "dusecek.com",
            30,
            Some(server.uri()),
            None,
            dir.path().join("dns.json"),
            Duration::from_secs(3),
            http,
        )
        .unwrap();
        let d = k.kontrol().await.unwrap();
        assert_eq!(d.kod, "pending_delete");
        assert_eq!(d.sinif, DurumSinifi::Kritik);
    }
}
