//! SQLite kalıcılık katmanı: son durumlar, durum geçiş geçmişi ve saklama (retention) politikası.
//!
//! WAL modu açıktır; böylece `gozcu calistir` çalışırken `gozcu durum` veya `gozcu izle`
//! aynı veritabanını kilitlemeden okuyabilir.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration as StdDuration;

use anyhow::{Context, Result};
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, params};

use crate::cekirdek::{Durum, DurumSinifi, Olay};

const MESGUL_ZAMAN_ASIMI: StdDuration = StdDuration::from_secs(5);

const MIGRASYONLAR: &[&str] = &[
    r#"
CREATE TABLE kaynak_durumlari (
    kaynak_adi          TEXT PRIMARY KEY,
    tur                 TEXT NOT NULL,
    kod                 TEXT NOT NULL,
    etiket              TEXT NOT NULL,
    sinif               TEXT NOT NULL,
    parmak_izi          TEXT,
    detaylar_json       TEXT NOT NULL,
    son_kontrol_at      TEXT,
    sonraki_kontrol_at  TEXT NOT NULL,
    hata_sayaci         INTEGER NOT NULL DEFAULT 0,
    son_hata            TEXT,
    uyari_gonderildi    INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE durum_gecmisi (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    kaynak_adi      TEXT NOT NULL,
    tur             TEXT NOT NULL,
    zaman           TEXT NOT NULL,
    onceki_kod      TEXT,
    yeni_kod        TEXT NOT NULL,
    onceki_etiket   TEXT,
    yeni_etiket     TEXT NOT NULL,
    ozet            TEXT NOT NULL,
    detaylar_json   TEXT NOT NULL
);

CREATE INDEX idx_gecmis_kaynak_zaman ON durum_gecmisi(kaynak_adi, id DESC);
CREATE INDEX idx_gecmis_zaman ON durum_gecmisi(zaman);
"#,
    r#"
CREATE TABLE bildirim_kuyrugu (
    id INTEGER PRIMARY KEY,
    kaynak TEXT NOT NULL,
    kanal TEXT NOT NULL,
    olay_json TEXT NOT NULL
);
CREATE INDEX idx_bildirim_kaynak ON bildirim_kuyrugu(kaynak, kanal, id);
"#,
];

/// Veritabanından okunan bir kaynağın güncel kayıtlı durumu.
#[derive(Debug, Clone)]
pub struct KayitliDurum {
    pub kaynak_adi: String,
    pub tur: String,
    pub durum: Durum,
    pub son_kontrol_at: Option<DateTime<Utc>>,
    pub sonraki_kontrol_at: DateTime<Utc>,
    pub hata_sayaci: u32,
    pub son_hata: Option<String>,
    pub uyari_gonderildi: bool,
}

/// Veritabanından okunan bir durum geçiş kaydı.
#[derive(Debug, Clone)]
pub struct GecmisKaydi {
    pub id: i64,
    pub kaynak_adi: String,
    pub tur: String,
    pub zaman: DateTime<Utc>,
    pub onceki_kod: Option<String>,
    pub yeni_kod: String,
    pub onceki_etiket: Option<String>,
    pub yeni_etiket: String,
    pub ozet: String,
    pub detaylar: BTreeMap<String, String>,
}

/// Saklama (retention) kuralları. `0` değeri ilgili sınırı devre dışı bırakır.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SaklamaPolitikasi {
    pub gun: u64,
    pub azami_kayit: u64,
}

impl Default for SaklamaPolitikasi {
    fn default() -> Self {
        Self {
            gun: 30,
            azami_kayit: 50_000,
        }
    }
}

/// Eşzamanlı CLI + daemon erişimi için WAL modlu SQLite deposu.
pub struct Depo {
    conn: Connection,
}

fn zaman_bicimle(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn zaman_coz(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or(DateTime::<Utc>::UNIX_EPOCH)
}

fn sinif_coz(s: &str) -> DurumSinifi {
    match s {
        "saglikli" => DurumSinifi::Saglikli,
        "uyari" => DurumSinifi::Uyari,
        "kritik" => DurumSinifi::Kritik,
        _ => DurumSinifi::Bilinmiyor,
    }
}

impl Depo {
    /// Veritabanını açar (gerekirse klasörü oluşturur), WAL modunu ve şema göçlerini uygular.
    pub fn ac(yol: &Path) -> Result<Self> {
        if let Some(ebeveyn) = yol.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(ebeveyn).with_context(|| {
                format!("veritabanı klasörü oluşturulamadı: {}", ebeveyn.display())
            })?;
        }
        let mut conn = Connection::open(yol)
            .with_context(|| format!("SQLite veritabanı açılamadı: {}", yol.display()))?;
        conn.busy_timeout(MESGUL_ZAMAN_ASIMI)?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get::<_, String>(0))
            .context("WAL modu etkinleştirilemedi")?;
        migrasyon_uygula(&mut conn)?;
        Ok(Self { conn })
    }

    /// Tek bir kaynağın kayıtlı son durumunu okur.
    pub fn durum_getir(&self, kaynak_adi: &str) -> Result<Option<KayitliDurum>> {
        let mut stmt = self.conn.prepare(
            "SELECT kaynak_adi, tur, kod, etiket, sinif, parmak_izi, detaylar_json,
                    son_kontrol_at, sonraki_kontrol_at, hata_sayaci, son_hata, uyari_gonderildi
             FROM kaynak_durumlari WHERE kaynak_adi = ?1",
        )?;
        stmt.query_row(params![kaynak_adi], satirdan_kayitli_durum)
            .optional()
            .map_err(Into::into)
    }

    /// Tüm kaynakların kayıtlı durumlarını ada göre sıralı döndürür.
    pub fn tum_durumlar(&self) -> Result<Vec<KayitliDurum>> {
        let mut stmt = self.conn.prepare(
            "SELECT kaynak_adi, tur, kod, etiket, sinif, parmak_izi, detaylar_json,
                    son_kontrol_at, sonraki_kontrol_at, hata_sayaci, son_hata, uyari_gonderildi
             FROM kaynak_durumlari ORDER BY kaynak_adi ASC",
        )?;
        let rows = stmt.query_map([], satirdan_kayitli_durum)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub(crate) fn siradaki_bildirim(
        &self,
        kaynak: &str,
        kanal: &str,
    ) -> Result<Option<(i64, Olay)>> {
        let satir: Option<(i64, String)> = self.conn.query_row(
            "SELECT id, olay_json FROM bildirim_kuyrugu WHERE kaynak=?1 AND kanal=?2 ORDER BY id LIMIT 1",
            params![kaynak, kanal], |r| Ok((r.get(0)?, r.get(1)?))
        ).optional()?;
        satir
            .map(|(id, json)| Ok((id, serde_json::from_str(&json)?)))
            .transpose()
    }

    #[cfg(test)]
    pub(crate) fn bekleyen_bildirim_sayisi(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT COUNT(*) FROM bildirim_kuyrugu", [], |r| r.get(0))?)
    }

    pub(crate) fn bildirimi_tamamla(&self, id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM bildirim_kuyrugu WHERE id=?1", [id])?;
        Ok(())
    }

    /// Başarılı kontrol sonucunu kaydeder; geçmişe geçiş yazılmışsa `Olay` bilgisini de saklar.
    pub fn durum_kaydet(
        &self,
        kaynak_adi: &str,
        tur: &str,
        durum: &Durum,
        simdi: DateTime<Utc>,
        sonraki_kontrol: DateTime<Utc>,
        olay: Option<&Olay>,
    ) -> Result<()> {
        self.durum_ve_bildirim_kaydet(
            kaynak_adi,
            tur,
            durum,
            simdi,
            sonraki_kontrol,
            olay.map(|o| (o, &[][..])),
        )
    }

    pub(crate) fn durum_ve_bildirim_kaydet(
        &self,
        kaynak_adi: &str,
        tur: &str,
        durum: &Durum,
        simdi: DateTime<Utc>,
        sonraki_kontrol: DateTime<Utc>,
        bildirim: Option<(&Olay, &[&str])>,
    ) -> Result<()> {
        let detaylar_json = serde_json::to_string(&durum.detaylar)?;
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO kaynak_durumlari (
                kaynak_adi, tur, kod, etiket, sinif, parmak_izi, detaylar_json,
                son_kontrol_at, sonraki_kontrol_at, hata_sayaci, son_hata, uyari_gonderildi
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, NULL, 0)
             ON CONFLICT(kaynak_adi) DO UPDATE SET
                tur = excluded.tur,
                kod = excluded.kod,
                etiket = excluded.etiket,
                sinif = excluded.sinif,
                parmak_izi = excluded.parmak_izi,
                detaylar_json = excluded.detaylar_json,
                son_kontrol_at = excluded.son_kontrol_at,
                sonraki_kontrol_at = excluded.sonraki_kontrol_at,
                hata_sayaci = 0,
                son_hata = NULL,
                uyari_gonderildi = 0",
            params![
                kaynak_adi,
                tur,
                durum.kod,
                durum.etiket,
                durum.sinif.as_str(),
                durum.parmak_izi,
                detaylar_json,
                zaman_bicimle(simdi),
                zaman_bicimle(sonraki_kontrol),
            ],
        )?;

        if let Some((olay, kanallar)) = bildirim {
            let json = serde_json::to_string(olay)?;
            for kanal in kanallar {
                tx.execute(
                    "INSERT INTO bildirim_kuyrugu(kaynak,kanal,olay_json) VALUES (?1,?2,?3)",
                    params![kaynak_adi, kanal, json],
                )?;
            }
            tx.execute(
                "INSERT INTO durum_gecmisi (
                    kaynak_adi, tur, zaman, onceki_kod, yeni_kod,
                    onceki_etiket, yeni_etiket, ozet, detaylar_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    olay.kaynak_adi,
                    olay.kaynak_turu,
                    zaman_bicimle(olay.zaman),
                    olay.onceki_durum.as_ref().map(|d| d.kod.as_str()),
                    olay.yeni_durum.kod,
                    olay.onceki_durum.as_ref().map(|d| d.etiket.as_str()),
                    olay.yeni_durum.etiket,
                    olay.ozet,
                    detaylar_json,
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Geçici veya kalıcı kontrol hatasını kaydeder; mevcut durumu bozmaz.
    pub fn hata_kaydet(
        &self,
        kaynak_adi: &str,
        tur: &str,
        hata_mesaji: &str,
        simdi: DateTime<Utc>,
        sonraki_kontrol: DateTime<Utc>,
        uyari_gonderildi: bool,
    ) -> Result<u32> {
        let simdi_str = zaman_bicimle(simdi);
        let sonraki_str = zaman_bicimle(sonraki_kontrol);
        let uyari_int = i64::from(uyari_gonderildi);
        self.conn.execute(
            "INSERT INTO kaynak_durumlari (
                kaynak_adi, tur, kod, etiket, sinif, parmak_izi, detaylar_json,
                son_kontrol_at, sonraki_kontrol_at, hata_sayaci, son_hata, uyari_gonderildi
             ) VALUES (?1, ?2, 'bilinmiyor', 'Henüz tespit yok', 'bilinmiyor', NULL, '{}', ?3, ?4, 1, ?5, ?6)
             ON CONFLICT(kaynak_adi) DO UPDATE SET
                son_kontrol_at = excluded.son_kontrol_at,
                sonraki_kontrol_at = excluded.sonraki_kontrol_at,
                hata_sayaci = kaynak_durumlari.hata_sayaci + 1,
                son_hata = excluded.son_hata,
                uyari_gonderildi = CASE
                    WHEN excluded.uyari_gonderildi = 1 THEN 1
                    ELSE kaynak_durumlari.uyari_gonderildi
                END",
            params![kaynak_adi, tur, simdi_str, sonraki_str, hata_mesaji, uyari_int],
        )?;
        let sayac: u32 = self.conn.query_row(
            "SELECT hata_sayaci FROM kaynak_durumlari WHERE kaynak_adi = ?1",
            params![kaynak_adi],
            |r| r.get(0),
        )?;
        Ok(sayac)
    }

    /// Belirli bir kaynağın veya tüm kaynakların son durum geçişlerini getirir (en yeni önce).
    pub fn gecmis_listele(
        &self,
        kaynak_adi: Option<&str>,
        limit: usize,
    ) -> Result<Vec<GecmisKaydi>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, kaynak_adi, tur, zaman, onceki_kod, yeni_kod,
                    onceki_etiket, yeni_etiket, ozet, detaylar_json
             FROM durum_gecmisi
             WHERE (?1 IS NULL OR kaynak_adi = ?1)
             ORDER BY id DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![kaynak_adi, limit as i64], |row| {
            let detay_str: String = row.get(9)?;
            let detaylar: BTreeMap<String, String> =
                serde_json::from_str(&detay_str).unwrap_or_default();
            let zaman_str: String = row.get(3)?;
            Ok(GecmisKaydi {
                id: row.get(0)?,
                kaynak_adi: row.get(1)?,
                tur: row.get(2)?,
                zaman: zaman_coz(&zaman_str),
                onceki_kod: row.get(4)?,
                yeni_kod: row.get(5)?,
                onceki_etiket: row.get(6)?,
                yeni_etiket: row.get(7)?,
                ozet: row.get(8)?,
                detaylar,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Saklama politikasına göre eski geçmiş kayıtlarını siler. Silinen satır sayısını döner.
    pub fn saklama_temizle(
        &self,
        politika: SaklamaPolitikasi,
        simdi: DateTime<Utc>,
    ) -> Result<usize> {
        let mut toplam_silinen = 0usize;
        if politika.gun > 0 {
            let sinir = simdi - Duration::days(politika.gun as i64);
            toplam_silinen += self.conn.execute(
                "DELETE FROM durum_gecmisi WHERE zaman < ?1",
                params![zaman_bicimle(sinir)],
            )?;
        }
        if politika.azami_kayit > 0 {
            toplam_silinen += self.conn.execute(
                "DELETE FROM durum_gecmisi
                 WHERE id NOT IN (
                     SELECT id FROM durum_gecmisi ORDER BY id DESC LIMIT ?1
                 )",
                params![politika.azami_kayit as i64],
            )?;
        }
        Ok(toplam_silinen)
    }
}

fn satirdan_kayitli_durum(row: &rusqlite::Row<'_>) -> rusqlite::Result<KayitliDurum> {
    let detay_str: String = row.get(6)?;
    let detaylar: BTreeMap<String, String> = serde_json::from_str(&detay_str).unwrap_or_default();
    let sinif_str: String = row.get(4)?;
    let son_kontrol_str: Option<String> = row.get(7)?;
    let sonraki_kontrol_str: String = row.get(8)?;
    let uyari_int: i64 = row.get(11)?;

    Ok(KayitliDurum {
        kaynak_adi: row.get(0)?,
        tur: row.get(1)?,
        durum: Durum {
            kod: row.get(2)?,
            etiket: row.get(3)?,
            sinif: sinif_coz(&sinif_str),
            parmak_izi: row.get(5)?,
            detaylar,
        },
        son_kontrol_at: son_kontrol_str.as_deref().map(zaman_coz),
        sonraki_kontrol_at: zaman_coz(&sonraki_kontrol_str),
        hata_sayaci: row.get(9)?,
        son_hata: row.get(10)?,
        uyari_gonderildi: uyari_int != 0,
    })
}

fn migrasyon_uygula(conn: &mut Connection) -> Result<()> {
    let mevcut: usize = conn
        .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?
        .max(0) as usize;
    for (idx, sql) in MIGRASYONLAR.iter().enumerate() {
        let hedef = idx + 1;
        if mevcut < hedef {
            let tx = conn.transaction()?;
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", hedef as i64)?;
            tx.commit()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn durum_kaydeder_gecmis_yazar_ve_retention_temizler() {
        let dir = tempdir().unwrap();
        let db = Depo::ac(&dir.path().join("test.db")).unwrap();
        let t0 = Utc::now() - Duration::days(40);
        let t1 = Utc::now() - Duration::days(2);
        let t2 = Utc::now();

        let d1 = Durum::yeni("alinmis", "Alınmış", DurumSinifi::Saglikli);
        let d2 = Durum::yeni("bosta", "BOŞTA", DurumSinifi::Kritik);

        let olay_eski = Olay::durum_degisti("vanity", "discord_vanity", None, d1.clone(), t0);
        db.durum_kaydet("vanity", "discord_vanity", &d1, t0, t1, Some(&olay_eski))
            .unwrap();

        let olay_yeni = Olay::durum_degisti("vanity", "discord_vanity", Some(d1), d2.clone(), t1);
        db.durum_kaydet("vanity", "discord_vanity", &d2, t1, t2, Some(&olay_yeni))
            .unwrap();

        let mevcut = db.durum_getir("vanity").unwrap().unwrap();
        assert_eq!(mevcut.durum.kod, "bosta");
        assert_eq!(mevcut.hata_sayaci, 0);

        assert_eq!(db.gecmis_listele(Some("vanity"), 10).unwrap().len(), 2);

        let silinen = db
            .saklama_temizle(
                SaklamaPolitikasi {
                    gun: 30,
                    azami_kayit: 10,
                },
                t2,
            )
            .unwrap();
        assert_eq!(silinen, 1);
        let kalan = db.gecmis_listele(Some("vanity"), 10).unwrap();
        assert_eq!(kalan.len(), 1);
        assert_eq!(kalan[0].yeni_kod, "bosta");
    }

    #[test]
    fn hata_kaydi_mevcut_durumu_bozmaz() {
        let dir = tempdir().unwrap();
        let db = Depo::ac(&dir.path().join("test.db")).unwrap();
        let now = Utc::now();
        let d = Durum::yeni("aktif", "Aktif", DurumSinifi::Saglikli);
        db.durum_kaydet("site", "http", &d, now, now, None).unwrap();

        let sayac = db
            .hata_kaydet(
                "site",
                "http",
                "timeout",
                now,
                now + Duration::seconds(30),
                false,
            )
            .unwrap();
        assert_eq!(sayac, 1);
        let sayac2 = db
            .hata_kaydet(
                "site",
                "http",
                "timeout",
                now,
                now + Duration::seconds(60),
                true,
            )
            .unwrap();
        assert_eq!(sayac2, 2);

        let kayit = db.durum_getir("site").unwrap().unwrap();
        assert_eq!(kayit.durum.kod, "aktif");
        assert_eq!(kayit.hata_sayaci, 2);
        assert!(kayit.uyari_gonderildi);
    }
}
