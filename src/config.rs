use anyhow::{Context, Result};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

pub type Profile = IndexMap<String, String>;

/// 兩個 profile 的鍵集合是否相同（不看順序）
pub fn same_keys(a: &Profile, b: &Profile) -> bool {
    a.len() == b.len() && a.keys().all(|k| b.contains_key(k))
}

#[derive(Serialize, Deserialize, Default)]
pub struct Config {
    /// Claude Code settings.json 的路徑，首次執行時由使用者確認
    #[serde(default)]
    pub settings_path: Option<PathBuf>,
    /// 目前套用中的 profile 名稱
    #[serde(default)]
    pub active: Option<String>,
    /// 目前套用中 profile 蓋掉的鍵 → 套用前的原始值（null 代表原本不存在）
    #[serde(default)]
    pub applied: IndexMap<String, Value>,
    #[serde(default)]
    pub profiles: IndexMap<String, Profile>,
    /// profile → 衝突鍵的遮蔽決定（true=套用時暫時移除該鍵，false=保留不再詢問）
    #[serde(default)]
    pub masks: IndexMap<String, IndexMap<String, bool>>,
}

impl Config {
    pub fn path() -> Result<PathBuf> {
        Ok(dirs::config_dir()
            .context("找不到使用者設定目錄")?
            .join("cs/config.json"))
    }

    pub fn load() -> Result<Self> {
        let p = Self::path()?;
        if !p.exists() {
            return Ok(Self::default());
        }
        let text =
            fs::read_to_string(&p).with_context(|| format!("無法讀取 {}", p.display()))?;
        serde_json::from_str(&text).with_context(|| {
            format!("無法解析 {}（請修復或刪除該檔案後重新執行 cs）", p.display())
        })
    }

    pub fn save(&self) -> Result<()> {
        let p = Self::path()?;
        if let Some(dir) = p.parent() {
            fs::create_dir_all(dir)
                .with_context(|| format!("無法建立目錄 {}", dir.display()))?;
        }
        let text = serde_json::to_string_pretty(self)? + "\n";
        atomic_write(&p, &text)
    }

    /// 取鎖 → 重讀最新 config → 套用變更 → 存檔，回傳更新後的 Config。
    /// 對 config 的 read-modify-write 都必須走這裡（或自行取鎖後重讀），
    /// 否則會以行程啟動時的過期快照覆蓋其他 cs 行程剛寫入的變更。
    /// mutate 回傳 Err 時不存檔。注意：mutate 內不可再呼叫會取鎖的函式（flock 不可重入）。
    pub fn update<T>(mutate: impl FnOnce(&mut Config) -> Result<T>) -> Result<(Config, T)> {
        let _lock = acquire_lock()?;
        let mut cfg = Config::load()?;
        let val = mutate(&mut cfg)?;
        cfg.save()?;
        Ok((cfg, val))
    }
}

/// 先寫入暫存檔再 rename，避免寫到一半壞掉。
/// 暫存檔名含 PID 避免多個 cs 行程互搶；權限沿用原檔（新檔以 0600 建立，內容含憑證）。
pub fn atomic_write(path: &Path, contents: &str) -> Result<()> {
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    let name = path
        .file_name()
        .with_context(|| format!("無效的目標路徑 {}", path.display()))?;
    let tmp = dir.join(format!(
        ".{}.{}.cs-tmp",
        name.to_string_lossy(),
        std::process::id()
    ));
    write_tmp(&tmp, path, contents)?;
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("無法更新 {}", path.display()));
    }
    Ok(())
}

#[cfg(unix)]
fn write_tmp(tmp: &Path, target: &Path, contents: &str) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(tmp)
        .with_context(|| format!("無法寫入 {}", tmp.display()))?;
    f.write_all(contents.as_bytes())
        .with_context(|| format!("無法寫入 {}", tmp.display()))?;
    let _ = f.sync_all();
    // 目標檔已存在就沿用其權限；不存在則維持從嚴的 0600
    if let Ok(meta) = fs::metadata(target) {
        fs::set_permissions(tmp, meta.permissions())
            .with_context(|| format!("無法設定 {} 的權限", tmp.display()))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn write_tmp(tmp: &Path, _target: &Path, contents: &str) -> Result<()> {
    fs::write(tmp, contents).with_context(|| format!("無法寫入 {}", tmp.display()))
}

/// 對 ~/.config/cs/.lock 取得 exclusive 檔案鎖，序列化整段 read-modify-write。
/// 回傳的 File 存活期間持有鎖，drop 時自動釋放。
pub fn acquire_lock() -> Result<fs::File> {
    let lock_path = Config::path()?.with_file_name(".lock");
    if let Some(dir) = lock_path.parent() {
        fs::create_dir_all(dir)
            .with_context(|| format!("無法建立目錄 {}", dir.display()))?;
    }
    let f = fs::File::create(&lock_path)
        .with_context(|| format!("無法建立鎖檔 {}", lock_path.display()))?;
    f.lock().context("無法取得檔案鎖")?;
    Ok(f)
}
