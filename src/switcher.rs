use crate::config::{atomic_write, Config};
use anyhow::{bail, Context, Result};
use indexmap::IndexMap;
use serde_json::{Map, Value};
use std::path::Path;

pub struct SwitchReport {
    /// 這次套用的鍵值
    pub set: Vec<(String, String)>,
    /// 上一個 profile 改過、這次還原回原始值的鍵
    pub reverted: Vec<String>,
    /// 依使用者的遮蔽決定暫時移除的殘留衝突鍵（切走時會還原）
    pub masked: Vec<String>,
}

pub fn load_settings(path: &Path) -> Result<Map<String, Value>> {
    if !path.exists() {
        return Ok(Map::new());
    }
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("無法讀取 {}", path.display()))?;
    if text.trim().is_empty() {
        return Ok(Map::new());
    }
    let v: Value = serde_json::from_str(&text)
        .with_context(|| format!("{} 不是有效的 JSON", path.display()))?;
    match v {
        Value::Object(m) => Ok(m),
        _ => bail!("{} 的頂層不是 JSON 物件", path.display()),
    }
}

fn save_settings(path: &Path, settings: Map<String, Value>) -> Result<()> {
    let text = serde_json::to_string_pretty(&Value::Object(settings))? + "\n";
    atomic_write(path, &text)
}

fn env_mut(settings: &mut Map<String, Value>) -> Result<&mut Map<String, Value>> {
    if !settings.contains_key("env") {
        settings.insert("env".to_string(), Value::Object(Map::new()));
    }
    match settings.get_mut("env") {
        Some(Value::Object(m)) => Ok(m),
        _ => bail!("settings.json 裡的 \"env\" 不是物件"),
    }
}

/// 切換 profile：
/// 1. 讀取當下的 settings.json（保留使用者平常自己改的所有設定）
/// 2. 把上一個 profile 蓋掉的鍵還原回套用前的原始值（原本不存在的就移除）
/// 3. 套用新 profile 的鍵，並記下套用前的原始值供下次還原
pub fn apply_profile(cfg: &mut Config, name: &str) -> Result<SwitchReport> {
    // 鎖住整段 read-modify-write，並在鎖內重讀最新狀態，避免多個 cs 行程互相覆蓋
    let _lock = crate::config::acquire_lock()?;
    reload_locked(cfg)?;
    let profile = cfg
        .profiles
        .get(name)
        .cloned()
        .with_context(|| format!("找不到 profile '{name}'"))?;
    let path = cfg
        .settings_path
        .clone()
        .context("尚未設定 settings.json 路徑，請先執行 cs")?;

    let mut settings = load_settings(&path)?;
    let env = env_mut(&mut settings)?;

    let mut reverted = Vec::new();
    for (k, orig) in cfg.applied.clone() {
        if orig.is_null() {
            env.shift_remove(&k);
        } else {
            env.insert(k.clone(), orig);
        }
        if !profile.contains_key(&k) {
            reverted.push(k);
        }
    }

    let mut set = Vec::new();
    let mut applied = IndexMap::new();
    for (k, v) in &profile {
        let orig = env.get(k).cloned().unwrap_or(Value::Null);
        applied.insert(k.clone(), orig);
        env.insert(k.clone(), Value::String(v.clone()));
        set.push((k.clone(), v.clone()));
    }

    // 使用者決定遮蔽的殘留衝突鍵：暫時移除並記進 applied，切走或 cs off 時會還原
    let mut masked = Vec::new();
    if let Some(decisions) = cfg.masks.get(name) {
        for (k, mask) in decisions.clone() {
            if !mask || profile.contains_key(&k) {
                continue;
            }
            if let Some(orig) = env.get(&k).cloned() {
                applied.insert(k.clone(), orig);
                env.shift_remove(&k);
                masked.push(k);
            }
        }
    }

    // 兩段式提交：先把「舊 applied ∪ 新 applied」存進 config（兩者對共同鍵記錄的
    // 原始值相同），再寫 settings。任一步失敗，config 裡的 applied 都足以由
    // cs off / 下次切換完整還原，不會有鍵洩漏。
    let mut merged = cfg.applied.clone();
    for (k, v) in &applied {
        if !merged.contains_key(k) {
            merged.insert(k.clone(), v.clone());
        }
    }
    cfg.applied = merged;
    cfg.active = Some(name.to_string());
    cfg.save()?;
    save_settings(&path, settings)?;
    // 成功後收斂為只含新 profile 的鍵；此步失敗不影響還原正確性（merged 還原冪等）
    cfg.applied = applied;
    cfg.save()?;
    Ok(SwitchReport {
        set,
        reverted,
        masked,
    })
}

/// cs u <name> 的差異報告
pub struct UpdateReport {
    pub added: Vec<(String, String)>,
    pub changed: Vec<(String, String, String)>,
    pub removed: Vec<(String, String)>,
    pub skipped: Vec<String>,
}

/// cs u <name>：把 profile 更換成 settings.json env 的目前完整內容（重新快照）。
/// 之後套用該 profile 就會重現「現在」的 env 狀態。
pub fn update_profile_from_env(cfg: &mut Config, name: &str) -> Result<UpdateReport> {
    let path = cfg
        .settings_path
        .clone()
        .context("尚未設定 settings.json 路徑，請先執行 cs")?;
    let settings = load_settings(&path)?;
    let env = match settings.get("env") {
        Some(Value::Object(m)) => m.clone(),
        _ => Map::new(),
    };
    if env.values().all(|v| v.is_null() || v.is_object() || v.is_array()) {
        bail!("settings.json 的 env 目前沒有可儲存的設定，取消更新（避免把 profile 清空）");
    }
    let (updated, report) = Config::update(|c| {
        let profile = c
            .profiles
            .get_mut(name)
            .with_context(|| format!("找不到 profile '{name}'（cs ls 可列出全部）"))?;
        let mut fresh: IndexMap<String, String> = IndexMap::new();
        let mut skipped = Vec::new();
        for (k, v) in &env {
            match v {
                Value::String(s) => {
                    fresh.insert(k.clone(), s.clone());
                }
                Value::Number(n) => {
                    fresh.insert(k.clone(), n.to_string());
                }
                Value::Bool(b) => {
                    fresh.insert(k.clone(), b.to_string());
                }
                _ => skipped.push(k.clone()),
            }
        }
        let mut report = UpdateReport {
            added: Vec::new(),
            changed: Vec::new(),
            removed: Vec::new(),
            skipped,
        };
        for (k, v) in &fresh {
            match profile.get(k) {
                None => report.added.push((k.clone(), v.clone())),
                Some(old) if old != v => {
                    report.changed.push((k.clone(), old.clone(), v.clone()))
                }
                _ => {}
            }
        }
        for (k, v) in profile.iter() {
            if !fresh.contains_key(k) {
                report.removed.push((k.clone(), v.clone()));
            }
        }
        let keys_changed = !crate::config::same_keys(profile, &fresh);
        *profile = fresh;
        // 鍵集合變了，舊的遮蔽決定（以鍵名記錄）可能不再適用，重新詢問
        if keys_changed {
            c.masks.shift_remove(name);
        }
        // 若 name 是使用中的 profile：env 本來就等於新內容，不重寫 settings；
        // applied 保留原記錄，切走時仍以套用前的原始值還原
        Ok(report)
    })?;
    *cfg = updated;
    Ok(report)
}

/// 在持有鎖的情況下重讀 config，避免使用啟動時載入的過期狀態
fn reload_locked(cfg: &mut Config) -> Result<()> {
    *cfg = Config::load()?;
    Ok(())
}

/// 還原目前 profile 的所有變更，回到未套用任何 profile 的狀態
pub fn revert_active(cfg: &mut Config) -> Result<Vec<String>> {
    let _lock = crate::config::acquire_lock()?;
    reload_locked(cfg)?;
    if cfg.applied.is_empty() {
        cfg.active = None;
        cfg.save()?;
        return Ok(Vec::new());
    }
    let path = cfg
        .settings_path
        .clone()
        .context("尚未設定 settings.json 路徑，請先執行 cs")?;

    let mut settings = load_settings(&path)?;
    let env = env_mut(&mut settings)?;
    let mut reverted = Vec::new();
    for (k, orig) in cfg.applied.clone() {
        if orig.is_null() {
            env.shift_remove(&k);
        } else {
            env.insert(k.clone(), orig);
        }
        reverted.push(k);
    }
    save_settings(&path, settings)?;
    cfg.applied = IndexMap::new();
    cfg.active = None;
    cfg.save()?;
    Ok(reverted)
}
