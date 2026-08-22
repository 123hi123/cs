use indexmap::IndexMap;
use serde_json::Value;

#[derive(Default, Clone)]
pub struct Parsed {
    pub entries: IndexMap<String, String>,
    pub warnings: Vec<String>,
}

/// 把使用者貼上的任意內容解析成 KEY → VALUE。
/// 支援混貼以下格式：
///   export KEY="value" / export KEY=value / KEY=value
///   "KEY": "value",  （JSON 片段，含尾逗號、缺引號）
///   完整 JSON 物件（含整份 settings.json，只取 env 區塊）
pub fn parse(text: &str) -> Parsed {
    let mut out = Parsed::default();
    let trimmed = text.trim();

    // 整段是 JSON 物件的話走 JSON 路徑；尾逗號先修復再重試
    if trimmed.starts_with('{') {
        if let Some(obj) = parse_json_object(trimmed) {
            flatten_json(&obj, &mut out);
            return out;
        }
    }

    for raw in text.lines() {
        let mut line = raw.trim();
        if line.is_empty() {
            continue;
        }
        // 行首的 '{'（單行 JSON 物件開頭）先剝掉
        line = line.strip_prefix('{').unwrap_or(line).trim();
        // 反覆剝除行尾的 ',' 與「未配對」的 '}'（行內 '}' 多於 '{' 時才剝，
        // 避免破壞 KEY={a} 這類值裡自帶大括號的內容）
        loop {
            let t = line.trim_end();
            if let Some(rest) = t.strip_suffix(',') {
                line = rest;
            } else if t.ends_with('}') && t.matches('}').count() > t.matches('{').count() {
                line = &t[..t.len() - 1];
            } else {
                line = t;
                break;
            }
        }
        // 純結構符號或註解行直接略過
        if line.is_empty()
            || line == "{"
            || line == "}"
            || line == "]"
            || line == "];"
            || line.ends_with('{')
            || line.ends_with('[')
            || line.starts_with('#')
            || line.starts_with("//")
        {
            continue;
        }
        if let Some(rest) = line.strip_prefix("export ") {
            line = rest.trim_start();
        }

        // 以先出現的 ':' 或 '=' 當分隔（值裡的 ':' '=' 不受影響）
        let sep = match (line.find(':'), line.find('=')) {
            (Some(c), Some(e)) => c.min(e),
            (Some(c), None) => c,
            (None, Some(e)) => e,
            (None, None) => {
                out.warnings.push(format!("無法解析：{}", raw.trim()));
                continue;
            }
        };
        let key = clean_key(&line[..sep]);
        let vraw = line[sep + 1..].trim();

        if key.is_empty()
            || !key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            out.warnings.push(format!("無效的鍵名：{}", raw.trim()));
            continue;
        }

        // 值是合法 JSON 物件：單行 "env": {...} 片段 → 展開其內容；
        // 其他鍵的物件值跳過。不是合法物件（如 FOO={a}）則當一般字串。
        if vraw.starts_with('{') {
            if let Some(obj) = parse_json_object(vraw) {
                if key == "env" {
                    flatten_json(&obj, &mut out);
                } else {
                    out.warnings.push(format!("略過非純量值：{key}"));
                }
                continue;
            }
        }
        if vraw.starts_with('[') {
            out.warnings.push(format!("略過非純量值：{key}"));
            continue;
        }

        warn_if_odd_key(&key, &mut out.warnings);
        out.entries.insert(key, clean_value(vraw));
    }
    out
}

fn parse_json_object(s: &str) -> Option<serde_json::Map<String, Value>> {
    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(s) {
        return Some(obj);
    }
    // 移除尾逗號後重試（常見於從 settings.json 部分複製）
    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&strip_trailing_commas(s)) {
        return Some(obj);
    }
    None
}

/// 移除 '}' 或 ']' 前的尾逗號（跳過字串字面值內的內容）
fn strip_trailing_commas(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut result = String::with_capacity(s.len());
    let mut in_str = false;
    let mut escape = false;
    for (i, &c) in chars.iter().enumerate() {
        if in_str {
            result.push(c);
            if escape {
                escape = false;
            } else if c == '\\' {
                escape = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match c {
            '"' => {
                in_str = true;
                result.push(c);
            }
            ',' => {
                let mut j = i + 1;
                while j < chars.len() && chars[j].is_whitespace() {
                    j += 1;
                }
                if j >= chars.len() || chars[j] == '}' || chars[j] == ']' {
                    // 尾逗號，略過
                } else {
                    result.push(c);
                }
            }
            _ => result.push(c),
        }
    }
    result
}

fn flatten_json(obj: &serde_json::Map<String, Value>, out: &mut Parsed) {
    // 貼的是整份 settings.json 的話只取 env 區塊
    let (src, from_env) = if let Some(Value::Object(env)) = obj.get("env") {
        if obj.len() > 1 {
            out.warnings
                .push("偵測到完整 settings.json，只擷取 env 區塊".to_string());
        }
        (env, true)
    } else {
        (obj, false)
    };
    for (k, v) in src {
        match v {
            Value::String(s) => {
                if !from_env {
                    warn_if_odd_key(k, &mut out.warnings);
                }
                out.entries.insert(k.clone(), s.clone());
            }
            Value::Number(n) => {
                if !from_env {
                    warn_if_odd_key(k, &mut out.warnings);
                }
                out.entries.insert(k.clone(), n.to_string());
            }
            Value::Bool(b) => {
                if !from_env {
                    warn_if_odd_key(k, &mut out.warnings);
                }
                out.entries.insert(k.clone(), b.to_string());
            }
            _ => out.warnings.push(format!("略過非純量值：{k}")),
        }
    }
}

/// 環境變數通常是全大寫；出現小寫多半是誤貼了 settings.json 的其他設定
fn warn_if_odd_key(key: &str, warnings: &mut Vec<String>) {
    if key.chars().any(|c| c.is_ascii_lowercase()) {
        warnings.push(format!("『{key}』看起來不像環境變數名稱，請確認"));
    }
}

fn clean_key(s: &str) -> String {
    s.trim()
        .trim_start_matches('{')
        .trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .trim()
        .to_string()
}

fn clean_value(s: &str) -> String {
    let s = s.trim();
    match serde_json::from_str::<Value>(s) {
        Ok(Value::String(v)) => return v,
        // 數字保留原文（避免 1.50 → 1.5、1e3 → 1000 之類的改寫）
        Ok(Value::Number(_)) | Ok(Value::Bool(_)) => return s.to_string(),
        _ => {}
    }
    // 不是 JSON 就把成對的引號剝掉
    let b = s.as_bytes();
    if b.len() >= 2
        && ((b[0] == b'"' && b[b.len() - 1] == b'"')
            || (b[0] == b'\'' && b[b.len() - 1] == b'\''))
    {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_export_lines() {
        let p = parse("export ANTHROPIC_BASE_URL=\"http://192.168.1.203:8317\"\nexport ANTHROPIC_AUTH_TOKEN=\"joe\"");
        assert_eq!(p.entries["ANTHROPIC_BASE_URL"], "http://192.168.1.203:8317");
        assert_eq!(p.entries["ANTHROPIC_AUTH_TOKEN"], "joe");
        assert!(p.warnings.is_empty());
    }

    #[test]
    fn parses_export_without_quotes() {
        let p = parse("export CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1\nexport CLAUDE_CODE_ATTRIBUTION_HEADER=0");
        assert_eq!(p.entries["CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"], "1");
        assert_eq!(p.entries["CLAUDE_CODE_ATTRIBUTION_HEADER"], "0");
    }

    #[test]
    fn parses_json_fragment_with_trailing_commas() {
        let p = parse("\"CLAUDE_CODE_DISABLE_FEEDBACK_SURVEY\": \"1\",\n    \"ANTHROPIC_CUSTOM_MODEL_OPTION\": \"fable\",");
        assert_eq!(p.entries["CLAUDE_CODE_DISABLE_FEEDBACK_SURVEY"], "1");
        assert_eq!(p.entries["ANTHROPIC_CUSTOM_MODEL_OPTION"], "fable");
    }

    #[test]
    fn parses_fragment_missing_leading_quote() {
        let p = parse("CLAUDE_CODE_DISABLE_FEEDBACK_SURVEY\": \"1\",");
        assert_eq!(p.entries["CLAUDE_CODE_DISABLE_FEEDBACK_SURVEY"], "1");
    }

    #[test]
    fn parses_whole_json_object() {
        let p = parse("{\"A\": \"1\", \"B\": 2}");
        assert_eq!(p.entries["A"], "1");
        assert_eq!(p.entries["B"], "2");
    }

    #[test]
    fn full_settings_json_takes_env_only() {
        let p = parse("{\"env\": {\"A\": \"1\"}, \"model\": \"fable\"}");
        assert_eq!(p.entries.len(), 1);
        assert_eq!(p.entries["A"], "1");
    }

    #[test]
    fn url_value_with_colon_survives() {
        let p = parse("\"ANTHROPIC_BASE_URL\": \"http://localhost:8080\",");
        assert_eq!(p.entries["ANTHROPIC_BASE_URL"], "http://localhost:8080");
    }

    #[test]
    fn env_block_fragment() {
        let p = parse("\"env\": {\n  \"A\": \"1\",\n  \"B\": \"2\"\n}");
        assert_eq!(p.entries["A"], "1");
        assert_eq!(p.entries["B"], "2");
    }

    #[test]
    fn mixed_formats() {
        let p = parse("export FOO=bar\n\"BAZ\": \"qux\",");
        assert_eq!(p.entries["FOO"], "bar");
        assert_eq!(p.entries["BAZ"], "qux");
    }

    #[test]
    fn value_with_equals_sign_json_style() {
        let p = parse("\"TOKEN\": \"abc=def\"");
        assert_eq!(p.entries["TOKEN"], "abc=def");
    }

    // ── 審查修正的回歸測試 ──

    #[test]
    fn single_line_object_with_trailing_comma() {
        let p = parse("{\"A\": \"1\",}");
        assert_eq!(p.entries["A"], "1");
    }

    #[test]
    fn closing_brace_on_value_line() {
        let p = parse("\"A\": \"1\",\n\"B\": \"2\"}");
        assert_eq!(p.entries["A"], "1");
        assert_eq!(p.entries["B"], "2");
    }

    #[test]
    fn braces_inside_value_preserved() {
        let p = parse("export FOO={a}");
        assert_eq!(p.entries["FOO"], "{a}");
    }

    #[test]
    fn single_line_env_fragment() {
        let p = parse("\"env\": {\"A\": \"1\", \"B\": \"2\"}");
        assert_eq!(p.entries["A"], "1");
        assert_eq!(p.entries["B"], "2");
    }

    #[test]
    fn full_settings_with_trailing_commas_takes_env_only() {
        let p = parse(
            "{\n  \"env\": {\n    \"A\": \"1\",\n  },\n  \"model\": \"opus\",\n  \"permissions\": { \"allow\": [\n  ] },\n}",
        );
        assert_eq!(p.entries.len(), 1);
        assert_eq!(p.entries["A"], "1");
    }

    #[test]
    fn numbers_keep_original_text() {
        let p = parse("export V=1.50\nexport E=1e3\nexport BIG=99999999999999999999999999");
        assert_eq!(p.entries["V"], "1.50");
        assert_eq!(p.entries["E"], "1e3");
        assert_eq!(p.entries["BIG"], "99999999999999999999999999");
    }

    #[test]
    fn settings_without_env_warns_odd_keys() {
        let p = parse("{\"model\": \"opus\", \"alwaysThinkingEnabled\": true}");
        assert!(p.warnings.iter().any(|w| w.contains("model")));
        assert!(p.warnings.iter().any(|w| w.contains("alwaysThinkingEnabled")));
    }

    #[test]
    fn array_values_skipped_with_warning() {
        let p = parse("\"allow\": [\n\"deny\": []");
        assert!(p.entries.is_empty());
    }
}
