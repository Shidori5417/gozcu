//! Kaynak başına zamanlama, jitter, hata sayacı, üstel backoff ve durum değişimi motoru.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration as StdDuration;

use anyhow::{Result, anyhow};
use chrono::{DateTime, TimeDelta, Utc};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{Semaphore, watch};
use tokio::task::{Id, JoinSet};
use tokio::time::{MissedTickBehavior, interval, timeout};
use tracing::{debug, info, warn};

use crate::bildirim::BildirimDagitici;
use crate::cekirdek::{Durum, DurumSinifi, Kaynak, Olay};
use crate::depo::{Depo, SaklamaPolitikasi};
use crate::yapilandirma::Yapilandirma;

const KAPANIS_BEKLEME: StdDuration = StdDuration::from_secs(20);
const EN_AZ_ARALIK_SN: i64 = 1;
const AZAMI_SURE_TAVANI: TimeDelta = TimeDelta::days(365);

/// Çalışma zamanında izlenen bir kaynağın yapılandırılmış meta verisi.
pub struct KayitliKaynak {
    pub kaynak: Arc<dyn Kaynak>,
    pub aralik: StdDuration,
    pub onay_sayisi: u32,
}

#[derive(Debug, Default)]
struct BekleyenOnay {
    durum: Option<Durum>,
    sayac: u32,
}

/// Jitter uygulanmış sonraki kontrol süresini hesaplar (`r` değeri `[-1.0, 1.0]` aralığındadır).
pub fn jitterli_sure(taban: StdDuration, jitter_yuzde: u32, r: f64) -> TimeDelta {
    let en_az = TimeDelta::seconds(EN_AZ_ARALIK_SN);
    let gecerli_r = if r.is_finite() {
        r.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    let oran = 1.0 + gecerli_r * f64::from(jitter_yuzde) / 100.0;
    let ms_f64 = taban.as_millis() as f64 * oran;
    if !ms_f64.is_finite() {
        return AZAMI_SURE_TAVANI;
    }
    if ms_f64 <= 0.0 {
        return en_az;
    }
    let yuvarlanmis = ms_f64.round();
    if yuvarlanmis >= i64::MAX as f64 {
        return AZAMI_SURE_TAVANI;
    }
    TimeDelta::try_milliseconds(yuvarlanmis as i64)
        .unwrap_or(AZAMI_SURE_TAVANI)
        .clamp(en_az, AZAMI_SURE_TAVANI)
}

fn zaman_ekle(simdi: DateTime<Utc>, sure: TimeDelta) -> DateTime<Utc> {
    let sinirli = sure.clamp(TimeDelta::seconds(EN_AZ_ARALIK_SN), AZAMI_SURE_TAVANI);
    simdi
        .checked_add_signed(sinirli)
        .unwrap_or(DateTime::<Utc>::MAX_UTC)
}

/// Ardışık hata sayısına göre üstel backoff süresi hesaplar.
pub fn backoff_suresi(
    taban_sn: u64,
    azami_sn: u64,
    hata_sayaci: u32,
    retry_after: Option<StdDuration>,
) -> StdDuration {
    let tavan_sn = azami_sn.max(1);
    let us = hata_sayaci.saturating_sub(1).min(16);
    let carpim = 1u64.checked_shl(us).unwrap_or(u64::MAX);
    let hesaplanan = taban_sn.saturating_mul(carpim).min(tavan_sn).max(1);
    let temel = StdDuration::from_secs(hesaplanan);
    let tavan = StdDuration::from_secs(tavan_sn);
    match retry_after {
        Some(ra) if ra > temel => ra.min(tavan),
        _ => temel,
    }
}

/// Daemon ve TUI tarafından paylaşılan kontrol & durum geçiş motoru.
pub struct Motor {
    pub yapilandirma: Arc<Yapilandirma>,
    pub kaynaklar: HashMap<String, KayitliKaynak>,
    pub depo: Mutex<Depo>,
    pub dagitici: BildirimDagitici,
    bekleyenler: Mutex<HashMap<String, BekleyenOnay>>,
    izinler: Semaphore,
}

impl Motor {
    pub fn yeni(
        yapilandirma: Arc<Yapilandirma>,
        kaynaklar: Vec<KayitliKaynak>,
        depo: Depo,
        dagitici: BildirimDagitici,
    ) -> Self {
        let es_zamanlilik = yapilandirma.genel.es_zamanlilik.max(1);
        let harita = kaynaklar
            .into_iter()
            .map(|k| (k.kaynak.ad().to_owned(), k))
            .collect();
        Self {
            yapilandirma,
            kaynaklar: harita,
            depo: Mutex::new(depo),
            dagitici,
            bekleyenler: Mutex::new(HashMap::new()),
            izinler: Semaphore::new(es_zamanlilik),
        }
    }

    /// Tek bir kaynağı şimdi kontrol eder, durumu SQLite'a yazar ve değişim varsa bildirim yollar.
    pub async fn tek_kontrol(&self, ad: &str, simdi: DateTime<Utc>) -> Result<Option<Olay>> {
        let kayit = self
            .kaynaklar
            .get(ad)
            .ok_or_else(|| anyhow!("kaynak bulunamadı: {ad}"))?;

        let sonuc = kayit.kaynak.kontrol().await;
        let sonuc = match sonuc {
            Ok(yeni_durum) => self.basari_isle(kayit, yeni_durum, simdi),
            Err(hata) => {
                self.hata_isle(kayit, &hata.to_string(), hata.retry_after(), simdi)
                    .await?;
                Ok(None)
            }
        }?;
        for kanal in self.dagitici.etkin_kanallar() {
            // Bound work per check so a recovering channel cannot starve polling.
            for _ in 0..16 {
                let satir = self
                    .depo
                    .lock()
                    .map_err(|_| anyhow!("veritabanı kilidi bozuldu"))?
                    .siradaki_bildirim(ad, kanal)?;
                let Some((id, olay)) = satir else { break };
                if let Err(err) = self.dagitici.kanala_gonder(kanal, &olay).await {
                    if !err.kalici_mi() {
                        warn!(kanal, hata = %err, "bildirim sonraki kontrole ertelendi");
                        break;
                    }
                    // Kalıcı hata (ör. silinmiş webhook için HTTP 404): satırı kuyrukta
                    // bırakmak arkasındaki tüm bildirimleri sonsuza dek bloklardı.
                    warn!(
                        kanal,
                        kaynak = ad,
                        olay = %olay.ozet,
                        hata = %err,
                        "bildirim kalıcı hata nedeniyle kuyruktan atıldı"
                    );
                }
                self.depo
                    .lock()
                    .map_err(|_| anyhow!("veritabanı kilidi bozuldu"))?
                    .bildirimi_tamamla(id)?;
            }
        }
        Ok(sonuc)
    }

    fn basari_isle(
        &self,
        kayit: &KayitliKaynak,
        yeni_durum: Durum,
        simdi: DateTime<Utc>,
    ) -> Result<Option<Olay>> {
        let ad = kayit.kaynak.ad();
        let tur = kayit.kaynak.tur();

        let onceki = {
            let depo = self
                .depo
                .lock()
                .map_err(|_| anyhow!("veritabanı kilidi bozuldu"))?;
            depo.durum_getir(ad)?
        };

        let r = rand::random_range(-1.0..=1.0);
        let sonraki_sure =
            jitterli_sure(kayit.aralik, self.yapilandirma.zamanlayici.jitter_yuzde, r);
        let sonraki_kontrol = zaman_ekle(simdi, sonraki_sure);

        let eski_durum = onceki.as_ref().map(|k| k.durum.clone());
        let degisti_mi = match &eski_durum {
            Some(eski) => *eski != yeni_durum,
            None => true,
        };

        if !degisti_mi {
            // Aynı durum sürerken bekleyen farklı onay sayacını sıfırla ve zamanı güncelle.
            if let Ok(mut b) = self.bekleyenler.lock() {
                b.remove(ad);
            }
            let depo = self
                .depo
                .lock()
                .map_err(|_| anyhow!("veritabanı kilidi bozuldu"))?;
            depo.durum_kaydet(ad, tur, &yeni_durum, simdi, sonraki_kontrol, None)?;
            debug!(kaynak = ad, kod = %yeni_durum.kod, "durum değişmedi");
            return Ok(None);
        }

        // Çift doğrulama (onay_sayisi > 1) istenmişse ardışık aynı yeni durumu say.
        if eski_durum.is_some() && kayit.onay_sayisi > 1 {
            let onay_tamam = {
                let mut bekleyenler = self
                    .bekleyenler
                    .lock()
                    .map_err(|_| anyhow!("bekleyen onay kilidi bozuldu"))?;
                let giris = bekleyenler.entry(ad.to_owned()).or_default();
                if giris.durum.as_ref() == Some(&yeni_durum) {
                    giris.sayac += 1;
                } else {
                    giris.durum = Some(yeni_durum.clone());
                    giris.sayac = 1;
                }
                if giris.sayac >= kayit.onay_sayisi {
                    bekleyenler.remove(ad);
                    true
                } else {
                    false
                }
            };

            if !onay_tamam {
                // Henüz kesinleşmedi: önceki durumu koruyarak sonraki kontrolü erkene çek.
                if let Some(eski) = eski_durum {
                    let kisa_sure = TimeDelta::try_seconds(
                        (kayit.aralik.as_secs().min(30)).max(EN_AZ_ARALIK_SN as u64) as i64,
                    )
                    .unwrap_or(TimeDelta::seconds(30));
                    let depo = self
                        .depo
                        .lock()
                        .map_err(|_| anyhow!("veritabanı kilidi bozuldu"))?;
                    depo.durum_kaydet(ad, tur, &eski, simdi, zaman_ekle(simdi, kisa_sure), None)?;
                }
                debug!(kaynak = ad, "durum değişimi onay bekliyor");
                return Ok(None);
            }
        }

        let olay = Olay::durum_degisti(ad, tur, eski_durum.clone(), yeni_durum.clone(), simdi);
        let bildir_mi = eski_durum.is_some() || self.yapilandirma.bildirim.ilk_tespitte_bildir;
        let kanallar = if bildir_mi {
            self.dagitici.etkin_kanallar()
        } else {
            Vec::new()
        };
        self.depo
            .lock()
            .map_err(|_| anyhow!("veritabanı kilidi bozuldu"))?
            .durum_ve_bildirim_kaydet(
                ad,
                tur,
                &yeni_durum,
                simdi,
                sonraki_kontrol,
                Some((&olay, &kanallar)),
            )?;
        info!(kaynak = ad, ozet = %olay.ozet, bildir = bildir_mi, "durum değişti");
        Ok(Some(olay))
    }

    async fn hata_isle(
        &self,
        kayit: &KayitliKaynak,
        hata_mesaji: &str,
        retry_after: Option<StdDuration>,
        simdi: DateTime<Utc>,
    ) -> Result<()> {
        let ad = kayit.kaynak.ad();
        let tur = kayit.kaynak.tur();

        let onceki = {
            let depo = self
                .depo
                .lock()
                .map_err(|_| anyhow!("veritabanı kilidi bozuldu"))?;
            depo.durum_getir(ad)?
        };
        let yeni_sayac = onceki.as_ref().map_or(1, |k| k.hata_sayaci + 1);
        let onceki_uyari = onceki.as_ref().is_some_and(|k| k.uyari_gonderildi);

        let bekleme = backoff_suresi(
            self.yapilandirma.zamanlayici.backoff_taban_sn,
            self.yapilandirma.zamanlayici.backoff_azami_sn,
            yeni_sayac,
            retry_after,
        );
        let r = rand::random_range(-1.0..=1.0);
        let sonraki_kontrol = zaman_ekle(
            simdi,
            jitterli_sure(bekleme, self.yapilandirma.zamanlayici.jitter_yuzde, r),
        );

        let esik = self.yapilandirma.zamanlayici.ardisik_hata_uyarisi;
        let uyari_tetikle = esik > 0 && yeni_sayac >= esik && !onceki_uyari;

        {
            let depo = self
                .depo
                .lock()
                .map_err(|_| anyhow!("veritabanı kilidi bozuldu"))?;
            depo.hata_kaydet(ad, tur, hata_mesaji, simdi, sonraki_kontrol, uyari_tetikle)?;
        }

        warn!(
            kaynak = ad,
            hata_sayaci = yeni_sayac,
            sonraki_sn = bekleme.as_secs(),
            hata = hata_mesaji,
            "kontrol başarısız, backoff uygulandı"
        );

        if uyari_tetikle {
            let hata_durum = Durum::yeni(
                "kontrol_hatasi",
                format!("Ardışık {yeni_sayac} kontrol hatası"),
                DurumSinifi::Uyari,
            )
            .detay_ekle("hata", hata_mesaji.to_owned())
            .detay_ekle("hata_sayaci", yeni_sayac.to_string());
            let olay = Olay {
                kaynak_adi: ad.to_owned(),
                kaynak_turu: tur.to_owned(),
                onceki_durum: onceki.map(|k| k.durum),
                yeni_durum: hata_durum,
                ozet: format!("Ardışık {yeni_sayac} hata: {hata_mesaji}"),
                zaman: simdi,
            };
            let _ = self.dagitici.olay_gonder(&olay).await;
        }

        Ok(())
    }

    /// Vakti gelen kaynakları döndürür (henüz hiç kontrol edilmeyenler dahil).
    pub fn vakti_gelenler(&self, simdi: DateTime<Utc>) -> Result<Vec<String>> {
        let depo = self
            .depo
            .lock()
            .map_err(|_| anyhow!("veritabanı kilidi bozuldu"))?;
        let kayitlilar = depo.tum_durumlar()?;
        let mut harita: HashMap<String, DateTime<Utc>> = kayitlilar
            .into_iter()
            .map(|k| (k.kaynak_adi, k.sonraki_kontrol_at))
            .collect();

        let mut sonuc = Vec::new();
        for ad in self.kaynaklar.keys() {
            match harita.remove(ad) {
                Some(sonraki) if sonraki > simdi => {}
                _ => sonuc.push(ad.clone()),
            }
        }
        sonuc.sort();
        Ok(sonuc)
    }

    /// Saklama politikasına göre eski geçmiş kayıtlarını temizler.
    pub fn saklama_temizle(&self, simdi: DateTime<Utc>) -> Result<usize> {
        let depo = self
            .depo
            .lock()
            .map_err(|_| anyhow!("veritabanı kilidi bozuldu"))?;
        let politika = SaklamaPolitikasi {
            gun: self.yapilandirma.veritabani.saklama_gun,
            azami_kayit: self.yapilandirma.veritabani.azami_kayit,
        };
        depo.saklama_temizle(politika, simdi)
    }
}

/// Daemon zamanlayıcı döngüsünü `SIGTERM`/`SIGINT` gelene kadar çalıştırır.
pub async fn calistir(motor: Arc<Motor>) -> Result<()> {
    let mut sigterm = signal(SignalKind::terminate())?;
    let mut sigint = signal(SignalKind::interrupt())?;
    let (dur_tx, mut dur_rx) = watch::channel(false);

    let kanallar = motor.dagitici.etkin_kanallar();
    info!(
        kaynak_sayisi = motor.kaynaklar.len(),
        kanallar = if kanallar.is_empty() {
            "yok".to_owned()
        } else {
            kanallar.join(", ")
        },
        es_zamanlilik = motor.yapilandirma.genel.es_zamanlilik,
        "gözcü daemon başlatıldı"
    );

    if let Ok(silinen) = motor.saklama_temizle(Utc::now())
        && silinen > 0
    {
        info!(silinen, "eski durum geçmişi kayıtları temizlendi");
    }

    let tarama_adimi =
        StdDuration::from_secs(motor.yapilandirma.zamanlayici.tarama_adimi_sn.max(1));
    let mut ticker = interval(tarama_adimi);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);

    let mut temizlik_ticker = interval(StdDuration::from_secs(3600));
    temizlik_ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);

    let mut gorevler: JoinSet<Result<()>> = JoinSet::new();
    let mut calisanlar: HashMap<Id, String> = HashMap::new();

    loop {
        tokio::select! {
            _ = ticker.tick() => {
                if *dur_rx.borrow() {
                    break;
                }
                vakti_gelenleri_dagit(&motor, &mut gorevler, &mut calisanlar);
            }
            _ = temizlik_ticker.tick() => {
                let _ = motor.saklama_temizle(Utc::now());
            }
            Some(tamam) = gorevler.join_next_with_id(), if !gorevler.is_empty() => {
                gorev_topla(tamam, &mut calisanlar);
            }
            _ = sigterm.recv() => {
                info!("SIGTERM alındı, kapatılıyor");
                let _ = dur_tx.send(true);
                break;
            }
            _ = sigint.recv() => {
                info!("SIGINT alındı, kapatılıyor");
                let _ = dur_tx.send(true);
                break;
            }
            _ = dur_rx.changed() => {
                if *dur_rx.borrow() {
                    break;
                }
            }
        }
    }

    motor.izinler.close();
    let _ = timeout(KAPANIS_BEKLEME, async {
        while let Some(tamam) = gorevler.join_next_with_id().await {
            gorev_topla(tamam, &mut calisanlar);
        }
    })
    .await;
    if !gorevler.is_empty() {
        warn!(
            kalan = gorevler.len(),
            "zamanında bitmeyen kontroller iptal edildi"
        );
        gorevler.abort_all();
    }
    info!("gözcü daemon durdu");
    Ok(())
}

fn vakti_gelenleri_dagit(
    motor: &Arc<Motor>,
    gorevler: &mut JoinSet<Result<()>>,
    calisanlar: &mut HashMap<Id, String>,
) {
    let adaylar = match motor.vakti_gelenler(Utc::now()) {
        Ok(list) => list,
        Err(e) => {
            warn!(hata = %e, "vakti gelen kaynaklar okunamadı");
            return;
        }
    };
    let mesguller: HashSet<String> = calisanlar.values().cloned().collect();
    for ad in adaylar {
        if mesguller.contains(&ad) {
            continue;
        }
        let motor_klon = Arc::clone(motor);
        let ad_klon = ad.clone();
        let handle = gorevler.spawn(async move {
            let Ok(_izin) = motor_klon.izinler.acquire().await else {
                return Ok(());
            };
            motor_klon
                .tek_kontrol(&ad_klon, Utc::now())
                .await
                .map(|_| ())
        });
        calisanlar.insert(handle.id(), ad);
    }
}

fn gorev_topla(
    tamam: Result<(Id, Result<()>), tokio::task::JoinError>,
    calisanlar: &mut HashMap<Id, String>,
) {
    let (id, sonuc) = match tamam {
        Ok((id, sonuc)) => (id, sonuc),
        Err(e) => (e.id(), Err(anyhow!("görev çöktü: {e}"))),
    };
    let ad = calisanlar.remove(&id).unwrap_or_default();
    if let Err(err) = sonuc {
        warn!(kaynak = %ad, hata = %err, "zamanlayıcı görevi başarısız");
    }
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use tempfile::tempdir;

    use super::*;
    use crate::bildirim::BildirimKanali;
    use crate::cekirdek::KaynakHatasi;

    struct SahteKaynak {
        ad: String,
        sonuclar: Mutex<Vec<Result<Durum, KaynakHatasi>>>,
    }

    #[async_trait]
    impl Kaynak for SahteKaynak {
        fn ad(&self) -> &str {
            &self.ad
        }
        fn tur(&self) -> &str {
            "test"
        }
        async fn kontrol(&self) -> Result<Durum, KaynakHatasi> {
            let mut q = self.sonuclar.lock().unwrap();
            q.remove(0)
        }
    }

    struct SahteBildirim {
        gonderilenler: Arc<Mutex<Vec<String>>>,
        gecis_basarisiz: std::sync::atomic::AtomicBool,
    }

    #[async_trait]
    impl BildirimKanali for SahteBildirim {
        fn ad(&self) -> &'static str {
            "sahte"
        }
        async fn gonder(
            &self,
            mesaj: &crate::bildirim::BildirimMesaji,
        ) -> Result<(), crate::bildirim::BildirimHatasi> {
            if mesaj.govde.contains("BOŞTA")
                && self
                    .gecis_basarisiz
                    .swap(false, std::sync::atomic::Ordering::Relaxed)
            {
                return Err(crate::bildirim::BildirimHatasi::Tasima {
                    kanal: "sahte",
                    mesaj: "geçici test hatası".into(),
                });
            }
            self.gonderilenler.lock().unwrap().push(mesaj.govde.clone());
            Ok(())
        }
    }

    #[test]
    fn jitter_ve_backoff_sinirlara_uyar() {
        let j_alt = jitterli_sure(StdDuration::from_secs(100), 10, -1.0);
        let j_ust = jitterli_sure(StdDuration::from_secs(100), 10, 1.0);
        assert_eq!(j_alt.num_seconds(), 90);
        assert_eq!(j_ust.num_seconds(), 110);

        assert_eq!(backoff_suresi(10, 60, 1, None), StdDuration::from_secs(10));
        assert_eq!(backoff_suresi(10, 60, 2, None), StdDuration::from_secs(20));
        assert_eq!(backoff_suresi(10, 60, 3, None), StdDuration::from_secs(40));
        assert_eq!(backoff_suresi(10, 60, 4, None), StdDuration::from_secs(60));
    }

    #[test]
    fn cok_buyuk_retry_after_tavanda_kalir_ve_panik_yapmaz() {
        assert_eq!(
            backoff_suresi(10, 600, 1, Some(StdDuration::from_secs(30))),
            StdDuration::from_secs(30)
        );
        assert_eq!(
            backoff_suresi(10, 600, 1, Some(StdDuration::from_secs(999_999_999_999))),
            StdDuration::from_secs(600)
        );
        assert_eq!(
            backoff_suresi(10, 600, 1, Some(StdDuration::MAX)),
            StdDuration::from_secs(600)
        );

        let dev_sure = jitterli_sure(StdDuration::MAX, 90, 1.0);
        assert_eq!(dev_sure, AZAMI_SURE_TAVANI);

        let t0 = Utc::now();
        assert_eq!(zaman_ekle(t0, TimeDelta::MAX), t0 + AZAMI_SURE_TAVANI);
        assert_eq!(
            zaman_ekle(DateTime::<Utc>::MAX_UTC, TimeDelta::seconds(60)),
            DateTime::<Utc>::MAX_UTC
        );
    }

    #[tokio::test]
    async fn motor_dev_retry_after_hatasinda_tavanda_kalir() {
        let dir = tempdir().unwrap();
        let depo = Depo::ac(&dir.path().join("gozcu.db")).unwrap();
        let dagitici = BildirimDagitici::kanallardan("{kaynak}", vec![]);
        let mut cfg = Yapilandirma::default();
        cfg.zamanlayici.backoff_taban_sn = 15;
        cfg.zamanlayici.backoff_azami_sn = 120;
        cfg.zamanlayici.jitter_yuzde = 10;

        let kaynak = Arc::new(SahteKaynak {
            ad: "api".to_owned(),
            sonuclar: Mutex::new(vec![Err(KaynakHatasi::hiz_siniri(
                "429",
                Some(StdDuration::from_secs(u64::MAX)),
            ))]),
        });
        let motor = Motor::yeni(
            Arc::new(cfg),
            vec![KayitliKaynak {
                kaynak,
                aralik: StdDuration::from_secs(30),
                onay_sayisi: 1,
            }],
            depo,
            dagitici,
        );

        let t0 = Utc::now();
        motor.tek_kontrol("api", t0).await.unwrap();
        let kayit = motor
            .depo
            .lock()
            .unwrap()
            .durum_getir("api")
            .unwrap()
            .unwrap();
        let fark = kayit.sonraki_kontrol_at - t0;
        assert!(fark >= TimeDelta::seconds(108));
        assert!(fark <= TimeDelta::seconds(132));
    }

    #[tokio::test]
    async fn durum_degisimi_onay_ve_hata_sayaci_calisir() {
        let dir = tempdir().unwrap();
        let depo = Depo::ac(&dir.path().join("gozcu.db")).unwrap();
        let gonderilenler = Arc::new(Mutex::new(Vec::new()));
        let dagitici = BildirimDagitici::kanallardan(
            "{kaynak}: {onceki} -> {yeni}",
            vec![(
                None,
                Box::new(SahteBildirim {
                    gonderilenler: gonderilenler.clone(),
                    gecis_basarisiz: std::sync::atomic::AtomicBool::new(true),
                }),
            )],
        );
        let mut cfg = Yapilandirma::default();
        cfg.zamanlayici.ardisik_hata_uyarisi = 2;

        let d_ok = Durum::yeni("ok", "Çalışıyor", DurumSinifi::Saglikli);
        let d_fail = Durum::yeni("bosta", "BOŞTA", DurumSinifi::Kritik);

        let kaynak = Arc::new(SahteKaynak {
            ad: "hedef".to_owned(),
            sonuclar: Mutex::new(vec![
                Ok(d_ok.clone()),
                Err(KaynakHatasi::gecici("timeout 1")),
                Err(KaynakHatasi::gecici("timeout 2")),
                Ok(d_fail.clone()),
                Ok(d_fail.clone()),
                Ok(d_fail.clone()),
                Ok(d_fail),
            ]),
        });

        let motor = Motor::yeni(
            Arc::new(cfg),
            vec![KayitliKaynak {
                kaynak,
                aralik: StdDuration::from_secs(30),
                onay_sayisi: 2,
            }],
            depo,
            dagitici,
        );

        let t0 = Utc::now();
        // 1. İlk tespit (ilk_tespitte_bildir = false -> bildirim yok, kayıt var)
        assert!(motor.tek_kontrol("hedef", t0).await.unwrap().is_some());
        assert_eq!(gonderilenler.lock().unwrap().len(), 0);

        // 2. Birinci hata -> hata_sayaci = 1, uyarı yok
        assert!(motor.tek_kontrol("hedef", t0).await.unwrap().is_none());
        assert_eq!(gonderilenler.lock().unwrap().len(), 0);

        // 3. İkinci ardışık hata -> eşik = 2 -> uyarı bildirimi gider, durum hâlâ "ok"
        assert!(motor.tek_kontrol("hedef", t0).await.unwrap().is_none());
        assert_eq!(gonderilenler.lock().unwrap().len(), 1);
        {
            let d = motor
                .depo
                .lock()
                .unwrap()
                .durum_getir("hedef")
                .unwrap()
                .unwrap();
            assert_eq!(d.durum.kod, "ok");
            assert_eq!(d.hata_sayaci, 2);
        }

        // 4. İlk "BOŞTA" gözlemi -> onay_sayisi=2 olduğu için henüz geçiş yok
        assert!(motor.tek_kontrol("hedef", t0).await.unwrap().is_none());
        assert_eq!(gonderilenler.lock().unwrap().len(), 1);

        // 5. Geçiş kesinleşir, kanalın ilk gönderimi başarısız olur.
        assert!(motor.tek_kontrol("hedef", t0).await.unwrap().is_some());
        assert_eq!(gonderilenler.lock().unwrap().len(), 1);

        // 6. Durum değişmese de kuyruktaki bildirim yeniden gider.
        assert!(motor.tek_kontrol("hedef", t0).await.unwrap().is_none());
        assert_eq!(gonderilenler.lock().unwrap().len(), 2);

        // 7. Başarılı gönderimden sonra aynı bildirim tekrarlanmaz.
        assert!(motor.tek_kontrol("hedef", t0).await.unwrap().is_none());
        let mesajlar = gonderilenler.lock().unwrap().clone();
        assert_eq!(mesajlar.len(), 2);
        assert_eq!(mesajlar[1], "hedef: Çalışıyor -> BOŞTA");
    }

    /// "ESKI" içeren bildirimlere `ilk_hata` ile yanıt veren, diğerlerini başarıyla ileten kanal.
    struct HataliKanal {
        gonderilenler: Arc<Mutex<Vec<String>>>,
        hata: fn() -> crate::bildirim::BildirimHatasi,
        hata_sayisi: std::sync::atomic::AtomicU32,
        en_cok_hata: u32,
    }

    #[async_trait]
    impl BildirimKanali for HataliKanal {
        fn ad(&self) -> &'static str {
            "sahte"
        }
        async fn gonder(
            &self,
            mesaj: &crate::bildirim::BildirimMesaji,
        ) -> Result<(), crate::bildirim::BildirimHatasi> {
            use std::sync::atomic::Ordering::Relaxed;
            if mesaj.govde.contains("ESKI")
                && self.hata_sayisi.fetch_add(1, Relaxed) < self.en_cok_hata
            {
                return Err((self.hata)());
            }
            self.gonderilenler.lock().unwrap().push(mesaj.govde.clone());
            Ok(())
        }
    }

    /// Kuyruğa sırayla "ESKI" ve "YENI" etiketli iki olay koyup yalnızca `tek_kontrol` ile boşaltır.
    fn kuyruklu_motor(
        hata: fn() -> crate::bildirim::BildirimHatasi,
        en_cok_hata: u32,
    ) -> (Motor, Arc<Mutex<Vec<String>>>, tempfile::TempDir) {
        let dir = tempdir().unwrap();
        let depo = Depo::ac(&dir.path().join("gozcu.db")).unwrap();
        let gonderilenler = Arc::new(Mutex::new(Vec::new()));
        let dagitici = BildirimDagitici::kanallardan(
            "{yeni}",
            vec![(
                None,
                Box::new(HataliKanal {
                    gonderilenler: gonderilenler.clone(),
                    hata,
                    hata_sayisi: std::sync::atomic::AtomicU32::new(0),
                    en_cok_hata,
                }),
            )],
        );
        let t0 = Utc::now();
        let d_eski = Durum::yeni("eski", "ESKI", DurumSinifi::Kritik);
        let d_yeni = Durum::yeni("yeni", "YENI", DurumSinifi::Saglikli);
        for durum in [&d_eski, &d_yeni] {
            let olay = Olay::durum_degisti("hedef", "test", None, durum.clone(), t0);
            depo.durum_ve_bildirim_kaydet(
                "hedef",
                "test",
                durum,
                t0,
                t0,
                Some((&olay, &["sahte"])),
            )
            .unwrap();
        }
        // Kayıtlı son durum "YENI"; kaynak aynı durumu döndürür, yalnızca kuyruk boşalır.
        let kaynak = Arc::new(SahteKaynak {
            ad: "hedef".to_owned(),
            sonuclar: Mutex::new(vec![Ok(d_yeni.clone()), Ok(d_yeni.clone()), Ok(d_yeni)]),
        });
        let motor = Motor::yeni(
            Arc::new(Yapilandirma::default()),
            vec![KayitliKaynak {
                kaynak,
                aralik: StdDuration::from_secs(30),
                onay_sayisi: 1,
            }],
            depo,
            dagitici,
        );
        (motor, gonderilenler, dir)
    }

    fn kuyruk_uzunlugu(motor: &Motor) -> i64 {
        motor
            .depo
            .lock()
            .unwrap()
            .bekleyen_bildirim_sayisi()
            .unwrap()
    }

    #[tokio::test]
    async fn kalici_hata_kuyrugun_basini_bloklamaz() {
        // Silinmiş webhook: baştaki "ESKI" satırı HTTP 404 alır, sonraki olay yine de gider.
        let (motor, gonderilenler, _dir) = kuyruklu_motor(
            || crate::bildirim::BildirimHatasi::HttpDurum {
                kanal: "sahte",
                durum: 404,
            },
            u32::MAX,
        );
        assert_eq!(kuyruk_uzunlugu(&motor), 2);
        motor.tek_kontrol("hedef", Utc::now()).await.unwrap();
        assert_eq!(*gonderilenler.lock().unwrap(), vec!["YENI".to_owned()]);
        assert_eq!(kuyruk_uzunlugu(&motor), 0, "kalıcı hatalı satır atılmalı");
    }

    #[tokio::test]
    async fn gecici_hata_satiri_korur_ve_sirayi_bozmaz() {
        // Geçici hata (HTTP 503): ilk denemede kuyruk durur, ikinci kontrolde sırayla gider.
        let (motor, gonderilenler, _dir) = kuyruklu_motor(
            || crate::bildirim::BildirimHatasi::HttpDurum {
                kanal: "sahte",
                durum: 503,
            },
            1,
        );
        motor.tek_kontrol("hedef", Utc::now()).await.unwrap();
        assert!(gonderilenler.lock().unwrap().is_empty());
        assert_eq!(kuyruk_uzunlugu(&motor), 2, "geçici hatada satır korunmalı");

        motor.tek_kontrol("hedef", Utc::now()).await.unwrap();
        assert_eq!(
            *gonderilenler.lock().unwrap(),
            vec!["ESKI".to_owned(), "YENI".to_owned()]
        );
        assert_eq!(kuyruk_uzunlugu(&motor), 0);
    }
}
