//! İsteğe bağlı `ratatui` terminal arayüzü (`gozcu izle`).

use std::io;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use chrono::Utc;
use crossterm::event::{Event, EventStream, KeyCode, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use futures_util::StreamExt;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table, TableState, Wrap};
use ratatui::{Frame, Terminal};

use crate::cekirdek::DurumSinifi;
use crate::depo::{GecmisKaydi, KayitliDurum};
use crate::zamanlayici::Motor;

struct TerminalKoruyucu;

impl Drop for TerminalKoruyucu {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
    }
}

struct TuiVeri {
    durumlar: Vec<KayitliDurum>,
    gecmis: Vec<GecmisKaydi>,
    secili: usize,
    bilgi_mesaji: String,
}

impl TuiVeri {
    fn yenile(&mut self, motor: &Motor) {
        if let Ok(depo) = motor.depo.lock() {
            if let Ok(d) = depo.tum_durumlar() {
                self.durumlar = d;
            }
            if let Ok(g) = depo.gecmis_listele(None, 25) {
                self.gecmis = g;
            }
        }
        if !self.durumlar.is_empty() && self.secili >= self.durumlar.len() {
            self.secili = self.durumlar.len() - 1;
        }
    }
}

/// `gozcu izle` TUI döngüsünü başlatır.
pub async fn tui_calistir(motor: Arc<Motor>) -> Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let _koruyucu = TerminalKoruyucu;

    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    let mut olay_akisi = EventStream::new();

    let mut veri = TuiVeri {
        durumlar: Vec::new(),
        gecmis: Vec::new(),
        secili: 0,
        bilgi_mesaji: "Hazır — [r] seçiliyi kontrol et, [R] tümünü kontrol et, [q] çık".to_owned(),
    };
    veri.yenile(&motor);

    let mut yenile_ticker = tokio::time::interval(Duration::from_secs(2));

    loop {
        terminal.draw(|f| ciz(f, &veri))?;

        tokio::select! {
            _ = yenile_ticker.tick() => {
                veri.yenile(&motor);
            }
            Some(Ok(ev)) = olay_akisi.next() => {
                if let Event::Key(key) = ev
                    && key.kind == KeyEventKind::Press
                {
                    match key.code {
                        KeyCode::Char('q') | KeyCode::Esc => break,
                        KeyCode::Down | KeyCode::Char('j') => {
                            if !veri.durumlar.is_empty() {
                                veri.secili = (veri.secili + 1) % veri.durumlar.len();
                            }
                        }
                        KeyCode::Up | KeyCode::Char('k') => {
                            if !veri.durumlar.is_empty() {
                                veri.secili = if veri.secili == 0 {
                                    veri.durumlar.len() - 1
                                } else {
                                    veri.secili - 1
                                };
                            }
                        }
                        KeyCode::Char('r') => {
                            if let Some(sec) = veri.durumlar.get(veri.secili).map(|d| d.kaynak_adi.clone()) {
                                veri.bilgi_mesaji = format!("'{sec}' kontrol ediliyor...");
                                let _ = terminal.draw(|f| ciz(f, &veri));
                                match motor.tek_kontrol(&sec, Utc::now()).await {
                                    Ok(_) => veri.bilgi_mesaji = format!("'{sec}' güncellendi"),
                                    Err(e) => veri.bilgi_mesaji = format!("Hata: {e}"),
                                }
                                veri.yenile(&motor);
                            } else if let Some(ilk) = motor.kaynaklar.keys().min().cloned() {
                                let _ = motor.tek_kontrol(&ilk, Utc::now()).await;
                                veri.yenile(&motor);
                            }
                        }
                        KeyCode::Char('R') => {
                            veri.bilgi_mesaji = "Tüm kaynaklar kontrol ediliyor...".to_owned();
                            let _ = terminal.draw(|f| ciz(f, &veri));
                            let mut adlar: Vec<String> = motor.kaynaklar.keys().cloned().collect();
                            adlar.sort();
                            for ad in adlar {
                                let _ = motor.tek_kontrol(&ad, Utc::now()).await;
                            }
                            veri.bilgi_mesaji = "Tüm kaynaklar güncellendi".to_owned();
                            veri.yenile(&motor);
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    Ok(())
}

fn sinif_rengi(sinif: DurumSinifi) -> Color {
    match sinif {
        DurumSinifi::Saglikli => Color::Green,
        DurumSinifi::Uyari => Color::Yellow,
        DurumSinifi::Kritik => Color::Red,
        DurumSinifi::Bilinmiyor => Color::DarkGray,
    }
}

fn ciz(frame: &mut Frame<'_>, veri: &TuiVeri) {
    let dikey = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(10),
            Constraint::Length(8),
            Constraint::Length(2),
        ])
        .split(frame.area());

    let baslik = Paragraph::new(Line::from(vec![
        Span::styled(
            " GÖZCÜ ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!(
            "  İzlenen kaynak: {}  |  Son geçiş: {}",
            veri.durumlar.len(),
            veri.gecmis.len()
        )),
    ]))
    .block(Block::default().borders(Borders::ALL).title("Durum Özeti"));
    frame.render_widget(baslik, dikey[0]);

    let orta = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(62), Constraint::Percentage(38)])
        .split(dikey[1]);

    let satirlar: Vec<Row<'_>> = veri
        .durumlar
        .iter()
        .map(|d| {
            let renk = sinif_rengi(d.durum.sinif);
            let son = d
                .son_kontrol_at
                .map_or_else(|| "-".to_owned(), |t| t.format("%H:%M:%S").to_string());
            Row::new(vec![
                Cell::from(d.kaynak_adi.clone()),
                Cell::from(d.tur.clone()),
                Cell::from(d.durum.etiket.clone()).style(Style::default().fg(renk)),
                Cell::from(son),
                Cell::from(d.hata_sayaci.to_string()),
            ])
        })
        .collect();

    let tablo = Table::new(
        satirlar,
        [
            Constraint::Length(16),
            Constraint::Length(14),
            Constraint::Min(20),
            Constraint::Length(10),
            Constraint::Length(5),
        ],
    )
    .header(
        Row::new(["Ad", "Tür", "Durum", "Saat", "Hata"])
            .style(Style::default().add_modifier(Modifier::BOLD)),
    )
    .row_highlight_style(Style::default().bg(Color::DarkGray))
    .block(Block::default().borders(Borders::ALL).title("Kaynaklar"));

    let mut state = TableState::default();
    if !veri.durumlar.is_empty() {
        state.select(Some(veri.secili));
    }
    frame.render_stateful_widget(tablo, orta[0], &mut state);

    let detay_satirlari: Vec<Line<'_>> = if let Some(sec) = veri.durumlar.get(veri.secili) {
        let mut lines = vec![
            Line::from(format!("Ad   : {}", sec.kaynak_adi)),
            Line::from(format!("Tür  : {}", sec.tur)),
            Line::from(format!("Kod  : {}", sec.durum.kod)),
            Line::from(format!("Sınıf: {}", sec.durum.sinif)),
        ];
        if let Some(ref err) = sec.son_hata {
            lines.push(Line::from(Span::styled(
                format!("Hata : {err}"),
                Style::default().fg(Color::Red),
            )));
        }
        for (k, v) in &sec.durum.detaylar {
            lines.push(Line::from(format!("{k}: {v}")));
        }
        lines
    } else {
        vec![Line::from(
            "Henüz kayıt yok; [R] ile ilk kontrolü çalıştırın.",
        )]
    };
    let detay = Paragraph::new(detay_satirlari)
        .wrap(Wrap { trim: true })
        .block(Block::default().borders(Borders::ALL).title("Seçili Detay"));
    frame.render_widget(detay, orta[1]);

    let gecmis_satirlari: Vec<Line<'_>> = veri
        .gecmis
        .iter()
        .take(6)
        .map(|g| {
            Line::from(format!(
                "{} | {} | {}",
                g.zaman.format("%m-%d %H:%M:%S"),
                g.kaynak_adi,
                g.ozet
            ))
        })
        .collect();
    let gecmis = Paragraph::new(gecmis_satirlari).block(
        Block::default()
            .borders(Borders::ALL)
            .title("Son Durum Geçişleri"),
    );
    frame.render_widget(gecmis, dikey[2]);

    let alt = Paragraph::new(veri.bilgi_mesaji.as_str()).style(Style::default().fg(Color::Cyan));
    frame.render_widget(alt, dikey[3]);
}
