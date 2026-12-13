//! cs token：在目前終端設定 CLAUDE_CODE_OAUTH_TOKEN，等同手打
//! `export CLAUDE_CODE_OAUTH_TOKEN="…"`；沒給 token 就提示貼上。
//!
//! 與 cs t 相同，子行程改不了父 shell 的環境：wrapper 攔截 `cs token ...`，
//! 把本模組經 --emit 印到 stdout 的 shell 碼 eval 進目前 shell。
//! 所以 stdout 只能輸出 shell 碼，提示與訊息一律走 stderr。

use crate::config::{Config, Profile};
use crate::terminal::{self, Shell};
use anyhow::{bail, Context, Result};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use serde_json::Value;
use std::io::{self, IsTerminal, Read};
use std::time::Duration;

const ENV_TOKEN: &str = "CLAUDE_CODE_OAUTH_TOKEN";
const USAGE: &str = "用法: cs token [<token>]";

pub fn cmd_token(args: &[String]) -> Result<()> {
    let mut arg: Option<&str> = None;
    let mut emit: Option<Shell> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--emit" => emit = Some(terminal::parse_emit(it.next())?),
            s if s.starts_with('-') => bail!("未知參數 '{s}'（{USAGE}）"),
            s => {
                if arg.is_some() {
                    bail!("參數過多（{USAGE}；token 不含空白，請確認沒有被斷開）");
                }
                arg = Some(s);
            }
        }
    }
    // 先檢查再提示：沒有 wrapper 時問了 token 也設定不進目前的 shell
    let Some(sh) = emit else {
        bail!(
            "cs token 需要 shell 整合才能修改目前終端的環境。\n\
             已裝過整合：開新終端即可（cs token 是新指令，這個終端載入的還是舊版 wrapper）。\n\
             還沒裝過：{}",
            terminal::INTEGRATION_HELP
        );
    };
    // config 只用來給提示，讀不到（損壞）也不影響設定 token
    let cfg = Config::load().ok();
    let raw = match arg.filter(|a| !a.trim().is_empty()) {
        Some(a) => a.to_string(),
        None => read_token(cfg.as_ref())?,
    };
    let (token, joined) = clean_token(&raw)?;

    println!("{}", sh.export_line(ENV_TOKEN, &token));

    eprintln!(
        "✔ 已在本終端設定 {ENV_TOKEN} = {}",
        crate::mask_value(ENV_TOKEN, &token)
    );
    if joined {
        eprintln!("⚠ 內容有多行（疑似被終端機斷行），已接成一個 token，請確認長度");
    }
    if let Some(cfg) = &cfg {
        warn_overridden(cfg, &token);
    }
    Ok(())
}

/// 沒給 token 參數：互動終端就提示貼上，否則從 stdin 讀（cs token < 檔案）
fn read_token(cfg: Option<&Config>) -> Result<String> {
    if !io::stdin().is_terminal() {
        let mut s = String::new();
        io::stdin()
            .read_to_string(&mut s)
            .context("無法從 stdin 讀取 token")?;
        return Ok(s);
    }
    // 'token' 成為保留字之前建立、名為 token 的 profile 給脫困指引
    if cfg.is_some_and(|c| c.profiles.contains_key("token")) {
        eprintln!(
            "偵測到名為 'token' 的 profile：'token' 已成為設定 OAuth token 的指令，無法再用 `cs token` 切換它。\n\
             可用 `cs r token <新名稱>` 將它改名，或執行 cs 在 TUI 中切換。"
        );
    }
    prompt()
}

/// 不支援 bracketed paste 的終端（如 Windows）貼上多行內容時，換行會變成夾在一連串
/// 按鍵中的 Enter。Enter 之後這段時間內還有輸入進來，就是貼上內容裡的換行，
/// 不是使用者按下的 Enter。
const PASTE_GAP: Duration = Duration::from_millis(50);

/// 無論從哪個路徑離開（送出、取消、錯誤、panic unwind），drop 時都會還原終端
struct RawGuard;

impl Drop for RawGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        let _ = crossterm::execute!(io::stderr(), event::DisableBracketedPaste);
        let _ = disable_raw_mode();
        // 結束「已輸入 N 字元」那一行
        eprintln!();
    }
}

/// 提示貼上 token。輸入不回顯（只顯示字元數），避免 token 留在螢幕與捲動紀錄。
///
/// 用 raw mode 逐事件讀而不是讀一行：token 比終端寬，從終端機或 TUI 複製時常被
/// 硬換行切成多行，逐行讀只會拿到第一行（被截斷的 token），剩下的還會留在輸入
/// 緩衝區被 shell 當成下一個指令。
fn prompt() -> Result<String> {
    eprintln!("貼上 OAuth token 後按 Enter（輸入不會顯示；Esc 取消）");
    enable_raw_mode().context("無法切換終端模式")?;
    let _guard = RawGuard;
    eprint!("> ");
    // 讓終端把貼上的內容整段（含換行）包成一個事件送來。
    // Windows 的 crossterm 不解析 bracketed paste，改由 PASTE_GAP 判斷。
    #[cfg(unix)]
    crossterm::execute!(io::stderr(), event::EnableBracketedPaste)?;

    let mut buf = String::new();
    let mut entered = false;
    loop {
        if entered && !event::poll(PASTE_GAP)? {
            return Ok(buf);
        }
        match event::read()? {
            Event::Paste(s) => buf.push_str(&s),
            Event::Key(k) if k.kind == KeyEventKind::Press => {
                // Windows 的 AltGr 會回報成 Ctrl+Alt，不能當成 Ctrl 組合鍵
                let ctrl = k.modifiers.contains(KeyModifiers::CONTROL)
                    && !k.modifiers.contains(KeyModifiers::ALT);
                match k.code {
                    KeyCode::Enter => {
                        // 先當成內容裡的換行記下來，下一輪沒有後續輸入才算送出
                        buf.push('\n');
                        entered = true;
                        continue;
                    }
                    KeyCode::Esc => bail!("已取消"),
                    KeyCode::Char('c') if ctrl => bail!("已取消"),
                    KeyCode::Char('u') if ctrl => buf.clear(),
                    KeyCode::Char(_) if ctrl => continue,
                    KeyCode::Char(c) => buf.push(c),
                    KeyCode::Backspace => {
                        buf.pop();
                    }
                    _ => continue,
                }
            }
            // 按鍵放開等事件不是內容，不影響「Enter 之後有沒有後續輸入」的判斷
            _ => continue,
        }
        entered = false;
        // 尾端空白用來蓋掉字數變少時殘留的字
        eprint!("\r> 已輸入 {} 字元   ", visible_len(&buf));
    }
}

fn visible_len(s: &str) -> usize {
    s.chars().filter(|c| !c.is_whitespace()).count()
}

/// 把貼上／傳入的內容整理成純 token，回傳 (token, 是否由多行接回)。
///
/// token 不含空白，所以空白與換行一律是複製時混入的（終端機硬換行、縮排），直接
/// 去掉。除了單純的 token，也接受整行指派：`export CLAUDE_CODE_OAUTH_TOKEN="…"`、
/// JSON 片段 `"CLAUDE_CODE_OAUTH_TOKEN": "…",`。
///
/// 結果會被 wrapper eval 進 shell，只放行可見的 ASCII 字元（真正的 token 也只有這些）。
fn clean_token(raw: &str) -> Result<(String, bool)> {
    let joined = raw.trim().contains(['\n', '\r']);
    let compact: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    let mut v = compact.as_str();
    if let Some(i) = v.find(ENV_TOKEN) {
        v = &v[i + ENV_TOKEN.len()..];
        // "KEY": … 的鍵尾引號（後面沒接分隔符的引號是值的開頭，留著）
        if let Some(rest) = v
            .strip_prefix(['"', '\''])
            .filter(|r| r.starts_with([':', '=']))
        {
            v = rest;
        }
        v = v.strip_prefix([':', '=']).unwrap_or(v);
    }
    v = v.trim_end_matches([',', ';']);
    for q in ['"', '\''] {
        if let Some(inner) = v.strip_prefix(q).and_then(|s| s.strip_suffix(q)) {
            v = inner;
            break;
        }
    }
    if v.is_empty() {
        bail!("沒有輸入 token");
    }
    if let Some(c) = v.chars().find(|c| !c.is_ascii_graphic()) {
        bail!("內容含有不該出現在 token 裡的字元 {c:?}，請確認複製的內容");
    }
    // 混進了別的指派或沒去乾淨的引號（base64 的 '=' 只會出現在結尾）
    if v.contains(['"', '\'']) || v.trim_end_matches('=').contains('=') {
        bail!("內容不像單一個 token（含引號或等號），請只貼 token 本身，或整行 export {ENV_TOKEN}=…");
    }
    Ok((v.to_string(), joined))
}

/// settings.json 的 env 優先於 shell 環境變數：有同名鍵會蓋過剛 export 的值；
/// 有衝突鍵（第三方憑證／端點）則 token 不會被採用，甚至被送往該端點。逐鍵警告。
fn warn_overridden(cfg: &Config, token: &str) {
    let Some(path) = &cfg.settings_path else { return };
    let Ok(settings) = crate::switcher::load_settings(path) else {
        return;
    };
    let Some(Value::Object(env)) = settings.get("env") else {
        return;
    };
    let mut lines: Vec<String> = Vec::new();
    if env.get(ENV_TOKEN).is_some_and(|v| v.as_str() != Some(token)) {
        lines.push(format!("  {ENV_TOKEN} — settings.json 已有不同的值，會蓋過這次設定的 token"));
    }
    let probe = Profile::from([(ENV_TOKEN.to_string(), token.to_string())]);
    for c in crate::conflicts::find(&probe, env) {
        lines.push(format!("  {} = {} — {}", c.key, c.display_value, c.reason));
    }
    if lines.is_empty() {
        return;
    }
    eprintln!("⚠ 全域 settings.json 的 env 優先於 shell 環境變數，其中有與這個 token 衝突的鍵：");
    for l in &lines {
        eprintln!("{l}");
    }
    // cs off 只會拿掉使用中 profile 帶進來的鍵，沒有套用 profile 時幫不上忙
    let fix = if cfg.active.is_some() {
        "先用 cs off 還原目前的 profile，或編輯 settings.json 移除這些鍵"
    } else {
        "請編輯 settings.json 移除這些鍵"
    };
    eprintln!("  要讓 token 生效，{fix}");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean(raw: &str) -> String {
        clean_token(raw).unwrap().0
    }

    #[test]
    fn bare_token_trimmed() {
        assert_eq!(clean_token("  sk-ant-oat01-Ab_9\n").unwrap(), ("sk-ant-oat01-Ab_9".into(), false));
    }

    #[test]
    fn hard_wrapped_token_rejoined() {
        // 從終端機複製：行尾補空白、續行有縮排，換行可能是 \n、\r\n 或 \r
        for raw in ["sk-ant-oat01-AAAA  \n  BBBB\n", "sk-ant-oat01-AAAA\r\nBBBB", "sk-ant-oat01-AAAA\rBBBB"] {
            assert_eq!(clean_token(raw).unwrap(), ("sk-ant-oat01-AAAABBBB".into(), true), "{raw:?}");
        }
    }

    #[test]
    fn surrounding_quotes_stripped() {
        assert_eq!(clean("\"sk-ant-oat01-x\""), "sk-ant-oat01-x");
        assert_eq!(clean("'sk-ant-oat01-x'"), "sk-ant-oat01-x");
    }

    #[test]
    fn whole_assignment_accepted() {
        for raw in [
            "export CLAUDE_CODE_OAUTH_TOKEN=\"sk-ant-oat01-x\"",
            "export CLAUDE_CODE_OAUTH_TOKEN=sk-ant-oat01-x",
            "CLAUDE_CODE_OAUTH_TOKEN='sk-ant-oat01-x';",
            "\"CLAUDE_CODE_OAUTH_TOKEN\": \"sk-ant-oat01-x\",",
            "$env:CLAUDE_CODE_OAUTH_TOKEN = 'sk-ant-oat01-x'",
            "set -gx CLAUDE_CODE_OAUTH_TOKEN 'sk-ant-oat01-x'",
        ] {
            assert_eq!(clean(raw), "sk-ant-oat01-x", "{raw}");
        }
    }

    #[test]
    fn single_line_assignment_is_not_reported_as_joined() {
        // export 後面的空白不是斷行
        assert!(!clean_token("export CLAUDE_CODE_OAUTH_TOKEN=sk-ant-oat01-x").unwrap().1);
    }

    #[test]
    fn wrapped_assignment_rejoined() {
        let raw = "export CLAUDE_CODE_OAUTH_TOKEN=\"sk-ant-oat01-AAAA\nBBBB\"\n";
        assert_eq!(clean_token(raw).unwrap(), ("sk-ant-oat01-AAAABBBB".into(), true));
    }

    #[test]
    fn base64_padding_kept() {
        assert_eq!(clean("abc+/def=="), "abc+/def==");
    }

    #[test]
    fn empty_rejected() {
        for raw in ["", "  \n", "\"\"", "export CLAUDE_CODE_OAUTH_TOKEN="] {
            assert!(clean_token(raw).is_err(), "{raw:?}");
        }
    }

    #[test]
    fn several_assignments_rejected() {
        // 貼了不只一項：接起來不會是有效的 token，不能默默 export 出去
        assert!(clean_token("export CLAUDE_CODE_OAUTH_TOKEN=\"a\"\nexport ANTHROPIC_BASE_URL=\"b\"").is_err());
        assert!(clean_token("CLAUDE_CODE_OAUTH_TOKEN=a\nANTHROPIC_BASE_URL=b").is_err());
    }

    #[test]
    fn non_token_characters_rejected() {
        // 結果會被 eval：控制字元、非 ASCII（含 PowerShell 會當成引號的彎引號）一律擋下
        for raw in ["sk-\u{1b}[31m", "sk-ant\u{2019}; calc", "權杖", "sk-\0x"] {
            assert!(clean_token(raw).is_err(), "{raw:?}");
        }
    }

    #[test]
    fn error_does_not_echo_token() {
        let err = clean_token("sk-ant-oat01-SECRETSECRET=x=y").unwrap_err().to_string();
        assert!(!err.contains("SECRET"));
    }
}
