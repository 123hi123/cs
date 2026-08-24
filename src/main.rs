mod config;
mod parser;
mod switcher;
mod tui;
mod update;

use anyhow::{bail, Context, Result};
use config::Config;
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;

pub const RESERVED: &[&str] = &[
    "ls", "n", "d", "r", "help", "off", "update", "-h", "--help", "-V", "--version",
];

fn main() {
    if let Err(e) = run() {
        eprintln!("錯誤: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // 純資訊命令不碰 config，config.json 損壞時也要能看說明
    match args.first().map(String::as_str) {
        Some("help" | "-h" | "--help") => {
            print_usage();
            return Ok(());
        }
        Some("-V" | "--version") => {
            println!("cs {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Some("update") => return update::cmd_update(),
        _ => {}
    }
    let mut cfg = Config::load()?;
    match args.first().map(String::as_str) {
        None => {
            ensure_init(&mut cfg)?;
            tui::run_main(cfg)
        }
        Some("ls") => cmd_ls(&cfg),
        Some("n") => {
            let name = args
                .get(1)
                .cloned()
                .context("用法: cs n <名稱>")?;
            validate_new_name(&cfg, &name)?;
            tui::run_new(cfg, name)
        }
        Some("d") => {
            let name = args
                .get(1)
                .cloned()
                .context("用法: cs d <名稱>")?;
            cmd_delete(&mut cfg, &name)
        }
        Some("r") => {
            let (old, new) = match (args.get(1), args.get(2)) {
                (Some(o), Some(n)) => (o.clone(), n.clone()),
                _ => {
                    // v0.4.0 起 'r' 成為保留字：舊版建立、名為 r 的 profile 給脫困指引
                    if cfg.profiles.contains_key("r") {
                        bail!(
                            "用法: cs r <原名稱> <新名稱>\n\
                             偵測到名為 'r' 的 profile：'r' 已成為改名指令，無法再用 `cs r` 切換它。\n\
                             可用 `cs r r <新名稱>` 將它改名，或執行 cs 在 TUI 中切換。"
                        );
                    }
                    bail!("用法: cs r <原名稱> <新名稱>");
                }
            };
            cmd_rename(&mut cfg, &old, &new)
        }
        Some("off") => {
            ensure_init(&mut cfg)?;
            let reverted = switcher::revert_active(&mut cfg)?;
            if reverted.is_empty() {
                println!("目前沒有套用中的 profile");
            } else {
                println!("✔ 已還原 {} 項設定，回到未套用狀態", reverted.len());
                for k in reverted {
                    println!("  還原 {k}");
                }
            }
            Ok(())
        }
        Some(name) => {
            ensure_init(&mut cfg)?;
            cmd_switch(&mut cfg, name)
        }
    }
}

fn print_usage() {
    println!(
        "cs — Claude Code settings.json profile 切換器\n\n\
用法:\n\
  cs              開啟 TUI（選擇並切換 profile）\n\
  cs <名稱>       切換到指定 profile\n\
  cs n <名稱>     建立新 profile（開啟貼上介面）\n\
  cs d <名稱>     刪除 profile\n\
  cs r <原名稱> <新名稱>  重新命名 profile（新名稱與現有 profile 衝突時取消）\n\
  cs ls           列出所有 profile\n\
  cs off          還原目前 profile 的變更（回到未套用狀態）\n\
  cs update       檢查並更新到最新版本\n\
  cs help         顯示說明\n\n\
切換原則：只改 profile 裡提到的鍵；上一個 profile 改過的鍵會還原回原始值，\n\
其餘設定一律不動。"
    );
}

pub fn validate_name_rules(name: &str) -> std::result::Result<(), String> {
    if name.is_empty() {
        return Err("名稱不可為空".to_string());
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("名稱只能包含英數、- 和 _".to_string());
    }
    if RESERVED.contains(&name) {
        return Err(format!("'{name}' 是保留字，不能當作 profile 名稱"));
    }
    Ok(())
}

fn validate_new_name(cfg: &Config, name: &str) -> Result<()> {
    if let Err(e) = validate_name_rules(name) {
        bail!(e);
    }
    if cfg.profiles.contains_key(name) {
        bail!("profile '{name}' 已存在");
    }
    Ok(())
}

/// 首次執行：確認 settings.json 路徑
fn ensure_init(cfg: &mut Config) -> Result<()> {
    if cfg.settings_path.is_some() {
        return Ok(());
    }
    if !io::stdin().is_terminal() {
        bail!("尚未設定 settings.json 路徑，請先在互動式終端執行一次 cs");
    }
    let default = dirs::home_dir().map(|h| h.join(".claude").join("settings.json"));
    println!("── cs 首次設定 ──");
    if let Some(d) = &default {
        let exists = if d.exists() { "存在" } else { "不存在" };
        println!("預設 settings.json 路徑: {}（{exists}）", d.display());
        println!("按 Enter 確認使用預設路徑，或輸入其他路徑:");
    } else {
        println!("請輸入 settings.json 路徑:");
    }
    loop {
        print!("> ");
        io::stdout().flush()?;
        let mut line = String::new();
        if io::stdin().read_line(&mut line)? == 0 {
            bail!("已取消");
        }
        let line = line.trim();
        let path: PathBuf = if line.is_empty() {
            match &default {
                Some(d) => d.clone(),
                None => {
                    println!("請輸入路徑");
                    continue;
                }
            }
        } else {
            expand_tilde(line)
        };
        if path.exists() {
            if let Err(e) = switcher::load_settings(&path) {
                println!("⚠ 無法解析該檔案: {e:#}");
                print!("仍要使用嗎？(y/N) ");
                io::stdout().flush()?;
                if !ask_yes()? {
                    continue;
                }
            }
        } else {
            print!("⚠ 檔案不存在: {}，仍要使用嗎？(y/N) ", path.display());
            io::stdout().flush()?;
            if !ask_yes()? {
                continue;
            }
        }
        cfg.settings_path = Some(path.clone());
        cfg.save()?;
        println!("✔ 已記住路徑: {}", path.display());
        offer_snapshot(cfg, &path)?;
        println!();
        return Ok(());
    }
}

/// 首次設定時，把目前 settings.json 的 env 存成一個具名 profile 當基準
fn offer_snapshot(cfg: &mut Config, path: &std::path::Path) -> Result<()> {
    let settings = match switcher::load_settings(path) {
        Ok(s) => s,
        Err(_) => return Ok(()),
    };
    let env = match settings.get("env") {
        Some(serde_json::Value::Object(m)) if !m.is_empty() => m,
        _ => return Ok(()),
    };
    println!(
        "要把目前 settings.json 的 env 設定（{} 項）存成 profile 嗎？之後隨時可切回這個狀態。",
        env.len()
    );
    println!("輸入名稱（直接 Enter 跳過）:");
    loop {
        print!("> ");
        io::stdout().flush()?;
        let mut line = String::new();
        if io::stdin().read_line(&mut line)? == 0 {
            return Ok(());
        }
        let name = line.trim();
        if name.is_empty() {
            println!("（略過）");
            return Ok(());
        }
        if let Err(e) = validate_name_rules(name) {
            println!("✘ {e}");
            continue;
        }
        if cfg.profiles.contains_key(name) {
            println!("✘ '{name}' 已存在，換個名稱");
            continue;
        }
        let mut profile = config::Profile::new();
        for (k, v) in env {
            match v {
                serde_json::Value::String(s) => {
                    profile.insert(k.clone(), s.clone());
                }
                serde_json::Value::Number(n) => {
                    profile.insert(k.clone(), n.to_string());
                }
                serde_json::Value::Bool(b) => {
                    profile.insert(k.clone(), b.to_string());
                }
                _ => println!("  （略過非純量值：{k}）"),
            }
        }
        let count = profile.len();
        cfg.profiles.insert(name.to_string(), profile);
        // 目前檔案內容就是這個 profile 的狀態，標記為使用中（沒有蓋掉任何鍵）
        cfg.active = Some(name.to_string());
        cfg.save()?;
        println!("✔ 已把目前設定存成 profile '{name}'（{count} 項），並標記為使用中");
        return Ok(());
    }
}

fn ask_yes() -> Result<bool> {
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    let l = line.trim().to_ascii_lowercase();
    Ok(l == "y" || l == "yes")
}

fn expand_tilde(s: &str) -> PathBuf {
    if s == "~" {
        return dirs::home_dir().unwrap_or_else(|| PathBuf::from("~"));
    }
    if let Some(rest) = s.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(s)
}

fn cmd_ls(cfg: &Config) -> Result<()> {
    if let Some(p) = &cfg.settings_path {
        println!("settings: {}", p.display());
    }
    if cfg.profiles.is_empty() {
        println!("（還沒有任何 profile，用 cs n <名稱> 建立）");
        return Ok(());
    }
    for (name, entries) in &cfg.profiles {
        let mark = if cfg.active.as_deref() == Some(name.as_str()) {
            "●"
        } else {
            " "
        };
        println!("{mark} {name}  ({} 項)", entries.len());
    }
    match &cfg.active {
        Some(a) => println!("\n使用中: {a}"),
        None => println!("\n使用中: （無）"),
    }
    Ok(())
}

fn cmd_switch(cfg: &mut Config, name: &str) -> Result<()> {
    if !cfg.profiles.contains_key(name) {
        bail!("找不到 profile '{name}'（cs ls 可列出全部；cs n {name} 可建立）");
    }
    let report = switcher::apply_profile(cfg, name)?;
    println!("✔ 已切換至 {name}");
    for k in &report.reverted {
        println!("  還原 {k}");
    }
    for (k, v) in &report.set {
        println!("  設定 {k} = {}", mask_value(k, v));
    }
    Ok(())
}

fn cmd_delete(cfg: &mut Config, name: &str) -> Result<()> {
    if !cfg.profiles.contains_key(name) {
        bail!("找不到 profile '{name}'");
    }
    let is_active = cfg.active.as_deref() == Some(name);
    if io::stdin().is_terminal() {
        if is_active {
            println!("'{name}' 目前使用中，刪除前會先還原其變更。");
        }
        print!("確定刪除 profile '{name}'？(y/N) ");
        io::stdout().flush()?;
        if !ask_yes()? {
            println!("已取消");
            return Ok(());
        }
    }
    if is_active {
        ensure_init(cfg)?;
        let reverted = switcher::revert_active(cfg)?;
        for k in reverted {
            println!("  還原 {k}");
        }
    }
    // 鎖內重讀後再刪：y/N 提示期間其他 cs 行程可能已改動 config
    let (updated, removed) = Config::update(|c| Ok(c.profiles.shift_remove(name).is_some()))?;
    *cfg = updated;
    if removed {
        println!("✔ 已刪除 profile '{name}'");
    } else {
        println!("profile '{name}' 已不存在（可能已被其他 cs 行程移除或改名）");
    }
    Ok(())
}

fn cmd_rename(cfg: &mut Config, old: &str, new: &str) -> Result<()> {
    let (updated, ()) = Config::update(|c| {
        if !c.profiles.contains_key(old) {
            bail!("找不到 profile '{old}'（cs ls 可列出全部）");
        }
        if old == new {
            bail!("新名稱與原名稱相同");
        }
        validate_new_name(c, new)?;
        // 原地換 key，保留 profile 在清單中的位置
        c.profiles = std::mem::take(&mut c.profiles)
            .into_iter()
            .map(|(k, v)| if k == old { (new.to_string(), v) } else { (k, v) })
            .collect();
        if c.active.as_deref() == Some(old) {
            c.active = Some(new.to_string());
        }
        Ok(())
    })?;
    *cfg = updated;
    println!("✔ 已將 profile '{old}' 改名為 '{new}'");
    Ok(())
}

/// 含敏感字樣的值在輸出時遮蔽：長值留頭尾指紋，短值一律 ***
pub fn mask_value(key: &str, value: &str) -> String {
    let k = key.to_ascii_uppercase();
    let sensitive = ["TOKEN", "SECRET", "PASSWORD", "KEY", "CREDENTIAL"]
        .iter()
        .any(|p| k.contains(p));
    if !sensitive {
        return value.to_string();
    }
    let chars: Vec<char> = value.chars().collect();
    if chars.len() > 16 {
        let head: String = chars[..4].iter().collect();
        let tail: String = chars[chars.len() - 4..].iter().collect();
        format!("{head}…{tail}")
    } else {
        "***".to_string()
    }
}
