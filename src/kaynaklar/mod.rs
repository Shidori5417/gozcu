//! Yerleşik kaynaklar ve yapılandırmadan [`Kaynak`] üretme fabrikası.

pub mod discord_vanity;
pub mod domain;
pub mod http;
pub mod minecraft;
pub mod ssh;
pub mod tiktok;

use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;

use crate::ag::HttpIstemci;
use crate::cekirdek::Kaynak;
use crate::yapilandirma::{KaynakTuruYapilandirma, KaynakYapilandirma, Yapilandirma};
use crate::zamanlayici::KayitliKaynak;

pub use discord_vanity::DiscordVanityKaynak;
pub use domain::DomainKaynak;
pub use http::HttpKaynak;
pub use minecraft::{GercekSlpBaglayici, MinecraftKaynak, SlpBaglayici};
pub use ssh::SshKaynak;
pub use tiktok::TiktokKaynak;

/// Tek bir kaynak yapılandırmasından [`Kaynak`] örneği üretir.
pub fn kaynak_olustur(
    genel: &Yapilandirma,
    cfg: &KaynakYapilandirma,
    http: Arc<dyn HttpIstemci>,
    slp: Arc<dyn SlpBaglayici>,
) -> Result<Arc<dyn Kaynak>> {
    let zaman_asimi = Duration::from_millis(genel.genel.istek_zaman_asimi_ms);
    let ad = cfg.ad.clone();

    let kaynak: Arc<dyn Kaynak> = match &cfg.tur {
        KaynakTuruYapilandirma::Domain {
            domain,
            bitis_uyari_gun,
            rdap_sunucusu,
            bootstrap_url,
        } => Arc::new(DomainKaynak::yeni(
            ad,
            domain,
            *bitis_uyari_gun,
            rdap_sunucusu.clone(),
            bootstrap_url.clone(),
            genel.genel.rdap_onbellek_yolu.clone(),
            zaman_asimi,
            http,
        )?),
        KaynakTuruYapilandirma::Minecraft {
            adres,
            port,
            srv_cozumle,
            oyuncu_degisimi_bildir,
        } => Arc::new(MinecraftKaynak::yeni(
            ad,
            adres.clone(),
            *port,
            *srv_cozumle,
            *oyuncu_degisimi_bildir,
            zaman_asimi,
            slp,
        )),
        KaynakTuruYapilandirma::Http {
            url,
            metod,
            beklenen_durumlar,
            icerik_izle,
            icerik_deseni,
        } => Arc::new(HttpKaynak::yeni(
            ad,
            url.clone(),
            metod,
            beklenen_durumlar.clone(),
            *icerik_izle,
            icerik_deseni.as_deref(),
            zaman_asimi,
            http,
        )?),
        KaynakTuruYapilandirma::DiscordVanity { kod, api_taban_url } => {
            Arc::new(DiscordVanityKaynak::yeni(
                ad,
                kod.clone(),
                api_taban_url.clone(),
                zaman_asimi,
                http,
            ))
        }
        KaynakTuruYapilandirma::Tiktok { kullanici } => {
            Arc::new(TiktokKaynak::yeni(ad, kullanici.clone()))
        }
        KaynakTuruYapilandirma::Ssh {
            host,
            port,
            kullanici,
            servisler,
        } => Arc::new(SshKaynak::yeni(
            ad,
            host.clone(),
            *port,
            kullanici.clone(),
            servisler.clone(),
        )),
    };

    Ok(kaynak)
}

/// Yapılandırmadaki tüm etkin kaynakları zamanlayıcı için hazırlar.
pub fn tum_kaynaklari_hazirla(
    cfg: &Yapilandirma,
    http: Arc<dyn HttpIstemci>,
    slp: Arc<dyn SlpBaglayici>,
) -> Result<Vec<KayitliKaynak>> {
    let mut liste = Vec::new();
    for k in &cfg.kaynaklar {
        if !k.etkin {
            continue;
        }
        let aralik = Duration::from_secs(
            k.aralik_sn
                .unwrap_or(cfg.zamanlayici.varsayilan_aralik_sn),
        );
        let kaynak = kaynak_olustur(cfg, k, Arc::clone(&http), Arc::clone(&slp))?;
        liste.push(KayitliKaynak {
            kaynak,
            aralik,
            onay_sayisi: k.onay_sayisi,
        });
    }
    Ok(liste)
}
