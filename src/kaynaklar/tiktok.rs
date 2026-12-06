//! TikTok canlı yayın tespit kaynağı (iskelet + TODO).
//!
//! Referans proje (`canli-bekci`):
//! Çok katmanlı tespit zinciri:
//! 1. `api-live/user/room` + `webcast/room/info` HTTP API sorguları (cookie / room_id ile)
//! 2. Kanal sayfası HTML içindeki `SIGI_STATE` / `roomId` ayrıştırması
//! 3. Son çare yedek olarak `yt-dlp --dump-json` çıktısı

use async_trait::async_trait;

use crate::cekirdek::{Durum, DurumSinifi, Kaynak, KaynakHatasi};

/// TikTok canlı yayın durumunu izlemek için iskelet kaynak.
pub struct TiktokKaynak {
    ad: String,
    kullanici: String,
}

impl TiktokKaynak {
    pub fn yeni(ad: String, kullanici: String) -> Self {
        Self { ad, kullanici }
    }
}

#[async_trait]
impl Kaynak for TiktokKaynak {
    fn ad(&self) -> &str {
        &self.ad
    }

    fn tur(&self) -> &str {
        "tiktok"
    }

    async fn kontrol(&self) -> Result<Durum, KaynakHatasi> {
        // TODO(tiktok): `canli-bekci` projesindeki `detector` zincirini (`HttpIstemci` üzerinden)
        // buraya taşı:
        //   1) `https://www.tiktok.com/@{kullanici}/live` HTML yanıtından `room_id` ve yayın durumunu çöz
        //   2) `webcast/room/info` API ile `status == 2` (canlı) doğrulaması yap
        //   3) Canlı ise `Durum::yeni("canli", ...)` ve yayın başlığını `detaylar`a ekle,
        //      değilse `Durum::yeni("cevrimdisi", ...)` döndür.
        Ok(Durum::yeni(
            "iskelet_uygulanmadi",
            format!("@{} (TikTok dedektörü henüz iskelet)", self.kullanici),
            DurumSinifi::Bilinmiyor,
        )
        .detay_ekle("kullanici", &self.kullanici))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn tiktok_iskeleti_durum_doner() {
        let k = TiktokKaynak::yeni("yayin".into(), "ornek".into());
        let d = k.kontrol().await.unwrap();
        assert_eq!(d.kod, "iskelet_uygulanmadi");
        assert_eq!(d.sinif, DurumSinifi::Bilinmiyor);
    }
}
