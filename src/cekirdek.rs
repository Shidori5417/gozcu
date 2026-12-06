//! Çekirdek soyutlamalar: [`Kaynak`] trait'i, karşılaştırılabilir [`Durum`] ve [`Olay`].

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Durumun bildirim rengi, önceliği ve TUI gösterimi açısından genel sınıfı.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DurumSinifi {
    Saglikli,
    Uyari,
    Kritik,
    Bilinmiyor,
}

impl DurumSinifi {
    /// Türkçe kısa etiket.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Saglikli => "saglikli",
            Self::Uyari => "uyari",
            Self::Kritik => "kritik",
            Self::Bilinmiyor => "bilinmiyor",
        }
    }
}

impl fmt::Display for DurumSinifi {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Bir kaynağın tek bir kontrol anındaki karşılaştırılabilir durumu.
///
/// İki `Durum` değerinin eşitliği (`PartialEq`) yalnızca durum geçişi açısından anlamlı
/// alanları (`kod`, `sinif`, `parmak_izi`) karşılaştırır. Gecikme veya anlık oyuncu sayısı
/// gibi bilgilendirici alanlar `detaylar` içinde taşınır ve tek başına gereksiz olay üretmez.
#[derive(Debug, Clone, Eq, Serialize, Deserialize)]
pub struct Durum {
    /// Kısa durum kodu (ör. "aktif", "bosta", "cevrimici", "hata_503").
    pub kod: String,
    /// İnsan tarafından okunabilir kısa açıklama.
    pub etiket: String,
    /// Bildirim önceliği ve renk sınıfı.
    pub sinif: DurumSinifi,
    /// Eşitlik karşılaştırmasına katılan yapısal parmak izi (ör. HTTP içerik hash'i).
    pub parmak_izi: Option<String>,
    /// Şablon yer tutucuları ve TUI için ek alanlar.
    pub detaylar: BTreeMap<String, String>,
}

impl PartialEq for Durum {
    fn eq(&self, other: &Self) -> bool {
        self.kod == other.kod && self.sinif == other.sinif && self.parmak_izi == other.parmak_izi
    }
}

impl Durum {
    /// Yeni bir durum oluşturur.
    pub fn yeni(kod: impl Into<String>, etiket: impl Into<String>, sinif: DurumSinifi) -> Self {
        Self {
            kod: kod.into(),
            etiket: etiket.into(),
            sinif,
            parmak_izi: None,
            detaylar: BTreeMap::new(),
        }
    }

    /// Karşılaştırmaya katılacak yapısal parmak izi ekler.
    pub fn parmak_izi_ile(mut self, iz: impl Into<String>) -> Self {
        self.parmak_izi = Some(iz.into());
        self
    }

    /// Şablon ve TUI için ek bilgi alanı ekler.
    pub fn detay_ekle(mut self, anahtar: impl Into<String>, deger: impl Into<String>) -> Self {
        self.detaylar.insert(anahtar.into(), deger.into());
        self
    }
}

/// Durum değişimi (veya ardışık hata eşiği) sonucunda üretilen olay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Olay {
    pub kaynak_adi: String,
    pub kaynak_turu: String,
    pub onceki_durum: Option<Durum>,
    pub yeni_durum: Durum,
    pub ozet: String,
    pub zaman: DateTime<Utc>,
}

impl Olay {
    /// Önceki ve yeni durumdan okunaklı özetle birlikte yeni bir olay üretir.
    pub fn durum_degisti(
        kaynak_adi: impl Into<String>,
        kaynak_turu: impl Into<String>,
        onceki_durum: Option<Durum>,
        yeni_durum: Durum,
        zaman: DateTime<Utc>,
    ) -> Self {
        let kaynak_adi = kaynak_adi.into();
        let kaynak_turu = kaynak_turu.into();
        let ozet = match &onceki_durum {
            Some(eski) => format!("{} -> {}", eski.etiket, yeni_durum.etiket),
            None => format!("İlk tespit: {}", yeni_durum.etiket),
        };
        Self {
            kaynak_adi,
            kaynak_turu,
            onceki_durum,
            yeni_durum,
            ozet,
            zaman,
        }
    }
}

/// Kontrol sırasında oluşabilecek hatalar.
///
/// Geçici hatalar durumu değiştirmez; yalnızca hata sayacını artırıp backoff uygular.
#[derive(Debug, Error)]
pub enum KaynakHatasi {
    #[error("geçici hata: {mesaj}")]
    Gecici {
        mesaj: String,
        retry_after: Option<Duration>,
    },

    #[error("kalıcı hata: {0}")]
    Kalici(String),
}

impl KaynakHatasi {
    /// Geri çekilme ipucu olmadan geçici hata oluşturur.
    pub fn gecici(mesaj: impl Into<String>) -> Self {
        Self::Gecici {
            mesaj: mesaj.into(),
            retry_after: None,
        }
    }

    /// Sunucunun `Retry-After` süresiyle birlikte geçici hata oluşturur.
    pub fn hiz_siniri(mesaj: impl Into<String>, retry_after: Option<Duration>) -> Self {
        Self::Gecici {
            mesaj: mesaj.into(),
            retry_after,
        }
    }

    /// Kalıcı hata oluşturur.
    pub fn kalici(mesaj: impl Into<String>) -> Self {
        Self::Kalici(mesaj.into())
    }

    /// Hata geçici ise `true` döner.
    pub fn gecici_mi(&self) -> bool {
        matches!(self, Self::Gecici { .. })
    }

    /// Varsa `Retry-After` süresini döner.
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Gecici { retry_after, .. } => *retry_after,
            Self::Kalici(_) => None,
        }
    }
}

/// Tüm izlenebilir kaynakların (domain, minecraft, http, discord_vanity, ...) uyguladığı ana trait.
#[async_trait]
pub trait Kaynak: Send + Sync {
    /// Yapılandırmadaki benzersiz kaynak adı.
    fn ad(&self) -> &str;

    /// Kaynak türü (`domain`, `minecraft`, `http`, `discord_vanity`, `tiktok`, `ssh`).
    fn tur(&self) -> &str;

    /// Kaynağı tek seferlik kontrol eder ve karşılaştırılabilir [`Durum`] döner.
    async fn kontrol(&self) -> Result<Durum, KaynakHatasi>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durum_esitligi_detaylari_yok_sayar() {
        let a = Durum::yeni("cevrimici", "Çevrimiçi", DurumSinifi::Saglikli)
            .parmak_izi_ile("1.21.4")
            .detay_ekle("gecikme_ms", "12");
        let b = Durum::yeni(
            "cevrimici",
            "Çevrimiçi (farklı etiket)",
            DurumSinifi::Saglikli,
        )
        .parmak_izi_ile("1.21.4")
        .detay_ekle("gecikme_ms", "45");
        assert_eq!(a, b);
    }

    #[test]
    fn durum_parmak_izi_veya_kod_degisince_farkli_sayilir() {
        let a = Durum::yeni("erisim_var", "200 OK", DurumSinifi::Saglikli).parmak_izi_ile("h1");
        let b = Durum::yeni("erisim_var", "200 OK", DurumSinifi::Saglikli).parmak_izi_ile("h2");
        let c = Durum::yeni("durum_uyumsuz", "503", DurumSinifi::Kritik).parmak_izi_ile("h1");
        assert_ne!(a, b);
        assert_ne!(a, c);
    }
}
