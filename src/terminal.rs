//! cs t：終端限定切換。不動 settings.json，改為產生一個終端專屬的
//! settings 檔（{"env": {...}}），由 shell wrapper 以 `claude --settings <檔>`
//! 注入——命令列設定的優先序高於 ~/.claude/settings.json，且環境變數
//! CS_TERM_SETTINGS 只存在於目前 shell，因此天然只影響這個終端。
//!
//! 子行程改不了父 shell 的環境，所以 `cs t` 需要 shell 整合：
//! wrapper 攔截 `cs t ...`，把本模組經 --emit 印到 stdout 的 shell 碼 eval 進
//! 目前 shell。emit 模式下 stdout 只能輸出 shell 碼，人看的訊息一律走 stderr。

use crate::config::{atomic_write, Config};
use anyhow::{bail, Context, Result};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

pub const ENV_SETTINGS: &str = "CS_TERM_SETTINGS";
pub const ENV_PROFILE: &str = "CS_TERM_PROFILE";

#[derive(Clone, Copy, PartialEq)]
#[allow(clippy::enum_variant_names)]
pub(crate) enum Shell {
    Posix,
    Fish,
    PowerShell,
}

impl Shell {
    fn parse(s: &str) -> Option<Shell> {
        match s {
            "posix" | "bash" | "zsh" | "sh" | "ksh" => Some(Shell::Posix),
            "fish" => Some(Shell::Fish),
            "powershell" | "pwsh" => Some(Shell::PowerShell),
            _ => None,
        }
    }

    /// 在目前 shell 設定（並匯出）環境變數的一行 shell 碼，值一律單引號跳脫
    pub(crate) fn export_line(self, key: &str, value: &str) -> String {
        match self {
            Shell::Posix => format!("export {key}={}", sq_posix(value)),
            Shell::Fish => format!("set -gx {key} {}", sq_fish(value)),
            Shell::PowerShell => format!("$env:{key} = {}", sq_ps(value)),
        }
    }
}

/// wrapper 帶入的 `--emit <shell>`：取出並解析其值
pub(crate) fn parse_emit(value: Option<&String>) -> Result<Shell> {
    let v = value.context("--emit 需要指定 shell（posix|fish|powershell）")?;
    Shell::parse(v).with_context(|| format!("不支援的 shell '{v}'（posix|fish|powershell）"))
}

/// 沒有 shell 整合時的安裝指引（cs t、cs token 共用）
pub(crate) const INTEGRATION_HELP: &str = "\
請把下面一行加進 shell 設定檔後開新終端（重跑 install.sh 會自動加入）：\n\
\x20 bash/zsh:   eval \"$(cs shell-init bash)\"\n\
\x20 fish:       cs shell-init fish | source\n\
\x20 PowerShell: cs.exe shell-init powershell | Out-String | Invoke-Expression";

pub fn cmd_terminal(cfg: &Config, args: &[String]) -> Result<()> {
    let mut name: Option<String> = None;
    let mut emit: Option<Shell> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--emit" => emit = Some(parse_emit(it.next())?),
            s if s.starts_with('-') => bail!("未知參數 '{s}'（用法: cs t [<名稱>|off]）"),
            s => {
                if name.is_some() {
                    bail!("參數過多（用法: cs t [<名稱>|off]）");
                }
                name = Some(s.to_string());
            }
        }
    }
    match (name.as_deref(), emit) {
        (None, _) => show(cfg),
        (Some(_), None) => {
            bail!("cs t 需要 shell 整合才能修改目前終端的環境。\n{INTEGRATION_HELP}")
        }
        (Some("off"), Some(sh)) => off(sh),
        (Some(query), Some(sh)) => apply(cfg, query, sh),
    }
}

/// cs t（無參數）：顯示本終端目前的套用狀態。資訊一律走 stderr，
/// 因為 wrapper 可能把 stdout 拿去 eval。
fn show(cfg: &Config) -> Result<()> {
    match std::env::var(ENV_PROFILE) {
        Ok(p) if !p.is_empty() => {
            let file = std::env::var(ENV_SETTINGS).unwrap_or_default();
            if !file.is_empty() && Path::new(&file).exists() {
                eprintln!("本終端使用中: {p}");
                eprintln!("設定檔: {file}");
            } else {
                eprintln!("本終端曾套用 '{p}'，但設定檔已不存在（可能重開機清掉了）");
                eprintln!("請重新執行 cs t {p}，或 cs t off 清除狀態");
            }
        }
        _ => {
            eprintln!("本終端沒有套用 profile（全域 settings.json 生效）");
            // v0.6.0 起 't' 成為保留字：舊版建立、名為 t 的 profile 給脫困指引
            if cfg.profiles.contains_key("t") {
                eprintln!(
                    "偵測到名為 't' 的 profile：'t' 已成為終端切換指令，無法再用 `cs t` 切換它。\n\
                     可用 `cs r t <新名稱>` 將它改名，或執行 cs 在 TUI 中切換。"
                );
            }
        }
    }
    Ok(())
}

fn apply(cfg: &Config, query: &str, sh: Shell) -> Result<()> {
    let name = resolve_quiet(cfg, query)?;
    let profile = cfg
        .profiles
        .get(&name)
        .cloned()
        .with_context(|| format!("找不到 profile '{name}'"))?;
    if profile.is_empty() {
        bail!("profile '{name}' 沒有任何設定");
    }

    let dir = term_dir();
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("無法建立目錄 {}", dir.display()))?;
    secure_dir(&dir)?;
    // 只清暫存目錄 fallback：runtime dir 由系統在登出時清，且不能誤刪
    // 長壽 tmux/screen 會話仍在引用的檔案
    if dirs::runtime_dir().is_none() {
        gc_stale(&dir);
    }
    remove_current_file(&dir);

    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let file = dir.join(format!("term-{}-{secs}.json", std::process::id()));
    let mut env = Map::new();
    for (k, v) in &profile {
        env.insert(k.clone(), Value::String(v.clone()));
    }
    let mut root = Map::new();
    root.insert("env".to_string(), Value::Object(env));
    let text = serde_json::to_string_pretty(&Value::Object(root))? + "\n";
    atomic_write(&file, &text)?;

    let path_str = file.to_string_lossy();
    println!("{}", sh.export_line(ENV_SETTINGS, &path_str));
    println!("{}", sh.export_line(ENV_PROFILE, &name));

    eprintln!("✔ 已在本終端套用 '{name}'（{} 項，只影響這個終端啟動的 claude）", profile.len());
    for (k, v) in &profile {
        eprintln!("  設定 {k} = {}", crate::mask_value(k, v));
    }
    warn_leftovers(cfg, &profile);
    Ok(())
}

fn off(sh: Shell) -> Result<()> {
    let removed = remove_current_file(&term_dir());
    match sh {
        Shell::Posix => println!("unset {ENV_SETTINGS} {ENV_PROFILE}"),
        Shell::Fish => {
            println!("set -e {ENV_SETTINGS}");
            println!("set -e {ENV_PROFILE}");
        }
        Shell::PowerShell => {
            println!("Remove-Item Env:{ENV_SETTINGS} -ErrorAction SilentlyContinue");
            println!("Remove-Item Env:{ENV_PROFILE} -ErrorAction SilentlyContinue");
        }
    }
    if removed || std::env::var_os(ENV_PROFILE).is_some() {
        eprintln!("✔ 已取消本終端的 profile，回到全域設定");
    } else {
        eprintln!("本終端沒有套用 profile");
    }
    Ok(())
}

/// emit 模式下 stdout 會被 eval，不能開互動選單：只接受精確或唯一模糊匹配。
fn resolve_quiet(cfg: &Config, query: &str) -> Result<String> {
    if cfg.profiles.contains_key(query) {
        return Ok(query.to_string());
    }
    let mut best = u8::MAX;
    let mut hits: Vec<&str> = Vec::new();
    for name in cfg.profiles.keys() {
        if let Some(t) = crate::fuzzy::tier(name, query) {
            if t < best {
                best = t;
                hits = vec![name];
            } else if t == best {
                hits.push(name);
            }
        }
    }
    match hits.len() {
        0 => bail!("找不到 profile '{query}'（cs ls 可列出全部）"),
        1 => {
            eprintln!("→ 模糊匹配到 '{}'", hits[0]);
            Ok(hits[0].to_string())
        }
        _ => bail!(
            "'{query}' 匹配到多個 profile：{}，請輸入更明確的名稱",
            hits.join("、")
        ),
    }
}

/// --settings 是 merge：只能覆寫、不能移除全域已存在的鍵。
/// 全域 settings.json 裡與 profile 衝突且 profile 沒覆寫的鍵仍會生效，逐鍵警告。
fn warn_leftovers(cfg: &Config, profile: &crate::config::Profile) {
    let Some(path) = &cfg.settings_path else { return };
    let Ok(settings) = crate::switcher::load_settings(path) else {
        return;
    };
    let Some(Value::Object(env)) = settings.get("env") else {
        return;
    };
    let conflicts = crate::conflicts::find(profile, env);
    if conflicts.is_empty() {
        return;
    }
    eprintln!("⚠ 全域 settings.json 有與此 profile 衝突的鍵，終端模式只能覆寫、無法移除：");
    for c in &conflicts {
        eprintln!("  {} = {} — {}", c.key, c.display_value, c.reason);
    }
    eprintln!("  如需移除請改用全域切換（cs <名稱>）搭配遮蔽，或手動編輯 settings.json");
}

/// 終端設定檔目錄：Linux 用 XDG_RUNTIME_DIR（登出/重開機自動清），
/// 其他環境退回系統暫存目錄。共享 /tmp 上目錄名帶 UID，避免多使用者互撞。
fn term_dir() -> PathBuf {
    if let Some(d) = dirs::runtime_dir() {
        return d.join("cs");
    }
    let suffix = unix_uid()
        .map(|u| u.to_string())
        .or_else(|| std::env::var("USER").ok())
        .unwrap_or_else(|| "user".to_string());
    std::env::temp_dir().join(format!("cs-term-{suffix}"))
}

#[cfg(unix)]
fn unix_uid() -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self").ok().map(|m| m.uid())
}

#[cfg(not(unix))]
fn unix_uid() -> Option<u32> {
    None
}

/// 檔案含 token，目錄必須是自己的 0700。chmod 成功即代表自己是擁有者；
/// 失敗（如共享 /tmp 上被別人先佔用同名目錄）就中止，不能把檔案寫進別人的目錄。
#[cfg(unix)]
fn secure_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).with_context(|| {
        format!(
            "無法將 {} 權限設為 0700（可能被其他使用者佔用；可設定 XDG_RUNTIME_DIR 改用私人目錄）",
            dir.display()
        )
    })
}

#[cfg(not(unix))]
fn secure_dir(_dir: &Path) -> Result<()> {
    Ok(())
}

/// 刪除本終端目前的設定檔（依 CS_TERM_SETTINGS）。
/// 只刪我們目錄下、我們命名的檔案，env 被改成別的路徑時不誤刪。
fn remove_current_file(dir: &Path) -> bool {
    let Some(p) = std::env::var_os(ENV_SETTINGS) else {
        return false;
    };
    let p = PathBuf::from(p);
    let ours = p.parent() == Some(dir)
        && p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("term-") && n.ends_with(".json"));
    ours && std::fs::remove_file(&p).is_ok()
}

/// 清掉早已死掉的終端留下的檔（內含 token，不留超過 30 天）
fn gc_stale(dir: &Path) {
    const MAX_AGE: std::time::Duration = std::time::Duration::from_secs(30 * 24 * 3600);
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with("term-") || !name.ends_with(".json") {
            continue;
        }
        let stale = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > MAX_AGE);
        if stale {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

fn sq_posix(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn sq_fish(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
}

fn sq_ps(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// cs shell-init <shell>：輸出 wrapper。cs() 攔截 `cs t`、`cs token` 把 emit 的碼
/// eval 進目前 shell；claude() 在 CS_TERM_SETTINGS 存在時以 --settings 注入
/// （命令列設定優先序高於 ~/.claude/settings.json）。
pub fn cmd_shell_init(shell: Option<&str>) -> Result<()> {
    let sh = shell
        .and_then(Shell::parse)
        .with_context(|| {
            format!(
                "用法: cs shell-init <bash|zsh|fish|powershell>{}",
                shell.map(|s| format!("（不支援 '{s}'）")).unwrap_or_default()
            )
        })?;
    match sh {
        Shell::Posix => print!("{POSIX_INIT}"),
        Shell::Fish => print!("{FISH_INIT}"),
        Shell::PowerShell => print!("{PS_INIT}"),
    }
    Ok(())
}

const POSIX_INIT: &str = r#"# cs shell integration（由 `cs shell-init bash` 產生）
# 不用 local/typeset：dash 沒有 typeset、ksh93 沒有 local，全域變數 + unset 最可攜
cs() {
  if [ "${1:-}" = "t" ] || [ "${1:-}" = "token" ]; then
    __cs_sub="$1"
    shift
    if __cs_code="$(command cs "$__cs_sub" --emit posix "$@")"; then
      eval "$__cs_code"
      unset __cs_code __cs_sub
    else
      unset __cs_code __cs_sub
      return 1
    fi
  else
    command cs "$@"
  fi
}
claude() {
  if [ -n "${CS_TERM_SETTINGS:-}" ] && [ -f "$CS_TERM_SETTINGS" ]; then
    command claude --settings "$CS_TERM_SETTINGS" "$@"
  else
    command claude "$@"
  fi
}
"#;

const FISH_INIT: &str = r#"# cs shell integration（由 `cs shell-init fish` 產生）
function cs
    if test (count $argv) -ge 1; and contains -- "$argv[1]" t token
        set -l sub $argv[1]
        set -e argv[1]
        command cs $sub --emit fish $argv | source
        # 管線的狀態碼是 source 的；cs 失敗（取消、找不到 profile）時要照實回傳
        return $pipestatus[1]
    else
        command cs $argv
    end
end
function claude
    if set -q CS_TERM_SETTINGS; and test -f "$CS_TERM_SETTINGS"
        command claude --settings "$CS_TERM_SETTINGS" $argv
    else
        command claude $argv
    end
end
"#;

const PS_INIT: &str = r#"# cs shell-init integration
function cs {
    $bin = Get-Command cs -CommandType Application -ErrorAction SilentlyContinue |
        Select-Object -First 1
    if (-not $bin) { Write-Error "找不到 cs 執行檔"; return }
    if ($args.Count -ge 1 -and ($args[0] -ceq 't' -or $args[0] -ceq 'token')) {
        $rest = @($args | Select-Object -Skip 1)
        $code = & $bin.Source $args[0] --emit powershell @rest
        if ($LASTEXITCODE -eq 0 -and $code) { Invoke-Expression (($code | Out-String)) }
    } else {
        & $bin.Source @args
    }
}
function claude {
    $exe = Get-Command claude -CommandType Application, ExternalScript -ErrorAction SilentlyContinue |
        Select-Object -First 1
    if (-not $exe) { Write-Error "找不到 claude 執行檔"; return }
    if ($env:CS_TERM_SETTINGS -and (Test-Path -LiteralPath $env:CS_TERM_SETTINGS)) {
        & $exe.Source --settings $env:CS_TERM_SETTINGS @args
    } else {
        & $exe.Source @args
    }
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(sq_posix("a'b"), "'a'\\''b'");
        assert_eq!(sq_fish("a'b\\c"), "'a\\'b\\\\c'");
        assert_eq!(sq_ps("a'b"), "'a''b'");
    }

    #[test]
    fn export_line_per_shell() {
        assert_eq!(Shell::Posix.export_line("K", "a'b"), "export K='a'\\''b'");
        assert_eq!(Shell::Fish.export_line("K", "a'b"), "set -gx K 'a\\'b'");
        assert_eq!(Shell::PowerShell.export_line("K", "a'b"), "$env:K = 'a''b'");
    }

    #[test]
    fn wrappers_intercept_token() {
        // cs token 與 cs t 一樣得經 wrapper eval，三種 shell 的 wrapper 都要攔截它
        assert!(POSIX_INIT.contains(r#"= "token" ]"#));
        assert!(FISH_INIT.contains("t token"));
        assert!(PS_INIT.contains("-ceq 'token'"));
    }

    #[test]
    fn shell_aliases() {
        assert!(Shell::parse("bash").is_some());
        assert!(Shell::parse("zsh").is_some());
        assert!(Shell::parse("pwsh").is_some());
        assert!(Shell::parse("cmd").is_none());
    }
}
