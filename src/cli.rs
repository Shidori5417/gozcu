//! Komut satırı arayüzü (`clap`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Result, bail};
use chrono::Utc;
use clap::{Parser, Subcommand};

use crate::ag::{HttpIstemci, ReqwestHttpIstemci};
use crate::bildirim::BildirimDagitici;
use crate::depo::{Depo, KayitliDurum};
use crate::kaynaklar::{GercekSlpBaglayici, kaynak_olustur, tum_kaynaklari_hazirla};
use crate::tui;
use crate::yapilandirma::Yapilandirma;
use crate::zamanlayici::{self, Motor};

/// Gözcü CLI parametreleri.
#[derive(Debug, Parser)]
#[command(
    name = "gozcu",
    version,
    about = "Periyodik kaynak izleme, durum değişimi tespiti ve bildirim daemon'u"
)]
pub struct Cli {
    /// Yapılandırma dosyası yolu
    #[arg(
        short = 'c',
        long = "config",
        global = true,
        default_value = "gozcu.toml"
    )]
    pub config: PathBuf,

    #[command(subcommand)]
    pub komut: Komut,
}

#[derive(Debug, Subcommand)]
pub enum Komut {
    /// Zamanlayıcıyı başlatır ve durum değişimlerinde bildirim gönderir
    Calistir,
    /// Tek bir kaynağı bir kez kontrol eder ve sonucu yazdırır
    Kontrol {
        /// Yapılandırmadaki kaynak adı
        ad: String,
    },
    /// Tüm kaynakların güncel durumunu tablo olarak listeler
    Durum {
        /// Belirli bir kaynağın durum geçmişini gösterir
        #[arg(long)]
        gecmis: Option<String>,
        /// Geçmiş satır sayısı sınırı
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// Çıktıyı JSON biçiminde verir
        #[arg(long)]
        json: bool,
    },
    /// Yapılandırma dosyasını ve bildirim sırlarını doğrular
    Dogrula,
    /// Etkileşimli ratatui TUI izleme ekranını açar
    Izle,
}

/// CLI komutunu yürütür.
pub async fn calistir_cli(cli: Cli) -> Result<()> {
    match cli.komut {
        Komut::Dogrula => komut_dogrula(&cli.config),
        Komut::Kontrol { ad } => komut_kontrol(&cli.config, &ad).await,
        Komut::Durum {
            gecmis,
            limit,
            json,
        } => komut_durum(&cli.config, gecmis.as_deref(), limit, json),
        Komut::Calistir => komut_calistir(&cli.config).await,
        Komut::Izle => komut_izle(&cli.config).await,
    }
}

fn komut_dogrula(yol: &Path) -> Result<()> {
    let cfg = Yapilandirma::dosyadan_yukle(yol)?;
    let etkin_kaynak = cfg.kaynaklar.iter().filter(|k| k.etkin).count();
    let http: Arc<dyn HttpIstemci> = Arc::new(ReqwestHttpIstemci::yeni()?);
    let dagitici = match BildirimDagitici::yapilandirmadan(&cfg, http) {
        Ok(d) => d,
        Err(e) => bail!("bildirim yapılandırması hatalı: {e}"),
    };
    cfg.bildirim_sirlarini_dogrula()?;

    println!("Yapılandırma geçerli: {}", yol.display());
    println!(
        "Kaynaklar: {} toplam ({} etkin)",
        cfg.kaynaklar.len(),
        etkin_kaynak
    );
    let kanallar = dagitici.etkin_kanallar();
    println!(
        "Bildirim kanalları: {}",
        if kanallar.is_empty() {
            "yok".to_owned()
        } else {
            kanallar.join(", ")
        }
    );
    Ok(())
}

async fn komut_kontrol(yol: &Path, ad: &str) -> Result<()> {
    let cfg = Yapilandirma::dosyadan_yukle(yol)?;
    let kaynak_cfg = cfg
        .kaynaklar
        .iter()
        .find(|k| k.ad == ad)
        .ok_or_else(|| anyhow::anyhow!("yapılandırmada '{ad}' adında kaynak yok"))?;

    let http: Arc<dyn HttpIstemci> = Arc::new(ReqwestHttpIstemci::yeni()?);
    let slp = Arc::new(GercekSlpBaglayici);
    let kaynak = kaynak_olustur(&cfg, kaynak_cfg, http, slp)?;

    match kaynak.kontrol().await {
        Ok(durum) => {
            println!("Kaynak : {} ({})", kaynak.ad(), kaynak.tur());
            println!("Durum  : {} [{}]", durum.etiket, durum.kod);
            println!("Sınıf  : {}", durum.sinif);
            if let Some(ref iz) = durum.parmak_izi {
                println!("İz     : {iz}");
            }
            if !durum.detaylar.is_empty() {
                println!("Detaylar:");
                for (k, v) in &durum.detaylar {
                    println!("  {k}: {v}");
                }
            }
            Ok(())
        }
        Err(err) => bail!("'{ad}' kontrolü başarısız: {err}"),
    }
}

fn komut_durum(yol: &Path, gecmis_kaynak: Option<&str>, limit: usize, json: bool) -> Result<()> {
    let cfg = Yapilandirma::dosyadan_yukle(yol)?;
    let depo = Depo::ac(&cfg.veritabani.yol)?;

    if let Some(kaynak_adi) = gecmis_kaynak {
        let kayitlar = depo.gecmis_listele(Some(kaynak_adi), limit)?;
        if json {
            let liste: Vec<_> = kayitlar
                .iter()
                .map(|g| {
                    serde_json::json!({
                        "zaman": g.zaman.to_rfc3339(),
                        "kaynak": g.kaynak_adi,
                        "onceki": g.onceki_kod,
                        "yeni": g.yeni_kod,
                        "ozet": g.ozet,
                    })
                })
                .collect();
            println!("{}", serde_json::to_string_pretty(&liste)?);
            return Ok(());
        }
        println!("{:<22} {:<16} {:<16} ÖZET", "ZAMAN (UTC)", "ÖNCEKİ", "YENİ");
        for g in kayitlar {
            println!(
                "{:<22} {:<16} {:<16} {}",
                g.zaman.format("%Y-%m-%d %H:%M:%S"),
                g.onceki_kod.as_deref().unwrap_or("-"),
                g.yeni_kod,
                g.ozet
            );
        }
        return Ok(());
    }

    let kayitlar = depo.tum_durumlar()?;
    let satirlari = durum_satirlari_birlestir(&cfg, kayitlar);
    if json {
        println!("{}", serde_json::to_string_pretty(&satirlari)?);
        return Ok(());
    }

    println!(
        "{:<18} {:<15} {:<10} {:<28} {:<20} HATA",
        "AD", "TÜR", "SINIF", "DURUM", "SON KONTROL"
    );
    for s in satirlari {
        println!(
            "{:<18} {:<15} {:<10} {:<28} {:<20} {}",
            kisalt(&s.ad, 18),
            kisalt(&s.tur, 15),
            s.sinif,
            kisalt(&s.etiket, 28),
            s.son_kontrol.as_deref().unwrap_or("-"),
            s.hata_sayaci
        );
    }
    Ok(())
}

#[derive(serde::Serialize)]
struct TabloSatiri {
    ad: String,
    tur: String,
    sinif: String,
    kod: String,
    etiket: String,
    son_kontrol: Option<String>,
    hata_sayaci: u32,
}

fn durum_satirlari_birlestir(
    cfg: &Yapilandirma,
    kayitlilar: Vec<KayitliDurum>,
) -> Vec<TabloSatiri> {
    let mut harita: std::collections::HashMap<String, KayitliDurum> = kayitlilar
        .into_iter()
        .map(|k| (k.kaynak_adi.clone(), k))
        .collect();

    let mut satirlar = Vec::new();
    for k in &cfg.kaynaklar {
        let tur = match &k.tur {
            crate::yapilandirma::KaynakTuruYapilandirma::Domain { .. } => "domain",
            crate::yapilandirma::KaynakTuruYapilandirma::Minecraft { .. } => "minecraft",
            crate::yapilandirma::KaynakTuruYapilandirma::Http { .. } => "http",
            crate::yapilandirma::KaynakTuruYapilandirma::DiscordVanity { .. } => "discord_vanity",
            crate::yapilandirma::KaynakTuruYapilandirma::Tiktok { .. } => "tiktok",
            crate::yapilandirma::KaynakTuruYapilandirma::Ssh { .. } => "ssh",
        };
        if let Some(d) = harita.remove(&k.ad) {
            satirlar.push(TabloSatiri {
                ad: d.kaynak_adi,
                tur: d.tur,
                sinif: d.durum.sinif.as_str().to_owned(),
                kod: d.durum.kod,
                etiket: d.durum.etiket,
                son_kontrol: d
                    .son_kontrol_at
                    .map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string()),
                hata_sayaci: d.hata_sayaci,
            });
        } else {
            satirlar.push(TabloSatiri {
                ad: k.ad.clone(),
                tur: tur.to_owned(),
                sinif: "bilinmiyor".to_owned(),
                kod: "bekliyor".to_owned(),
                etiket: if k.etkin {
                    "Henüz kontrol edilmedi".to_owned()
                } else {
                    "Devre dışı".to_owned()
                },
                son_kontrol: None,
                hata_sayaci: 0,
            });
        }
    }
    satirlar
}

fn kisalt(s: &str, azami: usize) -> String {
    let char_count = s.chars().count();
    if char_count <= azami {
        return s.to_owned();
    }
    let kes: String = s.chars().take(azami.saturating_sub(1)).collect();
    format!("{kes}…")
}

async fn komut_calistir(yol: &Path) -> Result<()> {
    let cfg = Yapilandirma::dosyadan_yukle(yol)?;
    cfg.bildirim_sirlarini_dogrula()?;

    let http: Arc<dyn HttpIstemci> = Arc::new(ReqwestHttpIstemci::yeni()?);
    let slp = Arc::new(GercekSlpBaglayici);
    let kaynaklar = tum_kaynaklari_hazirla(&cfg, Arc::clone(&http), slp)?;
    let dagitici = BildirimDagitici::yapilandirmadan(&cfg, http)?;
    let depo = Depo::ac(&cfg.veritabani.yol)?;

    let motor = Arc::new(Motor::yeni(Arc::new(cfg), kaynaklar, depo, dagitici));
    zamanlayici::calistir(motor).await
}

async fn komut_izle(yol: &Path) -> Result<()> {
    let cfg = Yapilandirma::dosyadan_yukle(yol)?;
    let http: Arc<dyn HttpIstemci> = Arc::new(ReqwestHttpIstemci::yeni()?);
    let slp = Arc::new(GercekSlpBaglayici);
    let kaynaklar = tum_kaynaklari_hazirla(&cfg, Arc::clone(&http), slp)?;
    let dagitici = BildirimDagitici::yapilandirmadan(&cfg, http)
        .unwrap_or_else(|_| BildirimDagitici::kanallardan(&cfg.bildirim.sablon, Vec::new()));
    let depo = Depo::ac(&cfg.veritabani.yol)?;
    let motor = Arc::new(Motor::yeni(Arc::new(cfg), kaynaklar, depo, dagitici));
    let _ = motor.saklama_temizle(Utc::now());
    tui::tui_calistir(motor).await
}
