use anyhow::{bail, Context, Result};
use std::process::Command;

const REPO: &str = "123hi123/cs";

/// cs update：檢查 GitHub release 的最新版本，比目前新就下載並替換自己
pub fn cmd_update() -> Result<()> {
    let current = env!("CARGO_PKG_VERSION");
    println!("目前版本: v{current}");
    let latest = latest_version()?;
    println!("遠端最新: v{latest}");
    if !is_newer(&latest, current) {
        println!("✔ 已是最新版本");
        return Ok(());
    }
    if std::env::consts::ARCH != "x86_64" {
        bail!(
            "目前架構 {} 沒有預編譯 binary，請執行：cargo install --git https://github.com/{REPO}",
            std::env::consts::ARCH
        );
    }

    println!("下載 v{latest} …");
    let exe = std::env::current_exe().context("無法取得目前執行檔路徑")?;
    let tmp = exe.with_file_name(format!(".cs-update-{}", std::process::id()));
    let url = format!("https://github.com/{REPO}/releases/latest/download/cs-x86_64-linux");
    let status = Command::new("curl")
        .args(["-fsSL", &url, "-o"])
        .arg(&tmp)
        .status()
        .context("無法執行 curl（請確認已安裝 curl）")?;
    if !status.success() {
        let _ = std::fs::remove_file(&tmp);
        bail!("下載失敗");
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))
            .with_context(|| format!("無法設定 {} 的權限", tmp.display()))?;
    }
    // 驗證下載的 binary 真的能跑再替換
    let ok = Command::new(&tmp)
        .arg("--version")
        .output()
        .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).starts_with("cs "))
        .unwrap_or(false);
    if !ok {
        let _ = std::fs::remove_file(&tmp);
        bail!("下載的檔案驗證失敗，未進行更新");
    }

    if let Err(e) = std::fs::rename(&tmp, &exe) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("無法覆蓋 {}（權限不足？）", exe.display()));
    }
    println!("✔ 已更新至 v{latest}（{}）", exe.display());
    Ok(())
}

/// 追蹤 releases/latest 的重導向拿 tag（不打 API，避免 rate limit）
fn latest_version() -> Result<String> {
    let out = Command::new("curl")
        .args([
            "-fsSL",
            "-o",
            "/dev/null",
            "-w",
            "%{url_effective}",
            &format!("https://github.com/{REPO}/releases/latest"),
        ])
        .output()
        .context("無法執行 curl（請確認已安裝 curl）")?;
    if !out.status.success() {
        bail!("無法連線到 GitHub 檢查版本");
    }
    let url = String::from_utf8_lossy(&out.stdout);
    let tag = url.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    let ver = tag.trim_start_matches('v');
    if ver.is_empty() || !ver.starts_with(|c: char| c.is_ascii_digit()) {
        bail!("無法從 {url} 解析版本號（遠端可能還沒有 release）");
    }
    Ok(ver.to_string())
}

fn is_newer(remote: &str, local: &str) -> bool {
    parse_ver(remote) > parse_ver(local)
}

fn parse_ver(s: &str) -> Vec<u64> {
    s.split('.')
        .map(|x| {
            x.chars()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>()
                .parse()
                .unwrap_or(0)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_compare() {
        assert!(is_newer("0.2.0", "0.1.0"));
        assert!(is_newer("0.10.0", "0.9.9"));
        assert!(is_newer("1.0.1", "1.0.0"));
        assert!(!is_newer("0.2.0", "0.2.0"));
        assert!(!is_newer("0.1.9", "0.2.0"));
        assert!(!is_newer("0.2.0", "0.2.1"));
    }
}
