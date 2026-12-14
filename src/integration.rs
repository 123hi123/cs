//! 沒有 shell 整合時自己補上：把載入 wrapper 的那一行加進使用者正在用的 shell 的 rc 檔。
//!
//! cs t、cs token 要靠 wrapper 才能改目前 shell 的環境（子行程改不了父行程），
//! 而 rc 檔裡載入 wrapper 的那一行原本只有 install.sh 會加——用 `cs update` 一路
//! 升級上來的安裝不會有。與其丟一段說明請使用者自己貼，不如直接加好。
//! 加完仍然要開新終端才會生效：已經在跑的 shell 不會重讀 rc 檔。

use anyhow::anyhow;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};

/// 判斷 rc 檔是否已有整合設定的依據（與 install.sh 的 grep 相同）
const MARKER: &str = "cs shell-init";

/// 沒辦法自動加入時（Windows、不認得的 shell、非互動環境、寫不進去）的手動指引
const MANUAL_HELP: &str = "\
已經裝過整合的話，開新終端即可（這個終端還沒載入，或載入的是更新前的舊版）。\n\
還沒裝過，請把下面一行加進 shell 設定檔後開新終端（重跑 install.sh 會自動加入）：\n\
\x20 bash/zsh:   eval \"$(cs shell-init bash)\"\n\
\x20 fish:       cs shell-init fish | source\n\
\x20 PowerShell: cs.exe shell-init powershell | Out-String | Invoke-Expression";

#[derive(Clone, Copy, PartialEq, Debug)]
enum RcShell {
    Bash,
    Zsh,
    Fish,
}

impl RcShell {
    /// 由行程名稱或 $SHELL 的路徑辨識；登入 shell 的 argv[0] 會帶 '-' 前綴
    fn from_name(name: &str) -> Option<RcShell> {
        let base = name.trim().rsplit('/').next().unwrap_or("");
        match base.trim_start_matches('-') {
            "bash" => Some(RcShell::Bash),
            "zsh" => Some(RcShell::Zsh),
            "fish" => Some(RcShell::Fish),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            RcShell::Bash => "bash",
            RcShell::Zsh => "zsh",
            RcShell::Fish => "fish",
        }
    }

    /// 這個 shell 啟動互動 session 時會讀的 rc 檔。
    /// zdotdir、xdg_config 是對應環境變數的值，空字串視同沒設。
    fn rc_path(self, home: &Path, zdotdir: Option<&str>, xdg_config: Option<&str>) -> PathBuf {
        let set = |v: Option<&str>| v.filter(|s| !s.is_empty()).map(PathBuf::from);
        match self {
            RcShell::Bash => home.join(".bashrc"),
            RcShell::Zsh => set(zdotdir).unwrap_or_else(|| home.to_path_buf()).join(".zshrc"),
            RcShell::Fish => set(xdg_config)
                .unwrap_or_else(|| home.join(".config"))
                .join("fish/config.fish"),
        }
    }

    /// 加進 rc 檔的內容（與 install.sh 加的相同）。開頭的空行同時處理原檔結尾沒有換行的情況。
    fn snippet(self) -> String {
        let load = match self {
            RcShell::Bash | RcShell::Zsh => format!(
                "command -v cs >/dev/null 2>&1 && eval \"$(cs shell-init {})\"",
                self.name()
            ),
            RcShell::Fish => "command -q cs; and cs shell-init fish | source".to_string(),
        };
        format!("\n# cs shell integration（cs t 終端限定切換、cs token）\n{load}\n")
    }
}

/// 把整合加進 rc 檔。已經有就不動，回傳是否真的寫入。
fn ensure_snippet(rc: &Path, shell: RcShell) -> io::Result<bool> {
    match std::fs::read(rc) {
        // rc 檔不保證是 UTF-8，直接比對位元組
        Ok(bytes) if bytes.windows(MARKER.len()).any(|w| w == MARKER.as_bytes()) => {
            return Ok(false)
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if let Some(dir) = rc.parent() {
                std::fs::create_dir_all(dir)?;
            }
        }
        Err(e) => return Err(e),
    }
    let mut f = std::fs::OpenOptions::new().append(true).create(true).open(rc)?;
    f.write_all(shell.snippet().as_bytes())?;
    Ok(true)
}

/// 呼叫 cs 的那個 shell。Linux 直接看父行程（$SHELL 是登入 shell，不一定是正在用的，
/// 例如 bash 登入後再 exec fish）；父行程看得到卻不是認得的 shell（腳本、其他程式）
/// 就不猜。其他平台沒有 /proc，退回 $SHELL。
fn invoking_shell() -> Option<RcShell> {
    match parent_process_name() {
        Some(name) => RcShell::from_name(&name),
        None => RcShell::from_name(&std::env::var("SHELL").ok()?),
    }
}

#[cfg(target_os = "linux")]
fn parent_process_name() -> Option<String> {
    let ppid = std::os::unix::process::parent_id();
    std::fs::read_to_string(format!("/proc/{ppid}/comm")).ok()
}

#[cfg(not(target_os = "linux"))]
fn parent_process_name() -> Option<String> {
    None
}

/// 給人看的路徑：家目錄縮寫成 ~
fn display_path(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

/// 目前的 shell 沒有（新版）wrapper、指令沒帶 --emit 進來時回報的錯誤。
/// 有人在看（stderr 是終端）而且認得出 shell 時，順手把整合加進它的 rc 檔。
pub(crate) fn missing_wrapper(cmd: &str) -> anyhow::Error {
    let head = format!("{cmd} 需要 shell 整合才能修改目前終端的環境");
    // 腳本、CI 等沒人看的環境不動使用者的 rc 檔；Windows 的 profile 交給 install.ps1
    let target = if cfg!(unix) && io::stderr().is_terminal() {
        invoking_shell().zip(dirs::home_dir())
    } else {
        None
    };
    let Some((shell, home)) = target else {
        return anyhow!("{head}。\n{MANUAL_HELP}");
    };
    let rc = shell.rc_path(
        &home,
        std::env::var("ZDOTDIR").ok().as_deref(),
        std::env::var("XDG_CONFIG_HOME").ok().as_deref(),
    );
    let shown = display_path(&rc, &home);
    let reload = format!("請開新終端（或執行 exec {} 重新載入）後再執行一次", shell.name());
    match ensure_snippet(&rc, shell) {
        Ok(true) => anyhow!("{head}，這個終端還沒有。\n✔ 已自動把整合加進 {shown} 的結尾\n{reload}"),
        Ok(false) => anyhow!(
            "{head}，這個終端還沒載入（或載入的是更新前的舊版）。\n{shown} 已經有整合設定，{reload}"
        ),
        Err(e) => anyhow!("{head}。\n無法自動加進 {shown}（{e}），請手動處理：\n{MANUAL_HELP}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 每個測試一個獨立的暫存目錄，結束時清掉
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> TempDir {
            let dir = std::env::temp_dir().join(format!("cs-integration-{}-{tag}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn recognizes_shell_names() {
        assert_eq!(RcShell::from_name("zsh\n"), Some(RcShell::Zsh));
        assert_eq!(RcShell::from_name("/usr/bin/bash"), Some(RcShell::Bash));
        assert_eq!(RcShell::from_name("-fish"), Some(RcShell::Fish));
        // POSIX wrapper 在這些 shell 也能用，但不知道它們的 rc 檔在哪，不能亂加
        for other in ["sh", "dash", "ksh", "nu", "python3", "make", ""] {
            assert_eq!(RcShell::from_name(other), None, "{other}");
        }
    }

    #[test]
    fn rc_paths() {
        let home = Path::new("/home/u");
        assert_eq!(RcShell::Bash.rc_path(home, Some("/z"), None), Path::new("/home/u/.bashrc"));
        assert_eq!(RcShell::Zsh.rc_path(home, None, None), Path::new("/home/u/.zshrc"));
        assert_eq!(RcShell::Zsh.rc_path(home, Some(""), None), Path::new("/home/u/.zshrc"));
        assert_eq!(RcShell::Zsh.rc_path(home, Some("/z"), None), Path::new("/z/.zshrc"));
        assert_eq!(
            RcShell::Fish.rc_path(home, None, None),
            Path::new("/home/u/.config/fish/config.fish")
        );
        assert_eq!(
            RcShell::Fish.rc_path(home, None, Some("/x")),
            Path::new("/x/fish/config.fish")
        );
    }

    #[test]
    fn appends_once_and_keeps_existing_content() {
        let tmp = TempDir::new("append");
        let rc = tmp.0.join(".zshrc");
        // 原檔結尾沒有換行：加進去的內容不能黏在最後一行後面
        std::fs::write(&rc, "export FOO=1").unwrap();
        assert!(ensure_snippet(&rc, RcShell::Zsh).unwrap());
        let text = std::fs::read_to_string(&rc).unwrap();
        assert!(text.starts_with("export FOO=1\n"));
        assert!(text.ends_with("command -v cs >/dev/null 2>&1 && eval \"$(cs shell-init zsh)\"\n"));
        // 第二次不重複加
        assert!(!ensure_snippet(&rc, RcShell::Zsh).unwrap());
        assert_eq!(std::fs::read_to_string(&rc).unwrap(), text);
    }

    #[test]
    fn existing_integration_in_any_form_is_left_alone() {
        let tmp = TempDir::new("existing");
        let rc = tmp.0.join(".bashrc");
        // 使用者自己寫的形式、而且檔案不是合法 UTF-8
        let original = b"\xff\xfe legacy bytes\nsource <(cs shell-init bash)\n".to_vec();
        std::fs::write(&rc, &original).unwrap();
        assert!(!ensure_snippet(&rc, RcShell::Bash).unwrap());
        assert_eq!(std::fs::read(&rc).unwrap(), original);
    }

    #[test]
    fn creates_missing_rc_and_parent_dir() {
        let tmp = TempDir::new("create");
        let rc = RcShell::Fish.rc_path(&tmp.0, None, None);
        assert!(ensure_snippet(&rc, RcShell::Fish).unwrap());
        let text = std::fs::read_to_string(&rc).unwrap();
        assert!(text.contains("command -q cs; and cs shell-init fish | source\n"));
    }

    #[test]
    fn unwritable_rc_reports_error() {
        let tmp = TempDir::new("unwritable");
        // rc 的位置是個目錄：讀不了也寫不進去
        let rc = tmp.0.join(".zshrc");
        std::fs::create_dir_all(&rc).unwrap();
        assert!(ensure_snippet(&rc, RcShell::Zsh).is_err());
    }

    #[test]
    fn snippets_match_install_sh() {
        // install.sh 也會加同樣的內容，兩邊要一致（判斷是否已安裝靠的也是同一個字串）
        let script = include_str!("../install.sh");
        for shell in [RcShell::Bash, RcShell::Zsh, RcShell::Fish] {
            let snippet = shell.snippet();
            assert!(snippet.contains(MARKER));
            let escaped = snippet.replace('\n', "\\n");
            assert!(script.contains(&format!("printf '{escaped}'")), "{}", shell.name());
        }
        assert!(script.contains(&format!("grep -q '{MARKER}'")));
    }

    #[test]
    fn home_is_abbreviated() {
        let home = Path::new("/home/u");
        assert_eq!(display_path(Path::new("/home/u/.zshrc"), home), "~/.zshrc");
        assert_eq!(display_path(Path::new("/z/.zshrc"), home), "/z/.zshrc");
    }
}
