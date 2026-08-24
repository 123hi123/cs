use crate::config::Config;
use crate::parser::{self, Parsed};
use crate::switcher;
use anyhow::{bail, Result};
use crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::prelude::*;
use ratatui::widgets::{Block, Clear, List, ListItem, ListState, Paragraph, Row, Table, Wrap};
use std::io;
use tui_textarea::TextArea;

enum Screen {
    Main,
    NameInput { buf: String, err: Option<String> },
    ConfirmDelete { name: String },
    Paste { name: String, ta: TextArea<'static> },
    Preview { name: String, ta: TextArea<'static>, parsed: Parsed },
}

struct App {
    cfg: Config,
    selected: usize,
    screen: Screen,
    /// cs n <name> 直接進貼上介面，完成後離開
    standalone: bool,
    status: Option<(String, bool)>,
    quit: bool,
    exit_msg: Option<String>,
}

pub fn run_main(cfg: Config) -> Result<()> {
    let selected = cfg
        .active
        .as_ref()
        .and_then(|a| cfg.profiles.get_index_of(a))
        .unwrap_or(0);
    let app = App {
        cfg,
        selected,
        screen: Screen::Main,
        standalone: false,
        status: None,
        quit: false,
        exit_msg: None,
    };
    if let Some(msg) = run(app)? {
        println!("{msg}");
    }
    Ok(())
}

pub fn run_new(cfg: Config, name: String) -> Result<()> {
    let app = App {
        cfg,
        selected: 0,
        screen: Screen::Paste {
            name,
            ta: new_textarea(),
        },
        standalone: true,
        status: None,
        quit: false,
        exit_msg: None,
    };
    if let Some(msg) = run(app)? {
        println!("{msg}");
    }
    Ok(())
}

fn new_textarea() -> TextArea<'static> {
    let mut ta = TextArea::default();
    ta.set_block(Block::bordered().title(" 貼上內容（可多行、可混貼不同格式） "));
    ta.set_cursor_line_style(Style::default());
    ta
}

/// 無論從哪個路徑離開（正常、錯誤、panic unwind），drop 時都會還原終端與 panic hook
struct TermGuard;

impl Drop for TermGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(
            io::stdout(),
            LeaveAlternateScreen,
            DisableBracketedPaste,
            crossterm::cursor::Show
        );
        let _ = std::panic::take_hook();
    }
}

fn run(mut app: App) -> Result<Option<String>> {
    // panic 時也要還原終端
    let orig_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(
            io::stdout(),
            LeaveAlternateScreen,
            DisableBracketedPaste,
            crossterm::cursor::Show
        );
        orig_hook(info);
    }));
    let _guard = TermGuard;

    enable_raw_mode()?;
    execute!(io::stdout(), EnterAlternateScreen, EnableBracketedPaste)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;

    event_loop(&mut terminal, &mut app)?;
    Ok(app.exit_msg.take())
}

fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
) -> Result<()> {
    loop {
        terminal.draw(|f| draw(f, app))?;
        match event::read()? {
            Event::Key(k) if k.kind == KeyEventKind::Press => handle_key(app, k)?,
            Event::Paste(s) => {
                if let Screen::Paste { ta, .. } = &mut app.screen {
                    let s = s.replace("\r\n", "\n").replace('\r', "\n");
                    ta.insert_str(s);
                }
            }
            _ => {}
        }
        if app.quit {
            return Ok(());
        }
    }
}

fn handle_key(app: &mut App, key: KeyEvent) -> Result<()> {
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        if app.standalone {
            app.exit_msg = Some("已取消".to_string());
        }
        app.quit = true;
        return Ok(());
    }
    let screen = std::mem::replace(&mut app.screen, Screen::Main);
    match screen {
        Screen::Main => handle_main(app, key),
        Screen::NameInput { mut buf, err } => {
            match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter => {
                    let dup_err = if app.cfg.profiles.contains_key(&buf) {
                        Some(format!("'{buf}' 已存在"))
                    } else {
                        None
                    };
                    match crate::validate_name_rules(&buf).err().or(dup_err) {
                        Some(e) => app.screen = Screen::NameInput { buf, err: Some(e) },
                        None => {
                            app.screen = Screen::Paste {
                                name: buf,
                                ta: new_textarea(),
                            }
                        }
                    }
                }
                KeyCode::Backspace => {
                    buf.pop();
                    app.screen = Screen::NameInput { buf, err: None };
                }
                KeyCode::Char(c) if c.is_ascii_alphanumeric() || c == '-' || c == '_' => {
                    buf.push(c);
                    app.screen = Screen::NameInput { buf, err };
                }
                _ => app.screen = Screen::NameInput { buf, err },
            }
        }
        Screen::ConfirmDelete { name } => match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                let is_active = app.cfg.active.as_deref() == Some(name.as_str());
                let mut ok = true;
                if is_active {
                    if let Err(e) = switcher::revert_active(&mut app.cfg) {
                        app.status = Some((format!("✘ 還原失敗: {e:#}"), true));
                        ok = false;
                    }
                }
                if ok {
                    // 鎖內重讀後再刪：app.cfg 是 TUI 開啟時的快照，期間其他 cs 行程可能已改動 config
                    match Config::update(|c| Ok(c.profiles.shift_remove(&name).is_some())) {
                        Ok((cfg, removed)) => {
                            app.cfg = cfg;
                            app.status = Some(if removed {
                                (format!("✔ 已刪除 profile '{name}'"), false)
                            } else {
                                (format!("profile '{name}' 已不存在（可能已被其他 cs 行程移除或改名）"), true)
                            });
                        }
                        Err(e) => app.status = Some((format!("✘ {e:#}"), true)),
                    }
                    let n = app.cfg.profiles.len();
                    if n > 0 && app.selected >= n {
                        app.selected = n - 1;
                    }
                }
            }
            _ => {}
        },
        Screen::Paste { name, mut ta } => {
            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('s') {
                let text = ta.lines().join("\n");
                let parsed = parser::parse(&text);
                app.screen = Screen::Preview { name, ta, parsed };
            } else if key.code == KeyCode::Esc {
                if app.standalone {
                    app.exit_msg = Some("已取消".to_string());
                    app.quit = true;
                } else {
                    app.status = Some(("已取消新增".to_string(), false));
                }
            } else {
                app.status = None;
                ta.input(key);
                app.screen = Screen::Paste { name, ta };
            }
        }
        Screen::Preview { name, ta, parsed } => match key.code {
            KeyCode::Enter | KeyCode::Char('y') => {
                if parsed.entries.is_empty() {
                    app.screen = Screen::Preview { name, ta, parsed };
                } else {
                    // 鎖內重讀後再存：名稱可能在編輯期間被其他 cs 行程佔用
                    let res = Config::update(|c| {
                        if c.profiles.contains_key(&name) {
                            bail!("'{name}' 已存在（剛被其他 cs 行程建立），換個名稱");
                        }
                        c.profiles.insert(name.clone(), parsed.entries.clone());
                        Ok(())
                    });
                    match res {
                        Ok((cfg, ())) => {
                            app.cfg = cfg;
                            let msg = format!(
                                "✔ 已建立 profile '{name}'（{} 項）",
                                parsed.entries.len()
                            );
                            if app.standalone {
                                app.exit_msg = Some(msg);
                                app.quit = true;
                            } else {
                                if let Some(i) = app.cfg.profiles.get_index_of(&name) {
                                    app.selected = i;
                                }
                                app.status = Some((msg, false));
                            }
                        }
                        Err(e) => {
                            app.status = Some((format!("✘ {e:#}"), true));
                            app.screen = Screen::Preview { name, ta, parsed };
                        }
                    }
                }
            }
            KeyCode::Char('e') => app.screen = Screen::Paste { name, ta },
            KeyCode::Esc => {
                if app.standalone {
                    app.exit_msg = Some("已取消".to_string());
                    app.quit = true;
                } else {
                    app.status = Some(("已取消新增".to_string(), false));
                }
            }
            _ => app.screen = Screen::Preview { name, ta, parsed },
        },
    }
    Ok(())
}

fn handle_main(app: &mut App, key: KeyEvent) {
    let n = app.cfg.profiles.len();
    match key.code {
        KeyCode::Char('q') | KeyCode::Esc => app.quit = true,
        KeyCode::Up | KeyCode::Char('k') => {
            app.selected = app.selected.saturating_sub(1);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if n > 0 && app.selected + 1 < n {
                app.selected += 1;
            }
        }
        KeyCode::Enter => {
            if let Some(name) = profile_at(&app.cfg, app.selected) {
                match switcher::apply_profile(&mut app.cfg, &name) {
                    Ok(r) => {
                        app.status = Some((
                            format!(
                                "✔ 已切換至 {name}（設定 {} 項，還原 {} 項）",
                                r.set.len(),
                                r.reverted.len()
                            ),
                            false,
                        ))
                    }
                    Err(e) => app.status = Some((format!("✘ {e:#}"), true)),
                }
            }
        }
        KeyCode::Char('n') => {
            app.screen = Screen::NameInput {
                buf: String::new(),
                err: None,
            }
        }
        KeyCode::Char('d') => {
            if let Some(name) = profile_at(&app.cfg, app.selected) {
                app.screen = Screen::ConfirmDelete { name };
            }
        }
        KeyCode::Char('r') => {
            if app.cfg.active.is_none() {
                app.status = Some(("目前沒有套用中的 profile".to_string(), true));
            } else {
                match switcher::revert_active(&mut app.cfg) {
                    Ok(ks) => {
                        app.status =
                            Some((format!("✔ 已還原 {} 項設定，回到未套用狀態", ks.len()), false))
                    }
                    Err(e) => app.status = Some((format!("✘ {e:#}"), true)),
                }
            }
        }
        _ => {}
    }
}

fn profile_at(cfg: &Config, idx: usize) -> Option<String> {
    cfg.profiles.get_index(idx).map(|(k, _)| k.clone())
}

fn draw(f: &mut Frame, app: &App) {
    match &app.screen {
        Screen::Main => draw_main(f, app),
        Screen::NameInput { buf, err } => {
            draw_main(f, app);
            draw_name_input(f, buf, err.as_deref());
        }
        Screen::ConfirmDelete { name } => {
            draw_main(f, app);
            draw_confirm_delete(f, app, name);
        }
        Screen::Paste { name, ta } => draw_paste(f, app, name, ta),
        Screen::Preview { name, parsed, .. } => draw_preview(f, app, name, parsed),
    }
}

fn draw_main(f: &mut Frame, app: &App) {
    let chunks = Layout::vertical([
        Constraint::Length(4),
        Constraint::Min(3),
        Constraint::Length(1),
    ])
    .split(f.area());

    let path = app
        .cfg
        .settings_path
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "（未設定）".to_string());
    let active = app
        .cfg
        .active
        .clone()
        .unwrap_or_else(|| "（無）".to_string());
    let header = Paragraph::new(vec![
        Line::from(format!("settings: {path}")),
        Line::from(vec![
            Span::raw("使用中: "),
            Span::styled(active, Style::new().green().bold()),
        ]),
    ])
    .block(
        Block::bordered().title(Span::styled(
            " cs — Claude Code profile 切換器 ",
            Style::new().yellow().bold(),
        )),
    );
    f.render_widget(header, chunks[0]);

    let body = Layout::horizontal([Constraint::Percentage(35), Constraint::Percentage(65)])
        .split(chunks[1]);

    if app.cfg.profiles.is_empty() {
        let empty = Paragraph::new("還沒有任何 profile\n\n按 n 建立第一個")
            .block(Block::bordered().title(" profiles "))
            .wrap(Wrap { trim: false });
        f.render_widget(empty, body[0]);
    } else {
        let items: Vec<ListItem> = app
            .cfg
            .profiles
            .iter()
            .map(|(name, entries)| {
                let is_active = app.cfg.active.as_deref() == Some(name.as_str());
                let marker = if is_active { "● " } else { "  " };
                let line = Line::from(vec![
                    Span::styled(
                        marker,
                        if is_active {
                            Style::new().green()
                        } else {
                            Style::new()
                        },
                    ),
                    Span::raw(format!("{name}  ({} 項)", entries.len())),
                ]);
                ListItem::new(line)
            })
            .collect();
        let list = List::new(items)
            .block(Block::bordered().title(" profiles "))
            .highlight_style(Style::new().reversed())
            .highlight_symbol("▶ ");
        let mut state = ListState::default();
        state.select(Some(app.selected.min(app.cfg.profiles.len() - 1)));
        f.render_stateful_widget(list, body[0], &mut state);
    }

    // 右側：選中 profile 的內容預覽
    let detail_block = Block::bordered().title(" 內容 ");
    if let Some((name, entries)) = app
        .cfg
        .profiles
        .get_index(app.selected.min(app.cfg.profiles.len().saturating_sub(1)))
    {
        let rows: Vec<Row> = entries
            .iter()
            .map(|(k, v)| {
                Row::new(vec![
                    Span::styled(k.clone(), Style::new().yellow()),
                    Span::raw(crate::mask_value(k, v)),
                ])
            })
            .collect();
        let table = Table::new(
            rows,
            [Constraint::Percentage(45), Constraint::Percentage(55)],
        )
        .block(detail_block.title_bottom(Line::from(format!(" {name} ")).right_aligned()));
        f.render_widget(table, body[1]);
    } else {
        f.render_widget(detail_block, body[1]);
    }

    let footer = match &app.status {
        Some((msg, is_err)) => Line::from(Span::styled(
            msg.clone(),
            if *is_err {
                Style::new().red()
            } else {
                Style::new().green()
            },
        )),
        None => Line::from(" Enter 套用 ‧ n 新增 ‧ d 刪除 ‧ r 還原 ‧ q 離開"),
    };
    f.render_widget(Paragraph::new(footer), chunks[2]);
}

fn draw_name_input(f: &mut Frame, buf: &str, err: Option<&str>) {
    let area = centered_rect(f.area(), 46, 5);
    f.render_widget(Clear, area);
    let mut lines = vec![Line::from(vec![
        Span::raw("> "),
        Span::raw(buf.to_string()),
        Span::styled("▏", Style::new().yellow()),
    ])];
    match err {
        Some(e) => lines.push(Line::from(Span::styled(e.to_string(), Style::new().red()))),
        None => lines.push(Line::from(Span::styled(
            "Enter 確認 ‧ Esc 取消",
            Style::new().dim(),
        ))),
    }
    let p = Paragraph::new(lines).block(Block::bordered().title(" 新 profile 名稱 "));
    f.render_widget(p, area);
}

fn draw_confirm_delete(f: &mut Frame, app: &App, name: &str) {
    let is_active = app.cfg.active.as_deref() == Some(name);
    let height = if is_active { 6 } else { 5 };
    let area = centered_rect(f.area(), 52, height);
    f.render_widget(Clear, area);
    let mut lines = vec![Line::from(format!("確定刪除 profile '{name}'？"))];
    if is_active {
        lines.push(Line::from(Span::styled(
            "（目前使用中，將先還原其變更）",
            Style::new().yellow(),
        )));
    }
    lines.push(Line::from(Span::styled(
        "y 確認刪除 ‧ 其他鍵取消",
        Style::new().dim(),
    )));
    let p = Paragraph::new(lines).block(
        Block::bordered()
            .title(" 刪除 ")
            .border_style(Style::new().red()),
    );
    f.render_widget(p, area);
}

/// 有 status（例如儲存失敗）時以其取代預設的按鍵提示
fn footer_line<'a>(app: &'a App, default_hint: Line<'a>) -> Line<'a> {
    match &app.status {
        Some((msg, is_err)) => Line::from(Span::styled(
            msg.clone(),
            if *is_err {
                Style::new().red()
            } else {
                Style::new().green()
            },
        )),
        None => default_hint,
    }
}

fn draw_paste(f: &mut Frame, app: &App, name: &str, ta: &TextArea) {
    let chunks = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(3),
        Constraint::Length(1),
    ])
    .split(f.area());
    let header = Paragraph::new(vec![
        Line::from(vec![
            Span::raw("新 profile: "),
            Span::styled(name.to_string(), Style::new().yellow().bold()),
        ]),
        Line::from(Span::styled(
            "支援格式：export KEY=value ／ \"KEY\": \"value\", ／ 整段 JSON（可混貼）",
            Style::new().dim(),
        )),
    ]);
    f.render_widget(header, chunks[0]);
    f.render_widget(ta, chunks[1]);
    f.render_widget(
        Paragraph::new(footer_line(
            app,
            Line::from(" Ctrl+S 解析並預覽 ‧ Esc 取消"),
        )),
        chunks[2],
    );
}

fn draw_preview(f: &mut Frame, app: &App, name: &str, parsed: &Parsed) {
    let warn_h = parsed.warnings.len().min(5) as u16;
    let chunks = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(warn_h),
        Constraint::Length(1),
    ])
    .split(f.area());

    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::raw("預覽 — profile: "),
            Span::styled(name.to_string(), Style::new().yellow().bold()),
            Span::raw(format!("（{} 項）", parsed.entries.len())),
        ])),
        chunks[0],
    );

    let rows: Vec<Row> = parsed
        .entries
        .iter()
        .map(|(k, v)| {
            Row::new(vec![
                Span::styled(k.clone(), Style::new().yellow()),
                Span::raw(v.clone()),
            ])
        })
        .collect();
    let table = Table::new(
        rows,
        [Constraint::Percentage(45), Constraint::Percentage(55)],
    )
    .header(Row::new(vec!["KEY", "VALUE"]).style(Style::new().bold().underlined()))
    .block(Block::bordered().title(" 解析結果（存入 settings.json 的 env） "));
    f.render_widget(table, chunks[1]);

    if warn_h > 0 {
        let warns: Vec<Line> = parsed
            .warnings
            .iter()
            .take(5)
            .map(|w| Line::from(Span::styled(format!("⚠ {w}"), Style::new().red())))
            .collect();
        f.render_widget(Paragraph::new(warns), chunks[2]);
    }

    let default_hint = if parsed.entries.is_empty() {
        Line::from(Span::styled(
            " 沒有可儲存的項目 — e 返回編輯 ‧ Esc 取消",
            Style::new().red(),
        ))
    } else {
        Line::from(" Enter 儲存 ‧ e 返回編輯 ‧ Esc 取消")
    };
    f.render_widget(Paragraph::new(footer_line(app, default_hint)), chunks[3]);
}

fn centered_rect(area: Rect, width: u16, height: u16) -> Rect {
    let w = width.min(area.width.saturating_sub(2));
    let h = height.min(area.height.saturating_sub(2));
    Rect {
        x: area.x + (area.width.saturating_sub(w)) / 2,
        y: area.y + (area.height.saturating_sub(h)) / 2,
        width: w,
        height: h,
    }
}
