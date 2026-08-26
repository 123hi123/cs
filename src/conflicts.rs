use crate::config::{Config, Profile};
use anyhow::{Context, Result};
use serde_json::{Map, Value};

/// 套用 profile 後仍會殘留在 env、且會干擾 profile 行為的鍵
pub struct Conflict {
    /// 殘留的鍵名
    pub key: String,
    /// profile 中觸發此衝突的鍵
    pub trigger: String,
    /// 為什麼衝突（給使用者看的說明）
    pub reason: String,
    /// 殘留鍵目前的值（敏感值已遮蔽），供使用者判斷
    pub display_value: String,
}

const MODEL_KEYS: &[&str] = &[
    "ANTHROPIC_MODEL",
    "ANTHROPIC_DEFAULT_MODEL",
    "ANTHROPIC_SMALL_FAST_MODEL",
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    "ANTHROPIC_DEFAULT_FABLE_MODEL",
    "CLAUDE_CODE_SUBAGENT_MODEL",
];

const PROVIDER_FLAGS: &[&str] = &[
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
];

struct Rule {
    triggers: &'static [&'static str],
    leftovers: &'static [&'static str],
    /// {t} 代入 trigger 鍵名、{k} 代入殘留鍵名
    reason: &'static str,
}

/// 衝突規則表：profile 含 triggers 之一、env 殘留 leftovers 之一（且不在 profile 內）即成立。
/// 依 Claude Code 的認證優先序：殘留的第三方認證/端點會蓋過或劫持 profile 想要的連線方式。
const RULES: &[Rule] = &[
    Rule {
        triggers: &["CLAUDE_CODE_OAUTH_TOKEN"],
        leftovers: &["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_API_KEY"],
        reason: "殘留的 {k} 會優先於 OAuth 登入，可能仍用舊憑證連線",
    },
    Rule {
        triggers: &["CLAUDE_CODE_OAUTH_TOKEN"],
        leftovers: &["ANTHROPIC_BASE_URL"],
        reason: "殘留的 {k} 會把請求導向該端點，OAuth token 也會一併送給它",
    },
    Rule {
        triggers: &["CLAUDE_CODE_OAUTH_TOKEN"],
        leftovers: MODEL_KEYS,
        reason: "殘留的自訂模型名稱在官方端點可能不存在",
    },
    Rule {
        triggers: &[
            "CLAUDE_CODE_OAUTH_TOKEN",
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_BASE_URL",
        ],
        leftovers: PROVIDER_FLAGS,
        reason: "殘留的 {k} 會改走該雲端供應商，profile 的 API 設定會被忽略",
    },
    Rule {
        triggers: &["ANTHROPIC_BASE_URL"],
        leftovers: &["CLAUDE_CODE_OAUTH_TOKEN"],
        reason: "殘留的 OAuth token 可能被當作憑證送往 profile 指向的第三方端點",
    },
    Rule {
        triggers: &["ANTHROPIC_API_KEY"],
        leftovers: &["ANTHROPIC_AUTH_TOKEN"],
        reason: "ANTHROPIC_AUTH_TOKEN 優先序高於 {t}，殘留時會用它認證而非 profile 設的 key",
    },
    Rule {
        triggers: &["ANTHROPIC_AUTH_TOKEN"],
        leftovers: &["ANTHROPIC_API_KEY"],
        reason: "殘留的 {k} 雖優先序較低，但會在移除 {t} 後接手認證，容易連錯",
    },
    Rule {
        triggers: &["ANTHROPIC_BASE_URL"],
        leftovers: MODEL_KEYS,
        reason: "殘留的模型名稱可能不適用於 profile 指向的新端點",
    },
    Rule {
        triggers: PROVIDER_FLAGS,
        leftovers: PROVIDER_FLAGS,
        reason: "多個雲端供應商旗標同時存在時只有一個生效，殘留的 {k} 可能蓋過 {t}",
    },
];

fn value_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// 找出套用 profile 後仍殘留且衝突的 env 鍵（env 需為「還原上一個 profile 後」的狀態）
pub fn find(profile: &Profile, env: &Map<String, Value>) -> Vec<Conflict> {
    let mut out: Vec<Conflict> = Vec::new();
    for rule in RULES {
        let Some(trigger) = rule.triggers.iter().find(|t| profile.contains_key(**t)) else {
            continue;
        };
        for k in rule.leftovers {
            if profile.contains_key(*k) {
                continue;
            }
            let Some(v) = env.get(*k) else { continue };
            if out.iter().any(|c| c.key == *k) {
                continue;
            }
            let display = value_str(v);
            out.push(Conflict {
                key: (*k).to_string(),
                trigger: (*trigger).to_string(),
                reason: rule.reason.replace("{t}", trigger).replace("{k}", k),
                display_value: crate::mask_value(k, &display),
            });
        }
    }
    out
}

/// 尚未做過遮蔽決定的衝突（做過的存在 cfg.masks，套用時直接沿用）。
/// 以「還原目前 applied 之後」的 env 模擬切換當下的殘留狀態。
pub fn plan_unresolved(cfg: &Config, name: &str) -> Result<Vec<Conflict>> {
    let profile = cfg
        .profiles
        .get(name)
        .with_context(|| format!("找不到 profile '{name}'"))?;
    let path = cfg
        .settings_path
        .as_ref()
        .context("尚未設定 settings.json 路徑，請先執行 cs")?;
    let settings = crate::switcher::load_settings(path)?;
    let mut env = match settings.get("env") {
        Some(Value::Object(m)) => m.clone(),
        _ => Map::new(),
    };
    for (k, orig) in &cfg.applied {
        if orig.is_null() {
            env.shift_remove(k);
        } else {
            env.insert(k.clone(), orig.clone());
        }
    }
    let decided = cfg.masks.get(name);
    Ok(find(profile, &env)
        .into_iter()
        .filter(|c| decided.and_then(|m| m.get(&c.key)).is_none())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use indexmap::IndexMap;

    fn profile(pairs: &[(&str, &str)]) -> Profile {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect::<IndexMap<_, _>>()
    }

    fn env(pairs: &[(&str, &str)]) -> Map<String, Value> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), Value::String(v.to_string())))
            .collect()
    }

    #[test]
    fn oauth_vs_leftover_proxy() {
        let p = profile(&[("CLAUDE_CODE_OAUTH_TOKEN", "sk-x")]);
        let e = env(&[
            ("ANTHROPIC_BASE_URL", "http://10.0.0.5:8317"),
            ("ANTHROPIC_AUTH_TOKEN", "tok"),
            ("OTHER", "1"),
        ]);
        let c = find(&p, &e);
        let keys: Vec<&str> = c.iter().map(|c| c.key.as_str()).collect();
        assert!(keys.contains(&"ANTHROPIC_BASE_URL"));
        assert!(keys.contains(&"ANTHROPIC_AUTH_TOKEN"));
        assert!(!keys.contains(&"OTHER"));
    }

    #[test]
    fn proxy_vs_leftover_oauth() {
        let p = profile(&[
            ("ANTHROPIC_BASE_URL", "http://10.0.0.5:8317"),
            ("ANTHROPIC_AUTH_TOKEN", "tok"),
        ]);
        let e = env(&[("CLAUDE_CODE_OAUTH_TOKEN", "sk-x")]);
        let c = find(&p, &e);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].key, "CLAUDE_CODE_OAUTH_TOKEN");
    }

    #[test]
    fn key_in_profile_is_not_conflict() {
        let p = profile(&[
            ("CLAUDE_CODE_OAUTH_TOKEN", "sk-x"),
            ("ANTHROPIC_MODEL", "claude-opus-5"),
        ]);
        let e = env(&[("ANTHROPIC_MODEL", "proxy-model")]);
        assert!(find(&p, &e).is_empty());
    }

    #[test]
    fn leftover_model_flagged_for_oauth() {
        let p = profile(&[("CLAUDE_CODE_OAUTH_TOKEN", "sk-x")]);
        let e = env(&[("ANTHROPIC_MODEL", "proxy-model")]);
        let c = find(&p, &e);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].key, "ANTHROPIC_MODEL");
    }

    #[test]
    fn dedup_across_rules() {
        // BASE_URL 殘留同時命中規則 2 與 4 的來源鍵，只回報一次
        let p = profile(&[("CLAUDE_CODE_OAUTH_TOKEN", "sk-x")]);
        let e = env(&[("ANTHROPIC_BASE_URL", "http://10.0.0.5:1")]);
        assert_eq!(find(&p, &e).len(), 1);
    }

    #[test]
    fn provider_flags_mutually_exclusive() {
        let p = profile(&[("CLAUDE_CODE_USE_BEDROCK", "1")]);
        let e = env(&[("CLAUDE_CODE_USE_VERTEX", "1")]);
        let c = find(&p, &e);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].key, "CLAUDE_CODE_USE_VERTEX");
    }

    #[test]
    fn sensitive_value_masked() {
        let p = profile(&[("ANTHROPIC_BASE_URL", "http://10.0.0.5:1")]);
        let e = env(&[("CLAUDE_CODE_OAUTH_TOKEN", "sk-ant-oat01-abcdefghijklmnop")]);
        let c = find(&p, &e);
        assert!(!c[0].display_value.contains("abcdefghijklmnop"));
    }
}
