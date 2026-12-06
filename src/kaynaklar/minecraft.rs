//! Minecraft Java Edition Server List Ping (SLP) kaynağı.
//!
//! Protokol: Handshake (0x00) -> Status Request (0x00) -> Status Response -> Ping/Pong (0x01).
//! Varsayılan port (25565) ve alan adı verildiğinde isteğe bağlı `_minecraft._tcp.<adres>` SRV kaydı çözülür.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use hickory_resolver::Resolver;
use hickory_resolver::config::{CLOUDFLARE, ResolverConfig};
use hickory_resolver::net::runtime::TokioRuntimeProvider;
use hickory_resolver::proto::rr::{RData, RecordType};
use serde::Deserialize;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::cekirdek::{Durum, DurumSinifi, Kaynak, KaynakHatasi};

const EL_SIKISMA_PROTOKOL_SURUMU: i32 = 769;
const AZAMI_PAKET_UZUNLUGU: usize = 2 * 1024 * 1024;
const VARINT_AZAMI_BAYT: usize = 5;
const PAKET_DURUM: i32 = 0x00;
const PAKET_PING: i32 = 0x01;

/// Minecraft SLP yanıtından çıkarılan özet sunucu durumu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MinecraftSunucuBilgisi {
    pub surum: String,
    pub protokol: i32,
    pub cevrimici_oyuncu: i64,
    pub azami_oyuncu: i64,
    pub motd: String,
    pub gecikme_ms: u64,
}

/// Ağ çağrısını soyutlayan Minecraft SLP bağlayıcı trait'i.
#[async_trait]
pub trait SlpBaglayici: Send + Sync {
    async fn sorgula(
        &self,
        adres: &str,
        port: u16,
        srv_cozumle: bool,
        zaman_asimi: Duration,
    ) -> Result<Option<MinecraftSunucuBilgisi>, KaynakHatasi>;
}

/// Gerçek TCP + opsiyonel SRV çözümlemeli SLP istemcisi.
#[derive(Debug, Default)]
pub struct GercekSlpBaglayici;

#[async_trait]
impl SlpBaglayici for GercekSlpBaglayici {
    async fn sorgula(
        &self,
        adres: &str,
        port: u16,
        srv_cozumle: bool,
        zaman_asimi: Duration,
    ) -> Result<Option<MinecraftSunucuBilgisi>, KaynakHatasi> {
        let (baglan_host, baglan_port) = if srv_cozumle && port == 25565 && !ip_mi(adres) {
            srv_coz(adres, zaman_asimi)
                .await
                .unwrap_or_else(|| (adres.to_owned(), port))
        } else {
            (adres.to_owned(), port)
        };

        match tokio::time::timeout(
            zaman_asimi,
            slp_degis_tokus(&baglan_host, baglan_port, adres, baglan_port, zaman_asimi),
        )
        .await
        {
            Ok(Ok(bilgi)) => Ok(Some(bilgi)),
            Ok(Err(_)) | Err(_) => Ok(None),
        }
    }
}

/// Minecraft sunucu izleme kaynağı.
pub struct MinecraftKaynak {
    ad: String,
    adres: String,
    port: u16,
    srv_cozumle: bool,
    oyuncu_degisimi_bildir: bool,
    zaman_asimi: Duration,
    baglayici: Arc<dyn SlpBaglayici>,
}

impl MinecraftKaynak {
    pub fn yeni(
        ad: String,
        adres: String,
        port: u16,
        srv_cozumle: bool,
        oyuncu_degisimi_bildir: bool,
        zaman_asimi: Duration,
        baglayici: Arc<dyn SlpBaglayici>,
    ) -> Self {
        Self {
            ad,
            adres,
            port,
            srv_cozumle,
            oyuncu_degisimi_bildir,
            zaman_asimi,
            baglayici,
        }
    }
}

#[async_trait]
impl Kaynak for MinecraftKaynak {
    fn ad(&self) -> &str {
        &self.ad
    }

    fn tur(&self) -> &str {
        "minecraft"
    }

    async fn kontrol(&self) -> Result<Durum, KaynakHatasi> {
        match self
            .baglayici
            .sorgula(&self.adres, self.port, self.srv_cozumle, self.zaman_asimi)
            .await?
        {
            Some(bilgi) => {
                let parmak_izi = if self.oyuncu_degisimi_bildir {
                    format!(
                        "{}:{}/{}",
                        bilgi.surum, bilgi.cevrimici_oyuncu, bilgi.azami_oyuncu
                    )
                } else {
                    bilgi.surum.clone()
                };
                let etiket = format!(
                    "Çevrimiçi ({}/{}, {})",
                    bilgi.cevrimici_oyuncu, bilgi.azami_oyuncu, bilgi.surum
                );
                Ok(Durum::yeni("cevrimici", etiket, DurumSinifi::Saglikli)
                    .parmak_izi_ile(parmak_izi)
                    .detay_ekle("adres", format!("{}:{}", self.adres, self.port))
                    .detay_ekle("surum", &bilgi.surum)
                    .detay_ekle(
                        "oyuncular",
                        format!("{}/{}", bilgi.cevrimici_oyuncu, bilgi.azami_oyuncu),
                    )
                    .detay_ekle("gecikme_ms", bilgi.gecikme_ms.to_string())
                    .detay_ekle("motd", &bilgi.motd))
            }
            None => Ok(Durum::yeni(
                "cevrimdisi",
                format!("Çevrimdışı ({}:{})", self.adres, self.port),
                DurumSinifi::Kritik,
            )
            .detay_ekle("adres", format!("{}:{}", self.adres, self.port))),
        }
    }
}

fn ip_mi(adres: &str) -> bool {
    let t = adres.trim();
    t.parse::<IpAddr>().is_ok()
        || t.strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .is_some_and(|ic| ic.parse::<IpAddr>().is_ok())
}

async fn srv_coz(adres: &str, zaman_asimi: Duration) -> Option<(String, u16)> {
    let mut builder = Resolver::builder_tokio().unwrap_or_else(|_| {
        Resolver::builder_with_config(
            ResolverConfig::udp_and_tcp(&CLOUDFLARE),
            TokioRuntimeProvider::default(),
        )
    });
    builder.options_mut().timeout = zaman_asimi;
    let resolver = builder.build().ok()?;
    let isim = format!("_minecraft._tcp.{}.", adres.trim_end_matches('.'));
    let lookup = tokio::time::timeout(zaman_asimi, resolver.lookup(isim, RecordType::SRV))
        .await
        .ok()?
        .ok()?;
    lookup
        .answers()
        .iter()
        .filter_map(|rec| match &rec.data {
            RData::SRV(srv) => Some(srv),
            _ => None,
        })
        .min_by(|a, b| {
            a.priority
                .cmp(&b.priority)
                .then_with(|| b.weight.cmp(&a.weight))
        })
        .and_then(|srv| {
            let hedef = srv.target.to_ascii().trim_end_matches('.').to_owned();
            if hedef.is_empty() || srv.port == 0 {
                None
            } else {
                Some((hedef, srv.port))
            }
        })
}

async fn slp_degis_tokus(
    baglan_host: &str,
    baglan_port: u16,
    el_sikisma_host: &str,
    el_sikisma_port: u16,
    butce: Duration,
) -> std::io::Result<MinecraftSunucuBilgisi> {
    let baslangic = Instant::now();
    let ciplak_host = baglan_host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(baglan_host);
    let mut akis = TcpStream::connect((ciplak_host, baglan_port)).await?;
    akis.set_nodelay(true)?;

    let mut cikis = el_sikisma_paketi(el_sikisma_host, el_sikisma_port);
    cikis.extend_from_slice(&[0x01, PAKET_DURUM as u8]);

    let gonderim = Instant::now();
    akis.write_all(&cikis).await?;
    akis.flush().await?;

    let (paket_id, govde) = paket_oku(&mut akis).await?;
    if paket_id != PAKET_DURUM {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("beklenmeyen paket id: {paket_id}"),
        ));
    }
    let durum_gecikme = gonderim.elapsed();
    let json_metin = slp_string_oku(&govde)?;
    let mut bilgi = durum_json_coz(&json_metin, durum_gecikme)?;

    let ping_butce = butce.saturating_sub(baslangic.elapsed()) / 2;
    if !ping_butce.is_zero()
        && let Ok(Ok(rtt)) = tokio::time::timeout(ping_butce, ping_at(&mut akis)).await
    {
        bilgi.gecikme_ms = rtt.as_millis() as u64;
    }
    Ok(bilgi)
}

async fn ping_at(akis: &mut TcpStream) -> std::io::Result<Duration> {
    let token = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0i64, |d| d.as_millis() as i64);
    let mut paket = Vec::with_capacity(10);
    varint_yaz(&mut paket, 9);
    varint_yaz(&mut paket, PAKET_PING);
    paket.extend_from_slice(&token.to_be_bytes());

    let bas = Instant::now();
    akis.write_all(&paket).await?;
    akis.flush().await?;
    let (id, govde) = paket_oku(akis).await?;
    let rtt = bas.elapsed();
    if id != PAKET_PING || govde.as_slice() != token.to_be_bytes() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "geçersiz pong yanıtı",
        ));
    }
    Ok(rtt)
}

/// Minecraft VarInt kodlayıcı.
pub fn varint_yaz(tampon: &mut Vec<u8>, deger: i32) {
    let mut v = deger as u32;
    loop {
        let bayt = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            tampon.push(bayt);
            return;
        }
        tampon.push(bayt | 0x80);
    }
}

/// Senkron dilimden VarInt çözer.
pub fn varint_oku(baytlar: &[u8]) -> std::io::Result<(i32, usize)> {
    let mut biriken = 0u32;
    for i in 0..VARINT_AZAMI_BAYT {
        let &b = baytlar.get(i).ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "eksik varint")
        })?;
        biriken |= u32::from(b & 0x7f) << (7 * i);
        if b & 0x80 == 0 {
            return Ok((biriken as i32, i + 1));
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        "VarInt çok uzun",
    ))
}

async fn varint_oku_async<R: AsyncRead + Unpin>(okuyucu: &mut R) -> std::io::Result<i32> {
    let mut biriken = 0u32;
    for i in 0..VARINT_AZAMI_BAYT {
        let b = okuyucu.read_u8().await?;
        biriken |= u32::from(b & 0x7f) << (7 * i);
        if b & 0x80 == 0 {
            return Ok(biriken as i32);
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        "VarInt çok uzun",
    ))
}

/// Uzunluk önekli Handshake paketi oluşturur (next_state = 1).
pub fn el_sikisma_paketi(host: &str, port: u16) -> Vec<u8> {
    let mut govde = Vec::with_capacity(host.len() + 10);
    varint_yaz(&mut govde, 0x00);
    varint_yaz(&mut govde, EL_SIKISMA_PROTOKOL_SURUMU);
    varint_yaz(&mut govde, i32::try_from(host.len()).unwrap_or(i32::MAX));
    govde.extend_from_slice(host.as_bytes());
    govde.extend_from_slice(&port.to_be_bytes());
    varint_yaz(&mut govde, 1);

    let mut paket = Vec::with_capacity(govde.len() + 5);
    varint_yaz(&mut paket, i32::try_from(govde.len()).unwrap_or(i32::MAX));
    paket.extend_from_slice(&govde);
    paket
}

async fn paket_oku<R: AsyncRead + Unpin>(okuyucu: &mut R) -> std::io::Result<(i32, Vec<u8>)> {
    let uzunluk = varint_oku_async(okuyucu).await?;
    let u = usize::try_from(uzunluk)
        .ok()
        .filter(|&n| n > 0 && n <= AZAMI_PAKET_UZUNLUGU)
        .ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "geçersiz paket boyutu")
        })?;
    let mut tampon = vec![0u8; u];
    okuyucu.read_exact(&mut tampon).await?;
    let (id, harcanan) = varint_oku(&tampon)?;
    Ok((id, tampon[harcanan..].to_vec()))
}

fn slp_string_oku(govde: &[u8]) -> std::io::Result<String> {
    let (uzunluk, harcanan) = varint_oku(govde)?;
    let u = usize::try_from(uzunluk).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidData, "negatif metin uzunluğu")
    })?;
    let dilim = govde
        .get(harcanan..harcanan + u)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "eksik metin"))?;
    String::from_utf8(dilim.to_vec())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

#[derive(Deserialize, Default)]
struct HamDurum {
    #[serde(default)]
    version: Option<HamSurum>,
    #[serde(default)]
    players: Option<HamOyuncular>,
    #[serde(default)]
    description: Option<Value>,
}

#[derive(Deserialize, Default)]
struct HamSurum {
    #[serde(default)]
    name: String,
    #[serde(default)]
    protocol: i32,
}

#[derive(Deserialize, Default)]
struct HamOyuncular {
    #[serde(default)]
    online: i64,
    #[serde(default)]
    max: i64,
}

/// SLP status JSON metnini [`MinecraftSunucuBilgisi`]'ne dönüştürür.
pub fn durum_json_coz(json: &str, gecikme: Duration) -> std::io::Result<MinecraftSunucuBilgisi> {
    let ham: HamDurum = serde_json::from_str(json)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let surum = ham.version.unwrap_or_default();
    let oyuncular = ham.players.unwrap_or_default();
    let motd = motd_duz_metin(ham.description.as_ref());
    Ok(MinecraftSunucuBilgisi {
        surum: if surum.name.is_empty() {
            "bilinmiyor".to_owned()
        } else {
            surum.name
        },
        protokol: surum.protocol,
        cevrimici_oyuncu: oyuncular.online,
        azami_oyuncu: oyuncular.max,
        motd,
        gecikme_ms: gecikme.as_millis() as u64,
    })
}

fn motd_duz_metin(deger: Option<&Value>) -> String {
    match deger {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.trim().to_owned(),
        Some(Value::Object(map)) => {
            let mut parcalar = Vec::new();
            if let Some(Value::String(t)) = map.get("text")
                && !t.is_empty()
            {
                parcalar.push(t.as_str());
            }
            if let Some(Value::Array(ekler)) = map.get("extra") {
                for ek in ekler {
                    if let Some(Value::String(t)) = ek.get("text") {
                        parcalar.push(t.as_str());
                    }
                }
            }
            parcalar.join("").trim().to_owned()
        }
        Some(diger) => diger.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use tokio::net::TcpListener;

    use super::*;

    #[tokio::test]
    async fn yerel_slp_sunucusundan_durum_okur_ve_cevrimdisi_tespit_eder() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let sunucu_gorevi = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            // Handshake + Status Request oku
            let (id1, _) = paket_oku(&mut sock).await.unwrap();
            assert_eq!(id1, 0x00);
            let (id2, _) = paket_oku(&mut sock).await.unwrap();
            assert_eq!(id2, 0x00);

            // Status Response gönder
            let json = r#"{"version":{"name":"1.21.4","protocol":769},"players":{"online":7,"max":40},"description":{"text":"Gözcü Test Sunucusu"}}"#;
            let mut yanit_govde = Vec::new();
            varint_yaz(&mut yanit_govde, PAKET_DURUM);
            varint_yaz(&mut yanit_govde, json.len() as i32);
            yanit_govde.extend_from_slice(json.as_bytes());
            let mut paket = Vec::new();
            varint_yaz(&mut paket, yanit_govde.len() as i32);
            paket.extend_from_slice(&yanit_govde);
            sock.write_all(&paket).await.unwrap();

            // Ping -> Pong yankısı
            if let Ok((id3, ping_govde)) = paket_oku(&mut sock).await
                && id3 == PAKET_PING
            {
                let mut pong_govde = Vec::new();
                varint_yaz(&mut pong_govde, PAKET_PING);
                pong_govde.extend_from_slice(&ping_govde);
                let mut pong = Vec::new();
                varint_yaz(&mut pong, pong_govde.len() as i32);
                pong.extend_from_slice(&pong_govde);
                let _ = sock.write_all(&pong).await;
            }
        });

        let kaynak = MinecraftKaynak::yeni(
            "mc-yerel".into(),
            "127.0.0.1".into(),
            port,
            false,
            false,
            Duration::from_secs(2),
            Arc::new(GercekSlpBaglayici),
        );

        let d1 = kaynak.kontrol().await.unwrap();
        assert_eq!(d1.kod, "cevrimici");
        assert_eq!(d1.sinif, DurumSinifi::Saglikli);
        assert_eq!(
            d1.detaylar.get("oyuncular").map(String::as_str),
            Some("7/40")
        );
        assert_eq!(
            d1.detaylar.get("motd").map(String::as_str),
            Some("Gözcü Test Sunucusu")
        );

        sunucu_gorevi.await.unwrap();

        // Sunucu kapandıktan sonraki kontrol çevrimdışı döner
        let d2 = kaynak.kontrol().await.unwrap();
        assert_eq!(d2.kod, "cevrimdisi");
        assert_eq!(d2.sinif, DurumSinifi::Kritik);
    }
}
