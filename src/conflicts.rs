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
    /// 使用者直接按 Enter 時是否遮蔽
    pub default_mask: bool,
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

/// 規則的排除條件：(profile, 還原後的 env) → 成立時整條規則不適用
type SkipIf = fn(&Profile, &Map<String, Value>) -> bool;

struct Rule {
    triggers: &'static [&'static str],
    leftovers: &'static [&'static str],
    /// {t} 代入 trigger 鍵名、{k} 代入殘留鍵名
    reason: &'static str,
    /// 成立時整條規則不適用
    skip_if: Option<SkipIf>,
    /// 直接按 Enter 時是否遮蔽；遮蔽會讓設定失效的規則預設保留
    default_mask: bool,
}

/// 衝突規則表：profile 含 triggers 之一、env 殘留 leftovers 之一（且不在 profile 內）即成立。
/// 依 Claude Code 的認證優先序：殘留的第三方認證/端點會蓋過或劫持 profile 想要的連線方式。
const RULES: &[Rule] = &[
    Rule {
        triggers: &["CLAUDE_CODE_OAUTH_TOKEN"],
        leftovers: &["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_API_KEY"],
        reason: "殘留的 {k} 會優先於 OAuth 登入，可能仍用舊憑證連線",
        skip_if: None,
        default_mask: true,
    },
    Rule {
        triggers: &["CLAUDE_CODE_OAUTH_TOKEN"],
        leftovers: &["ANTHROPIC_BASE_URL"],
        reason: "殘留的 {k} 會把請求導向該端點，OAuth token 也會一併送給它",
        skip_if: None,
        default_mask: true,
    },
    Rule {
        triggers: &["CLAUDE_CODE_OAUTH_TOKEN"],
        leftovers: MODEL_KEYS,
        reason: "殘留的自訂模型名稱在官方端點可能不存在",
        skip_if: None,
        default_mask: true,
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
        skip_if: None,
        default_mask: true,
    },
    Rule {
        triggers: &["ANTHROPIC_BASE_URL"],
        leftovers: &["CLAUDE_CODE_OAUTH_TOKEN"],
        reason: "殘留的 OAuth token 可能被當作憑證送往 profile 指向的第三方端點",
        skip_if: None,
        default_mask: true,
    },
    Rule {
        triggers: &["ANTHROPIC_API_KEY"],
        leftovers: &["ANTHROPIC_AUTH_TOKEN"],
        reason: "ANTHROPIC_AUTH_TOKEN 優先序高於 {t}，殘留時會用它認證而非 profile 設的 key",
        skip_if: None,
        default_mask: true,
    },
    Rule {
        triggers: &["ANTHROPIC_AUTH_TOKEN"],
        leftovers: &["ANTHROPIC_API_KEY"],
        reason: "殘留的 {k} 雖優先序較低，但會在移除 {t} 後接手認證，容易連錯",
        skip_if: None,
        default_mask: true,
    },
    // 排在兩條憑證優先序規則之後：profile 有自己的憑證時，由上面那兩條說明真正的衝突
    Rule {
        triggers: &["ANTHROPIC_BASE_URL"],
        leftovers: &["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_API_KEY"],
        reason: "profile 沒有設定憑證，殘留的 {k} 會被送往新端點，對方不認得就會 401；建議用 cs e 補上該端點的 token",
        skip_if: Some(same_endpoint_or_cloud),
        // 遮蔽等於拿掉唯一的憑證，預設保留
        default_mask: false,
    },
    Rule {
        triggers: &["ANTHROPIC_BASE_URL"],
        leftovers: MODEL_KEYS,
        reason: "殘留的模型名稱可能不適用於 profile 指向的新端點",
        skip_if: None,
        default_mask: true,
    },
    Rule {
        triggers: PROVIDER_FLAGS,
        leftovers: PROVIDER_FLAGS,
        reason: "多個雲端供應商旗標同時存在時只有一個生效，殘留的 {k} 可能蓋過 {t}",
        skip_if: None,
        default_mask: true,
    },
];

/// 端點沒變（殘留的憑證本來就是給它用的），或改走雲端供應商（不用這些憑證）
fn same_endpoint_or_cloud(profile: &Profile, env: &Map<String, Value>) -> bool {
    if PROVIDER_FLAGS.iter().any(|f| profile.contains_key(*f)) {
        return true;
    }
    let norm = |u: &str| u.trim().trim_end_matches('/').to_string();
    // env 沒設 BASE_URL 時，Claude Code 連的就是官方端點
    let current = env
        .get("ANTHROPIC_BASE_URL")
        .map(value_str)
        .unwrap_or_else(|| "https://api.anthropic.com".to_string());
    profile
        .get("ANTHROPIC_BASE_URL")
        .is_some_and(|p| norm(p) == norm(&current))
}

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
        if rule.skip_if.is_some_and(|skip| skip(profile, env)) {
            continue;
        }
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
                default_mask: rule.default_mask,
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
    fn base_url_without_credential_flags_leftover_token() {
        // profile 只改端點：殘留的舊憑證會被送去新端點
        let p = profile(&[("ANTHROPIC_BASE_URL", "http://127.0.0.1:8787")]);
        let e = env(&[
            ("ANTHROPIC_AUTH_TOKEN", "sk-old"),
            ("ANTHROPIC_API_KEY", "sk-k"),
        ]);
        let keys: Vec<String> = find(&p, &e).into_iter().map(|c| c.key).collect();
        assert_eq!(keys, ["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_API_KEY"]);
    }

    #[test]
    fn base_url_rule_defaults_to_keep() {
        let p = profile(&[("ANTHROPIC_BASE_URL", "http://127.0.0.1:8787")]);
        let e = env(&[("ANTHROPIC_AUTH_TOKEN", "sk-old")]);
        assert!(!find(&p, &e)[0].default_mask);
    }

    #[test]
    fn same_endpoint_not_flagged() {
        let p = profile(&[
            ("ANTHROPIC_BASE_URL", "https://relay-a.example/"),
            ("ANTHROPIC_MODEL", "claude-opus-5"),
        ]);
        let e = env(&[
            ("ANTHROPIC_BASE_URL", "https://relay-a.example"),
            ("ANTHROPIC_AUTH_TOKEN", "sk-a"),
        ]);
        assert!(find(&p, &e).is_empty());
    }

    #[test]
    fn own_credential_keeps_precedence_reason() {
        let p = profile(&[("ANTHROPIC_BASE_URL", "http://p"), ("ANTHROPIC_API_KEY", "sk-new")]);
        let e = env(&[("ANTHROPIC_AUTH_TOKEN", "sk-old")]);
        let c = find(&p, &e);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].trigger, "ANTHROPIC_API_KEY");
        assert!(c[0].default_mask);
        let p = profile(&[("ANTHROPIC_BASE_URL", "http://p"), ("ANTHROPIC_AUTH_TOKEN", "sk-new")]);
        let e = env(&[("ANTHROPIC_API_KEY", "sk-old")]);
        assert_eq!(find(&p, &e)[0].trigger, "ANTHROPIC_AUTH_TOKEN");
    }

    #[test]
    fn official_endpoint_without_env_base_url_not_flagged() {
        let p = profile(&[("ANTHROPIC_BASE_URL", "https://api.anthropic.com/")]);
        let e = env(&[("ANTHROPIC_API_KEY", "sk-ant-x")]);
        assert!(find(&p, &e).is_empty());
    }

    #[test]
    fn cloud_provider_profile_not_flagged() {
        let p = profile(&[("ANTHROPIC_BASE_URL", "http://p"), ("CLAUDE_CODE_USE_BEDROCK", "1")]);
        let e = env(&[("ANTHROPIC_AUTH_TOKEN", "sk-old")]);
        assert!(find(&p, &e).iter().all(|c| c.key != "ANTHROPIC_AUTH_TOKEN"));
    }

    #[test]
    fn base_url_with_own_token_no_conflict() {
        let p = profile(&[
            ("ANTHROPIC_BASE_URL", "http://127.0.0.1:8787"),
            ("ANTHROPIC_AUTH_TOKEN", "sk-new"),
        ]);
        let e = env(&[("ANTHROPIC_AUTH_TOKEN", "sk-old")]);
        assert!(find(&p, &e).is_empty());
    }

    #[test]
    fn sensitive_value_masked() {
        let p = profile(&[("ANTHROPIC_BASE_URL", "http://10.0.0.5:1")]);
        let e = env(&[("CLAUDE_CODE_OAUTH_TOKEN", "sk-ant-oat01-abcdefghijklmnop")]);
        let c = find(&p, &e);
        assert!(!c[0].display_value.contains("abcdefghijklmnop"));
    }
}
