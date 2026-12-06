//! Uçtan uca entegrasyon testleri (gerçek ağa çıkmadan wiremock + geçici SQLite ile).

use std::sync::Arc;

use chrono::Utc;
use serde_json::json;
use tempfile::tempdir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use gozcu::ag::{HttpIstemci, ReqwestHttpIstemci};
use gozcu::bildirim::BildirimDagitici;
use gozcu::depo::Depo;
use gozcu::kaynaklar::{GercekSlpBaglayici, tum_kaynaklari_hazirla};
use gozcu::yapilandirma::Yapilandirma;
use gozcu::zamanlayici::Motor;

#[tokio::test]
async fn uctan_uca_durum_degisimi_sqlite_ve_coklu_bildirim() {
    let hedef_server = MockServer::start().await;
    let bildirim_server = MockServer::start().await;
    let dir = tempdir().unwrap();

    // 1. HTTP hedefi: önce 200 "v1", sonra 503 "bakım"
    Mock::given(method("GET"))
        .and(path("/api/durum"))
        .respond_with(ResponseTemplate::new(200).set_body_string("v1"))
        .up_to_n_times(1)
        .mount(&hedef_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/durum"))
        .respond_with(ResponseTemplate::new(503).set_body_string("bakım"))
        .mount(&hedef_server)
        .await;

    // 2. Discord vanity hedefi: önce alınmış (200), sonra boşta (404 + 10006)
    Mock::given(method("GET"))
        .and(path("/api/v10/invites/deneme"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"code": "deneme", "guild": {"id": "1", "name": "Test"}})),
        )
        .up_to_n_times(1)
        .mount(&hedef_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v10/invites/deneme"))
        .respond_with(
            ResponseTemplate::new(404)
                .set_body_json(json!({"code": 10006, "message": "Unknown Invite"})),
        )
        .mount(&hedef_server)
        .await;

    // 3. Sahte bildirim alıcıları (Discord webhook, Telegram, ntfy)
    Mock::given(method("POST"))
        .and(path("/discord-hook"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&bildirim_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/botTEST_TG_TOKEN/sendMessage"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true})))
        .mount(&bildirim_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/gozcu-test"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&bildirim_server)
        .await;

    let toml_metni = format!(
        r#"
[genel]
rdap_onbellek_yolu = "{rdap}"

[veritabani]
yol = "{db}"

[bildirim]
sablon = "[{{tur}}] {{kaynak}}: {{onceki}} -> {{yeni}}"
ilk_tespitte_bildir = false

[bildirim.discord]
etkin = true
webhook_url = "{bildirim}/discord-hook"

[bildirim.telegram]
etkin = true
api_taban_url = "{bildirim}"
bot_token = "TEST_TG_TOKEN"
chat_id = "999"

[bildirim.ntfy]
etkin = true
sunucu = "{bildirim}"
konu = "gozcu-test"

[[kaynaklar]]
ad = "servis-http"
tur = "http"
url = "{hedef}/api/durum"
beklenen_durumlar = [200]
icerik_izle = true

[[kaynaklar]]
ad = "vanity-deneme"
tur = "discord_vanity"
kod = "deneme"
api_taban_url = "{hedef}"
"#,
        rdap = dir.path().join("rdap.json").display(),
        db = dir.path().join("gozcu.db").display(),
        bildirim = bildirim_server.uri(),
        hedef = hedef_server.uri(),
    );

    let cfg = Yapilandirma::metinden_yukle(&toml_metni).unwrap();
    let http: Arc<dyn HttpIstemci> = Arc::new(ReqwestHttpIstemci::yeni().unwrap());
    let slp = Arc::new(GercekSlpBaglayici);
    let kaynaklar = tum_kaynaklari_hazirla(&cfg, Arc::clone(&http), slp).unwrap();
    let dagitici = BildirimDagitici::yapilandirmadan(&cfg, http).unwrap();
    let depo = Depo::ac(&cfg.veritabani.yol).unwrap();
    let motor = Motor::yeni(Arc::new(cfg), kaynaklar, depo, dagitici);

    let t0 = Utc::now();
    // İlk kontroller: ilk_tespitte_bildir = false olduğundan bildirim göndermez
    motor.tek_kontrol("servis-http", t0).await.unwrap();
    motor.tek_kontrol("vanity-deneme", t0).await.unwrap();
    assert_eq!(bildirim_server.received_requests().await.unwrap().len(), 0);

    // İkinci kontroller: ikisi de durum değiştirir -> 2 olay * 3 kanal = 6 bildirim isteği
    let o1 = motor.tek_kontrol("servis-http", t0).await.unwrap().unwrap();
    let o2 = motor
        .tek_kontrol("vanity-deneme", t0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(o1.yeni_durum.kod, "durum_503");
    assert_eq!(o2.yeni_durum.kod, "bosta");

    let gelenler = bildirim_server.received_requests().await.unwrap();
    assert_eq!(gelenler.len(), 6);

    // Geçmiş tablosunda toplam 4 kayıt (2 ilk tespit + 2 geçiş)
    let depo = motor.depo.lock().unwrap();
    assert_eq!(depo.gecmis_listele(None, 20).unwrap().len(), 4);
}
