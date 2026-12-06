//! Olay mesajlarını şablonlardan üreten motor.

use crate::cekirdek::Olay;

/// Bir [`Olay`] kaydını kullanıcı tanımlı şablona göre metne dönüştürür.
///
/// Desteklenen yer tutucular:
/// - `{kaynak}`: kaynak adı
/// - `{tur}`: kaynak türü
/// - `{onceki}`: önceki durum etiketi (yoksa `"-"`)
/// - `{yeni}`: yeni durum etiketi
/// - `{onceki_kod}`: önceki durum kodu (yoksa `"-"`)
/// - `{yeni_kod}`: yeni durum kodu
/// - `{sinif}`: durum sınıfı (`saglikli`, `uyari`, `kritik`, `bilinmiyor`)
/// - `{ozet}`: durum geçiş özeti
/// - `{zaman}`: UTC tarih-saat (`YYYY-AA-GG SS:DD:SS UTC`)
/// - `{detay.<anahtar>}`: durumun `detaylar` haritasındaki değer (yoksa `"-"`)
pub fn sablon_uygula(sablon: &str, olay: &Olay) -> String {
    let onceki = olay
        .onceki_durum
        .as_ref()
        .map_or("-", |d| d.etiket.as_str());
    let onceki_kod = olay
        .onceki_durum
        .as_ref()
        .map_or("-", |d| d.kod.as_str());
    let zaman = olay.zaman.format("%Y-%m-%d %H:%M:%S UTC").to_string();

    let mut cikti = String::with_capacity(sablon.len() + 64);
    let mut kalan = sablon;
    while let Some(bas) = kalan.find('{') {
        cikti.push_str(&kalan[..bas]);
        let sonrasi = &kalan[bas + 1..];
        let Some(bit) = sonrasi.find('}') else {
            cikti.push_str(&kalan[bas..]);
            return cikti;
        };
        let anahtar = &sonrasi[..bit];
        match anahtar {
            "kaynak" => cikti.push_str(&olay.kaynak_adi),
            "tur" => cikti.push_str(&olay.kaynak_turu),
            "onceki" => cikti.push_str(onceki),
            "yeni" => cikti.push_str(&olay.yeni_durum.etiket),
            "onceki_kod" => cikti.push_str(onceki_kod),
            "yeni_kod" => cikti.push_str(&olay.yeni_durum.kod),
            "sinif" => cikti.push_str(olay.yeni_durum.sinif.as_str()),
            "ozet" => cikti.push_str(&olay.ozet),
            "zaman" => cikti.push_str(&zaman),
            _ if anahtar.starts_with("detay.") => {
                let alt = &anahtar["detay.".len()..];
                let deger = olay
                    .yeni_durum
                    .detaylar
                    .get(alt)
                    .map_or("-", String::as_str);
                cikti.push_str(deger);
            }
            diger => {
                cikti.push('{');
                cikti.push_str(diger);
                cikti.push('}');
            }
        }
        kalan = &sonrasi[bit + 1..];
    }
    cikti.push_str(kalan);
    cikti
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};

    use super::*;
    use crate::cekirdek::{Durum, DurumSinifi};

    #[test]
    fn sablon_tum_yer_tutuculari_doldurur() {
        let onceki = Durum::yeni("alinmis", "Alınmış", DurumSinifi::Saglikli);
        let yeni = Durum::yeni("bosta", "BOŞTA", DurumSinifi::Kritik)
            .detay_ekle("kod", "oyun");
        let zaman = Utc.with_ymd_and_hms(2026, 12, 6, 10, 30, 0).unwrap();
        let olay = Olay::durum_degisti(
            "vanity-oyun",
            "discord_vanity",
            Some(onceki),
            yeni,
            zaman,
        );

        let metin = sablon_uygula(
            "[{tur}] {kaynak}: {onceki} -> {yeni} ({detay.kod}, {detay.yok}) @ {zaman}",
            &olay,
        );
        assert_eq!(
            metin,
            "[discord_vanity] vanity-oyun: Alınmış -> BOŞTA (oyun, -) @ 2026-12-06 10:30:00 UTC"
        );
    }
}
