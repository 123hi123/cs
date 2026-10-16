use crate::config::Config;
use crate::conflicts::{self, Conflict};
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
    Paste { name: String, ta: TextArea<'static>, editing: bool },
    /// armed：有警告時第一次按 Enter 只上膛，再按一次才儲存
    Preview { name: String, ta: TextArea<'static>, parsed: Parsed, editing: bool, armed: bool },
    /// 切換前的殘留衝突逐鍵詢問；decisions 與 pending 等長依序累積。
    /// reapply：編輯使用中的 profile 後重新套用（而非一般切換）
    ConflictAsk { name: String, pending: Vec<Conflict>, decisions: Vec<bool>, reapply: bool },
    /// TUI 內建的模糊過濾切換（/ 鍵）
    Filter { buf: String },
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
    /// standalone 模式下 profile 是否已儲存（cs e 據此決定要不要重新套用）
    saved: bool,
    /// 存檔後待附加到最終狀態列的 cs t 提示（重新套用可能經過衝突詢問，要等流程結束再附）
    term_hint: Option<String>,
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
        saved: false,
        term_hint: None,
    };
    if let Some(msg) = run(app)?.0 {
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
            editing: false,
        },
        standalone: true,
        status: None,
        quit: false,
        exit_msg: None,
        saved: false,
        term_hint: None,
    };
    if let Some(msg) = run(app)?.0 {
        println!("{msg}");
    }
    Ok(())
}

/// cs e <name>：帶入現有內容的編輯介面。回傳是否已儲存
pub fn run_edit(cfg: Config, name: String) -> Result<bool> {
    let Some(profile) = cfg.profiles.get(&name) else {
        anyhow::bail!("找不到 profile '{name}'（cs ls 可列出全部）");
    };
    let ta = edit_textarea(&name, profile);
    let app = App {
        cfg,
        selected: 0,
        screen: Screen::Paste {
            name,
            ta,
            editing: true,
        },
        standalone: true,
        status: None,
        quit: false,
        exit_msg: None,
        saved: false,
        term_hint: None,
    };
    let (msg, saved) = run(app)?;
    if let Some(msg) = msg {
        println!("{msg}");
    }
    Ok(saved)
}

fn new_textarea() -> TextArea<'static> {
    let mut ta = TextArea::default();
    ta.set_block(Block::bordered().title(" 貼上內容（可多行、可混貼不同格式） "));
    ta.set_cursor_line_style(Style::default());
    ta
}

fn edit_textarea(name: &str, profile: &crate::config::Profile) -> TextArea<'static> {
    // 只有能原樣解析回來的值才直接寫 KEY=value；以 { [ 開頭、帶引號或註解的值
    // 改寫成 JSON 字串字面值，避免存檔時被改寫或略過
    let quoted = |k: &str, v: &str| format!("{k}={}", serde_json::to_string(v).unwrap_or_default());
    let mut lines: Vec<String> = profile
        .iter()
        .map(|(k, v)| {
            let plain = format!("{k}={v}");
            let back = parser::parse(&plain);
            if !v.is_empty() && back.entries.len() == 1 && back.entries.get(k) == Some(v) {
                plain
            } else {
                quoted(k, v)
            }
        })
        .collect();
    // 跨行的判斷（例如斷行接回）逐行看不出來：整份讀不回原樣、或會跳警告，就全部改用字面值
    let back = parser::parse(&lines.join("\n"));
    if back.entries != *profile || !back.warnings.is_empty() {
        lines = profile.iter().map(|(k, v)| quoted(k, v)).collect();
    }
    let mut ta = TextArea::new(lines);
    ta.set_block(Block::bordered().title(format!(" 編輯 {name}（KEY=value，一行一項，可增刪改） ")));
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
        // panic 中途不能動 hook，否則二次 panic 會直接 abort
        if !std::thread::panicking() {
            let _ = std::panic::take_hook();
        }
    }
}

fn run(mut app: App) -> Result<(Option<String>, bool)> {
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
    Ok((app.exit_msg.take(), app.saved))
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
                    app.status = None;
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
        } else if let Screen::ConflictAsk { name, reapply: true, .. } = &app.screen {
            let hint = app.term_hint.take().unwrap_or_default();
            app.exit_msg = Some(format!(
                "已儲存 '{name}'，但未重新套用：settings.json 仍是舊內容（執行 cs {name} 套用）{hint}"
            ));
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
                                editing: false,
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
                    match Config::update(|c| {
                        c.masks.shift_remove(&name);
                        Ok(c.profiles.shift_remove(&name).is_some())
                    }) {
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
        Screen::Paste { name, mut ta, editing } => {
            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('s') {
                let text = ta.lines().join("\n");
                let parsed = parser::parse(&text);
                app.screen = Screen::Preview { name, ta, parsed, editing, armed: false };
            } else if key.code == KeyCode::Esc {
                if app.standalone {
                    app.exit_msg = Some("已取消".to_string());
                    app.quit = true;
                } else {
                    app.status = Some(("已取消".to_string(), false));
                }
            } else {
                app.status = None;
                ta.input(key);
                app.screen = Screen::Paste { name, ta, editing };
            }
        }
        Screen::Preview { name, ta, parsed, editing, armed } => match key.code {
            KeyCode::Enter | KeyCode::Char('y') => {
                if parsed.entries.is_empty() {
                    app.screen = Screen::Preview { name, ta, parsed, editing, armed };
                } else if !parsed.warnings.is_empty() && !armed {
                    // 有警告（例如值疑似被斷行）時不允許一鍵存檔，先讓使用者看過
                    app.status = Some((
                        format!(
                            "⚠ 有 {} 則警告，確認數值無誤再按一次 Enter 儲存（e 返回編輯）",
                            parsed.warnings.len()
                        ),
                        true,
                    ));
                    app.screen = Screen::Preview { name, ta, parsed, editing, armed: true };
                } else {
                    // 鎖內重讀後再存：名稱可能在編輯期間被其他 cs 行程佔用/移除
                    let res = Config::update(|c| {
                        if editing {
                            let Some(p) = c.profiles.get_mut(&name) else {
                                bail!("'{name}' 已不存在（可能被其他 cs 行程移除或改名）");
                            };
                            let keys_changed = !crate::config::same_keys(p, &parsed.entries);
                            *p = parsed.entries.clone();
                            // 鍵集合變了，舊的遮蔽決定（以鍵名記錄）可能不再適用，重新詢問
                            if keys_changed {
                                c.masks.shift_remove(&name);
                            }
                        } else {
                            if c.profiles.contains_key(&name) {
                                bail!("'{name}' 已存在（剛被其他 cs 行程建立），換個名稱");
                            }
                            c.profiles.insert(name.clone(), parsed.entries.clone());
                        }
                        Ok(())
                    });
                    match res {
                        Ok((cfg, ())) => {
                            app.cfg = cfg;
                            app.saved = true;
                            let verb = if editing { "更新" } else { "建立" };
                            let msg = format!(
                                "✔ 已{verb} profile '{name}'（{} 項）",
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
                                if std::env::var(crate::terminal::ENV_PROFILE)
                                    .is_ok_and(|p| p == name)
                                {
                                    app.term_hint = Some(format!("；⚠ 本終端需重跑 cs t {name}"));
                                }
                                // 編輯只存進 config.json；使用中的 profile 要重新套用，settings.json 才會跟上
                                if editing && app.cfg.active.as_deref() == Some(name.as_str()) {
                                    start_switch(app, &name, true);
                                } else {
                                    flush_term_hint(app);
                                }
                            }
                        }
                        Err(e) => {
                            app.status = Some((format!("✘ {e:#}"), true));
                            app.screen = Screen::Preview { name, ta, parsed, editing, armed };
                        }
                    }
                }
            }
            KeyCode::Char('e') => {
                app.status = None;
                app.screen = Screen::Paste { name, ta, editing };
            }
            KeyCode::Esc => {
                if app.standalone {
                    app.exit_msg = Some("已取消".to_string());
                    app.quit = true;
                } else {
                    app.status = Some(("已取消".to_string(), false));
                }
            }
            _ => app.screen = Screen::Preview { name, ta, parsed, editing, armed },
        },
        Screen::ConflictAsk { name, pending, mut decisions, reapply } => match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter | KeyCode::Char('n')
            | KeyCode::Char('N') => {
                let mask = match key.code {
                    KeyCode::Char('y') | KeyCode::Char('Y') => true,
                    KeyCode::Char('n') | KeyCode::Char('N') => false,
                    _ => pending[decisions.len()].default_mask,
                };
                decisions.push(mask);
                if decisions.len() < pending.len() {
                    app.screen = Screen::ConflictAsk { name, pending, decisions, reapply };
                } else {
                    let res = Config::update(|c| {
                        let m = c.masks.entry(name.clone()).or_default();
                        for (conf, mask) in pending.iter().zip(&decisions) {
                            m.insert(conf.key.clone(), *mask);
                        }
                        Ok(())
                    });
                    match res {
                        Ok((cfg, ())) => {
                            app.cfg = cfg;
                            do_switch(app, &name, reapply);
                        }
                        Err(e) => {
                            app.status = Some((switch_error(&name, reapply, &e), true));
                            flush_term_hint(app);
                        }
                    }
                }
            }
            KeyCode::Esc => {
                app.status = Some(if reapply {
                    (
                        format!("已儲存 '{name}'，但未重新套用：settings.json 仍是舊內容（Enter 套用）"),
                        true,
                    )
                } else {
                    ("已取消切換".to_string(), false)
                });
                flush_term_hint(app);
            }
            _ => app.screen = Screen::ConflictAsk { name, pending, decisions, reapply },
        },
        Screen::Filter { mut buf } => match key.code {
            KeyCode::Esc => {}
            KeyCode::Enter => {
                let hits = filter_hits(&app.cfg, &buf);
                if let Some(name) = hits.first() {
                    let name = name.clone();
                    if let Some(i) = app.cfg.profiles.get_index_of(&name) {
                        app.selected = i;
                    }
                    start_switch(app, &name, false);
                } else {
                    app.status = Some((format!("沒有符合 '{buf}' 的 profile"), true));
                }
            }
            KeyCode::Backspace => {
                buf.pop();
                app.screen = Screen::Filter { buf };
            }
            KeyCode::Char(c) if c.is_ascii_alphanumeric() || c == '-' || c == '_' => {
                buf.push(c);
                app.screen = Screen::Filter { buf };
            }
            _ => app.screen = Screen::Filter { buf },
        },
    }
    Ok(())
}

/// 依 fuzzy 匹配強度排序的候選清單
fn filter_hits(cfg: &Config, query: &str) -> Vec<String> {
    if query.is_empty() {
        return cfg.profiles.keys().cloned().collect();
    }
    let mut hits: Vec<(u8, String)> = cfg
        .profiles
        .keys()
        .filter_map(|n| crate::fuzzy::tier(n, query).map(|t| (t, n.clone())))
        .collect();
    hits.sort_by_key(|(t, _)| *t);
    hits.into_iter().map(|(_, n)| n).collect()
}

/// 切換入口：先查未決衝突，有就進入詢問畫面，沒有就直接切
fn start_switch(app: &mut App, name: &str, reapply: bool) {
    match conflicts::plan_unresolved(&app.cfg, name) {
        Ok(pending) if pending.is_empty() => do_switch(app, name, reapply),
        Ok(pending) => {
            app.screen = Screen::ConflictAsk {
                name: name.to_string(),
                pending,
                decisions: Vec::new(),
                reapply,
            };
        }
        Err(e) => {
            app.status = Some((switch_error(name, reapply, &e), true));
            flush_term_hint(app);
        }
    }
}

/// 重新套用失敗時要講清楚 profile 其實已經存好了
fn switch_error(name: &str, reapply: bool, e: &anyhow::Error) -> String {
    if reapply {
        format!("✘ 已儲存 '{name}'，但重新套用失敗：{e:#}")
    } else {
        format!("✘ {e:#}")
    }
}

/// 把存檔時記下的 cs t 提示附到目前的狀態列
fn flush_term_hint(app: &mut App) {
    if let Some(hint) = app.term_hint.take() {
        if let Some((s, _)) = app.status.as_mut() {
            s.push_str(&hint);
        }
    }
}

fn do_switch(app: &mut App, name: &str, reapply: bool) {
    match switcher::apply_profile(&mut app.cfg, name) {
        Ok(r) => {
            let masked = if r.masked.is_empty() {
                String::new()
            } else {
                format!("，遮蔽 {} 項", r.masked.len())
            };
            let verb = if reapply {
                "已更新並重新套用"
            } else {
                "已切換至"
            };
            app.status = Some((
                format!(
                    "✔ {verb} {name}（設定 {} 項，還原 {} 項{masked}）",
                    r.set.len(),
                    r.reverted.len()
                ),
                false,
            ));
        }
        Err(e) => app.status = Some((switch_error(name, reapply, &e), true)),
    }
    flush_term_hint(app);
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
                start_switch(app, &name, false);
            }
        }
        KeyCode::Char('/') => {
            app.screen = Screen::Filter { buf: String::new() };
        }
        KeyCode::Char('e') => {
            if let Some(name) = profile_at(&app.cfg, app.selected) {
                app.status = None;
                let ta = edit_textarea(&name, &app.cfg.profiles[&name]);
                app.screen = Screen::Paste {
                    name,
                    ta,
                    editing: true,
                };
            }
        }
        KeyCode::Char('u') => {
            if let Some(name) = profile_at(&app.cfg, app.selected) {
                match switcher::update_profile_from_env(&mut app.cfg, &name) {
                    Ok(r) => {
                        let n = app.cfg.profiles.get(&name).map(|p| p.len()).unwrap_or(0);
                        app.status = Some((
                            format!(
                                "✔ 已把 '{name}' 更新成目前 env（{n} 項：+{} ~{} -{}）",
                                r.added.len(),
                                r.changed.len(),
                                r.removed.len()
                            ),
                            false,
                        ));
                    }
                    Err(e) => app.status = Some((format!("✘ {e:#}"), true)),
                }
            }
        }
        KeyCode::Char('n') => {
            app.status = None;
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
    // 窄到放不下任何內容時不畫（ratatui 在 2 欄寬換行全形字會越界）
    if f.area().width < 4 || f.area().height < 4 {
        return;
    }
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
        Screen::Paste { name, ta, .. } => draw_paste(f, app, name, ta),
        Screen::Preview { name, parsed, .. } => draw_preview(f, app, name, parsed),
        Screen::ConflictAsk { name, pending, decisions, reapply } => {
            draw_main(f, app);
            draw_conflict_ask(f, name, pending, decisions, *reapply);
        }
        Screen::Filter { buf } => {
            draw_main(f, app);
            draw_filter(f, app, buf);
        }
    }
}

fn draw_conflict_ask(
    f: &mut Frame,
    name: &str,
    pending: &[Conflict],
    decisions: &[bool],
    reapply: bool,
) {
    let idx = decisions.len().min(pending.len().saturating_sub(1));
    let c = &pending[idx];
    let esc = if reapply { "Esc 暫不套用" } else { "Esc 取消切換" };
    let hint = if c.default_mask {
        format!("y/Enter 遮蔽（套用時暫時移除，切走自動還原）‧ n 保留 ‧ {esc}")
    } else {
        format!("y 遮蔽（套用時暫時移除，切走自動還原）‧ n/Enter 保留 ‧ {esc}")
    };
    let lines = vec![
        Line::from(format!("切換到 '{name}' 後會殘留衝突設定（{}/{}）", idx + 1, pending.len())),
        Line::from(""),
        Line::from(vec![
            Span::styled(c.key.clone(), Style::new().yellow().bold()),
            Span::raw(format!(" = {}", c.display_value)),
        ]),
        Line::from(Span::styled(
            format!("衝突：{}", c.reason),
            Style::new().red(),
        )),
        Line::from(format!("（profile 內含 {}）", c.trigger)),
        Line::from(""),
        Line::from(Span::styled(hint, Style::new().dim())),
    ];
    let p = Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .block(
            Block::bordered()
                .title(" 殘留衝突 ")
                .border_style(Style::new().yellow()),
        );
    // 高度依實際換行結果算（框寬與 centered_rect 一致），說明較長時操作提示才不會被擠出框外
    let width: u16 = 66;
    let inner = width.min(f.area().width.saturating_sub(2)).saturating_sub(2);
    let rows = u16::try_from(p.line_count(inner)).unwrap_or(u16::MAX);
    let area = centered_rect(f.area(), width, rows);
    f.render_widget(Clear, area);
    f.render_widget(p, area);
}

/// lines 在寬度 width 內換行後的實際行數
fn wrapped_rows(lines: &[Line], width: u16) -> u16 {
    let p = Paragraph::new(lines.to_vec()).wrap(Wrap { trim: false });
    u16::try_from(p.line_count(width.max(1))).unwrap_or(u16::MAX)
}

/// 頁尾（狀態訊息或按鍵提示）換行後的高度，最多 3 行
fn footer_height(line: &Line, width: u16) -> u16 {
    wrapped_rows(std::slice::from_ref(line), width).clamp(1, 3)
}

fn draw_filter(f: &mut Frame, app: &App, buf: &str) {
    let hits = filter_hits(&app.cfg, buf);
    let h = (hits.len().min(8) + 4) as u16;
    let area = centered_rect(f.area(), 46, h);
    f.render_widget(Clear, area);
    let mut lines = vec![Line::from(vec![
        Span::raw("/ "),
        Span::raw(buf.to_string()),
        Span::styled("▏", Style::new().yellow()),
    ])];
    for (i, name) in hits.iter().take(8).enumerate() {
        let style = if i == 0 {
            Style::new().green().bold()
        } else {
            Style::new()
        };
        lines.push(Line::from(Span::styled(
            format!("{} {name}", if i == 0 { "▶" } else { " " }),
            style,
        )));
    }
    if hits.is_empty() {
        lines.push(Line::from(Span::styled("（無符合）", Style::new().red())));
    }
    lines.push(Line::from(Span::styled(
        "Enter 切換到第一個 ‧ Esc 取消",
        Style::new().dim(),
    )));
    let p = Paragraph::new(lines).block(Block::bordered().title(" 模糊搜尋 "));
    f.render_widget(p, area);
}

fn draw_main(f: &mut Frame, app: &App) {
    let footer = footer_line(
        app,
        Line::from(" Enter 套用 ‧ / 搜尋 ‧ n 新增 ‧ e 編輯 ‧ u 更新自 env ‧ d 刪除 ‧ r 還原 ‧ q 離開"),
    );
    let chunks = Layout::vertical([
        Constraint::Length(4),
        Constraint::Min(3),
        Constraint::Length(footer_height(&footer, f.area().width)),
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

    f.render_widget(Paragraph::new(footer).wrap(Wrap { trim: false }), chunks[2]);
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
    let footer = footer_line(app, Line::from(" Ctrl+S 解析並預覽 ‧ Esc 取消"));
    let chunks = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(3),
        Constraint::Length(footer_height(&footer, f.area().width)),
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
    f.render_widget(Paragraph::new(footer).wrap(Wrap { trim: false }), chunks[2]);
}

fn draw_preview(f: &mut Frame, app: &App, name: &str, parsed: &Parsed) {
    // 警告（紅）在前、提示（黃）在後；長訊息會換行，高度依換行後的行數算
    let msgs: Vec<Line> = parsed
        .warnings
        .iter()
        .map(|w| Line::from(Span::styled(format!("⚠ {w}"), Style::new().red())))
        .chain(
            parsed
                .notices
                .iter()
                .map(|n| Line::from(Span::styled(format!("ℹ {n}"), Style::new().yellow()))),
        )
        .collect();
    let warn_h = if msgs.is_empty() {
        0
    } else {
        wrapped_rows(&msgs, f.area().width).min(8)
    };
    let default_hint = if parsed.entries.is_empty() {
        Line::from(Span::styled(
            " 沒有可儲存的項目 — e 返回編輯 ‧ Esc 取消",
            Style::new().red(),
        ))
    } else if parsed.warnings.is_empty() {
        Line::from(" Enter 儲存 ‧ e 返回編輯 ‧ Esc 取消")
    } else {
        Line::from(Span::styled(
            " 有警告：確認後按 Enter 兩次儲存 ‧ e 返回編輯 ‧ Esc 取消",
            Style::new().yellow(),
        ))
    };
    let footer = footer_line(app, default_hint);
    let chunks = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(warn_h),
        Constraint::Length(footer_height(&footer, f.area().width)),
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
            // 憑證長度放在前面：值太長被表格截掉時，仍看得出是否少了一段
            let shown = if crate::is_sensitive_key(k) {
                format!("（{} 字元）{v}", v.chars().count())
            } else {
                v.clone()
            };
            Row::new(vec![
                Span::styled(k.clone(), Style::new().yellow()),
                Span::raw(shown),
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
        f.render_widget(Paragraph::new(msgs).wrap(Wrap { trim: false }), chunks[2]);
    }

    f.render_widget(Paragraph::new(footer).wrap(Wrap { trim: false }), chunks[3]);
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

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;

    #[test]
    fn edit_textarea_round_trips_tricky_values() {
        let profile: crate::config::Profile = [
            ("CLAUDE_CODE_EXTRA_BODY", r#"{"service_tier":"priority"}"#),
            ("LIST", "[a]"),
            ("QUOTED", r#""keep the quotes""#),
            ("WITH_COMMENT", "abc # not a comment"),
            ("ANTHROPIC_BASE_URL", "https://x.example/#frag"),
            ("PLAIN", "1"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let ta = edit_textarea("p", &profile);
        let parsed = parser::parse(&ta.lines().join("\n"));
        assert_eq!(parsed.entries, profile);
        assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
    }

    #[test]
    fn edit_textarea_round_trips_empty_value_after_long_token() {
        let profile: crate::config::Profile = [
            ("ANTHROPIC_BASE_URL", "https://relay.example.com"),
            ("ANTHROPIC_AUTH_TOKEN", "sk-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            ("ANTHROPIC_API_KEY", ""),
            ("API_TIMEOUT_MS", "600000"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let ta = edit_textarea("p", &profile);
        let parsed = parser::parse(&ta.lines().join("\n"));
        assert_eq!(parsed.entries, profile);
        assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
    }

    #[test]
    fn edit_textarea_no_warning_for_lowercase_key_after_longest_line() {
        let profile: crate::config::Profile = [
            ("ANTHROPIC_BASE_URL", "https://relay.example.com"),
            ("ANTHROPIC_AUTH_TOKEN", "sk-0123456789abcdef0123456789abcdef0123456789abcdef"),
            ("https_proxy", "http://127.0.0.1:7890"),
            ("no_proxy", "localhost"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let ta = edit_textarea("p", &profile);
        let parsed = parser::parse(&ta.lines().join("\n"));
        assert_eq!(parsed.entries, profile);
        assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
    }

    #[test]
    fn tiny_terminal_does_not_panic() {
        let mut app = App {
            cfg: Config::default(),
            selected: 0,
            screen: Screen::Preview {
                name: "p".to_string(),
                ta: new_textarea(),
                parsed: parser::parse("ANTHROPIC_AUTH_TOKEN=\"sk-a\nb\""),
                editing: false,
                armed: false,
            },
            standalone: false,
            status: None,
            quit: false,
            exit_msg: None,
            saved: false,
            term_hint: None,
        };
        for w in 1..12 {
            for h in 1..12 {
                let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
                term.draw(|f| draw(f, &app)).unwrap();
            }
        }
        app.screen = Screen::Main;
        let mut term = Terminal::new(TestBackend::new(2, 40)).unwrap();
        term.draw(|f| draw(f, &app)).unwrap();
    }

    #[test]
    fn conflict_dialog_hint_always_visible() {
        let conflict = Conflict {
            key: "ANTHROPIC_AUTH_TOKEN".to_string(),
            trigger: "ANTHROPIC_BASE_URL".to_string(),
            reason: "profile 沒有設定憑證，殘留的 ANTHROPIC_AUTH_TOKEN 會被送往新端點，對方不認得就會 401；建議用 cs e 補上該端點的 token".to_string(),
            display_value: "sk-O…rstu（42 字元）".to_string(),
            default_mask: false,
        };
        for width in 30..=120 {
            let mut term = Terminal::new(TestBackend::new(width, 40)).unwrap();
            term.draw(|f| draw_conflict_ask(f, "relay", std::slice::from_ref(&conflict), &[], true))
                .unwrap();
            let text: String = term
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|c| c.symbol())
                .collect();
            // 全形字在 buffer 裡會補一格空白
            assert!(text.replace(' ', "").contains("暫不套用"), "width {width}");
        }
    }
}
