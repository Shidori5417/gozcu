//! SSH sunucu izleme kaynağı (iskelet + TODO).
//!
//! Referans proje (`nobetci`):
//! `russh` + `russh-config` üzerinden agentless SSH bağlantısı açarak `/proc/stat`,
//! `/proc/meminfo`, `/proc/loadavg`, `df -P -B1 -T` ve `systemctl show` çıktılarını toplar.

use async_trait::async_trait;

use crate::cekirdek::{Durum, DurumSinifi, Kaynak, KaynakHatasi};

/// Uzak Linux sunucusunu SSH üzerinden izlemek için iskelet kaynak.
pub struct SshKaynak {
    ad: String,
    host: String,
    port: u16,
    kullanici: String,
    servisler: Vec<String>,
}

impl SshKaynak {
    pub fn yeni(
        ad: String,
        host: String,
        port: u16,
        kullanici: String,
        servisler: Vec<String>,
    ) -> Self {
        Self {
            ad,
            host,
            port,
            kullanici,
            servisler,
        }
    }
}

#[async_trait]
impl Kaynak for SshKaynak {
    fn ad(&self) -> &str {
        &self.ad
    }

    fn tur(&self) -> &str {
        "ssh"
    }

    async fn kontrol(&self) -> Result<Durum, KaynakHatasi> {
        // TODO(ssh): `nobetci` projesindeki `SshClient` / `collector` ve `parser` modüllerini
        // `SshBaglayici` trait'i arkasında buraya taşı:
        //   1) `russh` ile `{kullanici}@{host}:{port}` bağlantısı kur (anahtar / ssh-agent ile)
        //   2) Tek toplu komutla `/proc/meminfo`, `/proc/loadavg`, `df` ve `systemctl show` oku
        //   3) İzlenen servislerden biri durmuşsa veya eşik aşılmışsa `DurumSinifi::Kritik` döndür.
        Ok(Durum::yeni(
            "iskelet_uygulanmadi",
            format!(
                "{}@{}:{} (SSH izleyicisi henüz iskelet)",
                self.kullanici, self.host, self.port
            ),
            DurumSinifi::Bilinmiyor,
        )
        .detay_ekle(
            "hedef",
            format!("{}@{}:{}", self.kullanici, self.host, self.port),
        )
        .detay_ekle("servisler", self.servisler.join(", ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ssh_iskeleti_durum_doner() {
        let k = SshKaynak::yeni(
            "vds".into(),
            "127.0.0.1".into(),
            22,
            "root".into(),
            vec!["nginx".into()],
        );
        let d = k.kontrol().await.unwrap();
        assert_eq!(d.kod, "iskelet_uygulanmadi");
        assert_eq!(d.sinif, DurumSinifi::Bilinmiyor);
    }
}
