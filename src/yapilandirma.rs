//! Tek TOML yapılandırması, ortam değişkeni üzerinden gizli bilgi okuma ve doğrulama.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};

pub const ENV_DISCORD_WEBHOOK: &str = "GOZCU_DISCORD_WEBHOOK";
pub const ENV_TELEGRAM_TOKEN: &str = "GOZCU_TELEGRAM_TOKEN";
pub const ENV_NTFY_TOKEN: &str = "GOZCU_NTFY_TOKEN";
pub const EN_AZ_ARALIK_SN: u64 = 5;
pub const EN_FAZLA_ARALIK_SN: u64 = 7 * 24 * 60 * 60;

/// Ana yapılandırma dosyası (`gozcu.toml`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Yapilandirma {
    pub genel: GenelAyarlar,
    pub zamanlayici: ZamanlayiciAyarlar,
    pub veritabani: VeritabaniAyarlar,
    pub bildirim: BildirimAyarlar,
    #[serde(default)]
    pub kaynaklar: Vec<KaynakYapilandirma>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GenelAyarlar {
    pub log_seviyesi: String,
    pub istek_zaman_asimi_ms: u64,
    pub es_zamanlilik: usize,
    pub rdap_onbellek_yolu: PathBuf,
}

impl Default for GenelAyarlar {
    fn default() -> Self {
        Self {
            log_seviyesi: "info".to_owned(),
            istek_zaman_asimi_ms: 8_000,
            es_zamanlilik: 8,
            rdap_onbellek_yolu: PathBuf::from("data/rdap-dns.json"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ZamanlayiciAyarlar {
    pub varsayilan_aralik_sn: u64,
    pub jitter_yuzde: u32,
    pub backoff_taban_sn: u64,
    pub backoff_azami_sn: u64,
    pub ardisik_hata_uyarisi: u32,
    pub tarama_adimi_sn: u64,
}

impl Default for ZamanlayiciAyarlar {
    fn default() -> Self {
        Self {
            varsayilan_aralik_sn: 60,
            jitter_yuzde: 10,
            backoff_taban_sn: 15,
            backoff_azami_sn: 600,
            ardisik_hata_uyarisi: 3,
            tarama_adimi_sn: 5,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct VeritabaniAyarlar {
    pub yol: PathBuf,
    /// Bu günden eski `durum_gecmisi` satırları temizlenir (`0` = sınırsız).
    pub saklama_gun: u64,
    /// En fazla tutulacak `durum_gecmisi` satırı (`0` = sınırsız).
    pub azami_kayit: u64,
}

impl Default for VeritabaniAyarlar {
    fn default() -> Self {
        Self {
            yol: PathBuf::from("data/gozcu.db"),
            saklama_gun: 30,
            azami_kayit: 50_000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BildirimAyarlar {
    /// Değişikliklerde kullanılacak varsayılan mesaj şablonu.
    pub sablon: String,
    pub ilk_tespitte_bildir: bool,
    pub discord: DiscordAyarlar,
    pub telegram: TelegramAyarlar,
    pub ntfy: NtfyAyarlar,
}

impl Default for BildirimAyarlar {
    fn default() -> Self {
        Self {
            sablon: "[{tur}] {kaynak}: {onceki} -> {yeni}\n{ozet}\nZaman: {zaman}".to_owned(),
            ilk_tespitte_bildir: false,
            discord: DiscordAyarlar::default(),
            telegram: TelegramAyarlar::default(),
            ntfy: NtfyAyarlar::default(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DiscordAyarlar {
    pub etkin: bool,
    /// Doğrudan webhook URL (önerilen: `GOZCU_DISCORD_WEBHOOK` env veya `webhook_env`).
    #[serde(skip_serializing)]
    pub webhook_url: Option<SecretString>,
    pub webhook_env: Option<String>,
    pub mention: Option<String>,
    pub sablon: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TelegramAyarlar {
    pub etkin: bool,
    pub api_taban_url: Option<String>,
    #[serde(skip_serializing)]
    pub bot_token: Option<SecretString>,
    pub token_env: Option<String>,
    pub chat_id: String,
    pub sablon: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NtfyAyarlar {
    pub etkin: bool,
    pub sunucu: String,
    pub konu: String,
    #[serde(skip_serializing)]
    pub token: Option<SecretString>,
    pub token_env: Option<String>,
    pub sablon: Option<String>,
}

impl Default for NtfyAyarlar {
    fn default() -> Self {
        Self {
            etkin: false,
            sunucu: "https://ntfy.sh".to_owned(),
            konu: String::new(),
            token: None,
            token_env: None,
            sablon: None,
        }
    }
}

/// Yapılandırma dosyasındaki bir kaynak tanımı (`[[kaynaklar]]`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KaynakYapilandirma {
    pub ad: String,
    pub aralik_sn: Option<u64>,
    #[serde(default = "varsayilan_onay")]
    pub onay_sayisi: u32,
    #[serde(default = "varsayilan_etkin")]
    pub etkin: bool,
    #[serde(flatten)]
    pub tur: KaynakTuruYapilandirma,
}

fn varsayilan_onay() -> u32 {
    1
}

fn varsayilan_etkin() -> bool {
    true
}

/// Kaynağa özgü alanlar (`tur = "..."` ile ayrıştırılır).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "tur", rename_all = "snake_case")]
pub enum KaynakTuruYapilandirma {
    Domain {
        domain: String,
        #[serde(default = "varsayilan_bitis_esigi")]
        bitis_uyari_gun: i64,
        rdap_sunucusu: Option<String>,
        bootstrap_url: Option<String>,
    },
    Minecraft {
        adres: String,
        #[serde(default = "varsayilan_mc_port")]
        port: u16,
        #[serde(default = "varsayilan_true")]
        srv_cozumle: bool,
        #[serde(default)]
        oyuncu_degisimi_bildir: bool,
    },
    Http {
        url: String,
        #[serde(default = "varsayilan_http_metod")]
        metod: String,
        #[serde(default = "varsayilan_beklenen_durumlar")]
        beklenen_durumlar: Vec<u16>,
        #[serde(default)]
        icerik_izle: bool,
        icerik_deseni: Option<String>,
    },
    DiscordVanity {
        kod: String,
        api_taban_url: Option<String>,
    },
    Tiktok {
        kullanici: String,
    },
    Ssh {
        host: String,
        #[serde(default = "varsayilan_ssh_port")]
        port: u16,
        kullanici: String,
        #[serde(default)]
        servisler: Vec<String>,
    },
}

fn varsayilan_bitis_esigi() -> i64 {
    30
}

fn varsayilan_mc_port() -> u16 {
    25565
}

fn varsayilan_true() -> bool {
    true
}

fn varsayilan_http_metod() -> String {
    "GET".to_owned()
}

fn varsayilan_beklenen_durumlar() -> Vec<u16> {
    vec![200]
}

fn varsayilan_ssh_port() -> u16 {
    22
}

impl Yapilandirma {
    /// Dosyadan TOML yapılandırmasını okur ve doğrular.
    pub fn dosyadan_yukle(yol: &Path) -> Result<Self> {
        let icerik = std::fs::read_to_string(yol)
            .with_context(|| format!("yapılandırma dosyası okunamadı: {}", yol.display()))?;
        Self::metinden_yukle(&icerik)
    }

    /// Metinden TOML yapılandırmasını ayrıştırır ve doğrular.
    pub fn metinden_yukle(icerik: &str) -> Result<Self> {
        let cfg: Self = toml::from_str(icerik).context("TOML yapılandırması ayrıştırılamadı")?;
        cfg.dogrula()?;
        Ok(cfg)
    }

    /// Yapılandırma tutarlılığını kontrol eder.
    pub fn dogrula(&self) -> Result<()> {
        if self.genel.es_zamanlilik == 0 {
            bail!("genel.es_zamanlilik en az 1 olmalıdır");
        }
        if self.genel.istek_zaman_asimi_ms == 0 {
            bail!("genel.istek_zaman_asimi_ms 0 olamaz");
        }
        if !(EN_AZ_ARALIK_SN..=EN_FAZLA_ARALIK_SN).contains(&self.zamanlayici.varsayilan_aralik_sn)
        {
            bail!(
                "zamanlayici.varsayilan_aralik_sn {} ile {} saniye (7 gün) arasında olmalıdır (verilen: {})",
                EN_AZ_ARALIK_SN,
                EN_FAZLA_ARALIK_SN,
                self.zamanlayici.varsayilan_aralik_sn
            );
        }
        if self.zamanlayici.jitter_yuzde > 90 {
            bail!("zamanlayici.jitter_yuzde en fazla 90 olabilir");
        }
        if self.zamanlayici.backoff_azami_sn < self.zamanlayici.backoff_taban_sn {
            bail!("zamanlayici.backoff_azami_sn, backoff_taban_sn değerinden küçük olamaz");
        }

        let mut adlar = HashSet::new();
        for k in &self.kaynaklar {
            if k.ad.trim().is_empty() {
                bail!("kaynak adı boş olamaz");
            }
            if !adlar.insert(k.ad.as_str()) {
                bail!("tekrarlayan kaynak adı: '{}'", k.ad);
            }
            if let Some(aralik) = k.aralik_sn
                && !(EN_AZ_ARALIK_SN..=EN_FAZLA_ARALIK_SN).contains(&aralik)
            {
                bail!(
                    "'{}' için aralik_sn {} ile {} saniye (7 gün) arasında olmalıdır (verilen: {})",
                    k.ad,
                    EN_AZ_ARALIK_SN,
                    EN_FAZLA_ARALIK_SN,
                    aralik
                );
            }
            if k.onay_sayisi == 0 {
                bail!("'{}' için onay_sayisi en az 1 olmalıdır", k.ad);
            }
            match &k.tur {
                KaynakTuruYapilandirma::Domain { domain, .. } => {
                    if domain.trim().is_empty() || !domain.contains('.') {
                        bail!("'{}' için geçersiz domain adı: '{domain}'", k.ad);
                    }
                }
                KaynakTuruYapilandirma::Minecraft { adres, port, .. } => {
                    if adres.trim().is_empty() || *port == 0 {
                        bail!("'{}' için geçersiz Minecraft adresi", k.ad);
                    }
                }
                KaynakTuruYapilandirma::Http {
                    url,
                    metod,
                    beklenen_durumlar,
                    icerik_deseni,
                    ..
                } => {
                    if !(url.starts_with("http://") || url.starts_with("https://")) {
                        bail!(
                            "'{}' için HTTP URL http:// veya https:// ile başlamalıdır",
                            k.ad
                        );
                    }
                    let m = metod.to_ascii_uppercase();
                    if m != "GET" && m != "HEAD" {
                        bail!("'{}' için desteklenmeyen HTTP metodu: {metod}", k.ad);
                    }
                    if beklenen_durumlar.is_empty() {
                        bail!("'{}' için beklenen_durumlar boş olamaz", k.ad);
                    }
                    if let Some(desen) = icerik_deseni {
                        regex::Regex::new(desen)
                            .with_context(|| format!("'{}' için geçersiz regex deseni", k.ad))?;
                    }
                }
                KaynakTuruYapilandirma::DiscordVanity { kod, .. } => {
                    if kod.trim().is_empty() || kod.contains('/') || kod.contains(' ') {
                        bail!("'{}' için geçersiz Discord vanity kodu: '{kod}'", k.ad);
                    }
                }
                KaynakTuruYapilandirma::Tiktok { kullanici } => {
                    if kullanici.trim().is_empty() {
                        bail!("'{}' için TikTok kullanıcı adı boş olamaz", k.ad);
                    }
                }
                KaynakTuruYapilandirma::Ssh {
                    host,
                    port,
                    kullanici,
                    ..
                } => {
                    if host.trim().is_empty() || *port == 0 || kullanici.trim().is_empty() {
                        bail!("'{}' için geçersiz SSH hedefi", k.ad);
                    }
                }
            }
        }

        if self.bildirim.telegram.etkin && self.bildirim.telegram.chat_id.trim().is_empty() {
            bail!("bildirim.telegram etkin ancak chat_id boş");
        }
        if self.bildirim.ntfy.etkin
            && (self.bildirim.ntfy.sunucu.trim().is_empty()
                || self.bildirim.ntfy.konu.trim().is_empty())
        {
            bail!("bildirim.ntfy etkin ancak sunucu veya konu boş");
        }

        Ok(())
    }

    /// Etkin bildirim kanalları için gerekli gizli bilgileri çözümler.
    pub fn bildirim_sirlarini_dogrula(&self) -> Result<()> {
        if self.bildirim.discord.etkin && self.discord_webhook_sirri().is_none() {
            bail!(
                "Discord bildirimi etkin ama webhook URL yok ({} veya webhook_url ayarlayın)",
                self.bildirim
                    .discord
                    .webhook_env
                    .as_deref()
                    .unwrap_or(ENV_DISCORD_WEBHOOK)
            );
        }
        if self.bildirim.telegram.etkin && self.telegram_token_sirri().is_none() {
            bail!(
                "Telegram bildirimi etkin ama bot token yok ({} veya bot_token ayarlayın)",
                self.bildirim
                    .telegram
                    .token_env
                    .as_deref()
                    .unwrap_or(ENV_TELEGRAM_TOKEN)
            );
        }
        Ok(())
    }

    /// Discord webhook URL'sini önce env değişkeninden, yoksa TOML alanından okur.
    pub fn discord_webhook_sirri(&self) -> Option<SecretString> {
        let env_adi = self
            .bildirim
            .discord
            .webhook_env
            .as_deref()
            .unwrap_or(ENV_DISCORD_WEBHOOK);
        gizli_oku(env_adi, self.bildirim.discord.webhook_url.as_ref())
    }

    /// Telegram bot token'ını önce env değişkeninden, yoksa TOML alanından okur.
    pub fn telegram_token_sirri(&self) -> Option<SecretString> {
        let env_adi = self
            .bildirim
            .telegram
            .token_env
            .as_deref()
            .unwrap_or(ENV_TELEGRAM_TOKEN);
        gizli_oku(env_adi, self.bildirim.telegram.bot_token.as_ref())
    }

    /// İsteğe bağlı ntfy bearer token'ını env veya TOML'dan okur.
    pub fn ntfy_token_sirri(&self) -> Option<SecretString> {
        let env_adi = self
            .bildirim
            .ntfy
            .token_env
            .as_deref()
            .unwrap_or(ENV_NTFY_TOKEN);
        gizli_oku(env_adi, self.bildirim.ntfy.token.as_ref())
    }
}

fn gizli_oku(env_adi: &str, toml_degeri: Option<&SecretString>) -> Option<SecretString> {
    if let Ok(v) = std::env::var(env_adi) {
        let trimmed = v.trim();
        if !trimmed.is_empty() {
            return Some(SecretString::from(trimmed.to_owned()));
        }
    }
    toml_degeri
        .map(|s| s.expose_secret().trim())
        .filter(|s| !s.is_empty())
        .map(|s| SecretString::from(s.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ornek_yapilandirma_gecerli() {
        let toml_str = r#"
[genel]
es_zamanlilik = 4

[zamanlayici]
varsayilan_aralik_sn = 30
jitter_yuzde = 15

[[kaynaklar]]
ad = "ana-site"
tur = "http"
url = "https://example.com/health"
beklenen_durumlar = [200]
icerik_izle = true

[[kaynaklar]]
ad = "alan-adim"
tur = "domain"
domain = "ornek.com"

[[kaynaklar]]
ad = "mc-sunucu"
tur = "minecraft"
adres = "play.ornek.net"

[[kaynaklar]]
ad = "vanity-oyun"
tur = "discord_vanity"
kod = "oyun"
"#;
        let cfg = Yapilandirma::metinden_yukle(toml_str).unwrap();
        assert_eq!(cfg.kaynaklar.len(), 4);
    }

    #[test]
    fn tekrarlayan_kaynak_adi_reddedilir() {
        let toml_str = r#"
[[kaynaklar]]
ad = "ayni"
tur = "http"
url = "https://a.example"

[[kaynaklar]]
ad = "ayni"
tur = "discord_vanity"
kod = "test"
"#;
        assert!(Yapilandirma::metinden_yukle(toml_str).is_err());
    }

    #[test]
    fn debug_cikti_sirlari_gizler() {
        let webhook = "https://discord.com/api/webhooks/123456/COK_GIZLI_WEBHOOK";
        let tg_token = "987654321:COK_GIZLI_TELEGRAM_TOKEN";
        let ntfy_token = "tk_COK_GIZLI_NTFY_TOKEN";

        let toml_str = format!(
            r#"
[bildirim.discord]
etkin = true
webhook_url = "{webhook}"

[bildirim.telegram]
etkin = true
bot_token = "{tg_token}"
chat_id = "12345"

[bildirim.ntfy]
etkin = true
sunucu = "https://ntfy.sh"
konu = "gozcu"
token = "{ntfy_token}"
"#
        );

        let cfg = Yapilandirma::metinden_yukle(&toml_str).unwrap();
        let debug_cikti = format!("{cfg:?}");
        assert!(!debug_cikti.contains(webhook));
        assert!(!debug_cikti.contains(tg_token));
        assert!(!debug_cikti.contains(ntfy_token));
        assert!(debug_cikti.contains("REDACTED"));

        assert_eq!(
            cfg.discord_webhook_sirri().unwrap().expose_secret(),
            webhook
        );
        assert_eq!(
            cfg.telegram_token_sirri().unwrap().expose_secret(),
            tg_token
        );
        assert_eq!(cfg.ntfy_token_sirri().unwrap().expose_secret(), ntfy_token);
    }

    #[test]
    fn aralik_sn_alt_ve_ust_sinir_kontrolu() {
        let sablon = |aralik: u64| {
            format!(
                r#"
[[kaynaklar]]
ad = "site"
tur = "http"
url = "https://example.com"
aralik_sn = {aralik}
"#
            )
        };

        assert!(Yapilandirma::metinden_yukle(&sablon(EN_AZ_ARALIK_SN)).is_ok());
        assert!(Yapilandirma::metinden_yukle(&sablon(EN_FAZLA_ARALIK_SN)).is_ok());

        for hatali in [0, EN_AZ_ARALIK_SN - 1, EN_FAZLA_ARALIK_SN + 1] {
            let err = Yapilandirma::metinden_yukle(&sablon(hatali)).unwrap_err();
            let mesaj = err.to_string();
            assert!(
                mesaj.contains("aralik_sn") && mesaj.contains("arasında olmalıdır"),
                "beklenmeyen hata mesajı: {mesaj}"
            );
        }

        let varsayilan_hatali = r#"
[zamanlayici]
varsayilan_aralik_sn = 604801
"#;
        let err = Yapilandirma::metinden_yukle(varsayilan_hatali).unwrap_err();
        assert!(err.to_string().contains("varsayilan_aralik_sn"));
    }
}
