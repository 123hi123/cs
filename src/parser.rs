use indexmap::IndexMap;
use serde_json::Value;

#[derive(Default, Clone)]
pub struct Parsed {
    pub entries: IndexMap<String, String>,
    /// 值可能有問題（被截斷、被斷行、有內容沒解析到），儲存前要使用者確認
    pub warnings: Vec<String>,
    /// 純提示（略過了哪些內容、鍵名少見），不影響儲存
    pub notices: Vec<String>,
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
            flatten_json(&obj, false, &mut out);
            warn_whitespace_values(&mut out);
            return out;
        }
        // 從終端機複製的 JSON：字串值被硬換行（合法 JSON 的字串裡不會有真正的換行）
        let (joined, n) = join_newlines_in_strings(trimmed);
        if n > 0 {
            if let Some(obj) = parse_json_object(&joined) {
                flatten_json(&obj, false, &mut out);
                out.warnings.insert(
                    0,
                    format!("有 {n} 個值被斷行（疑似終端機自動換行），已自動接回，請確認長度"),
                );
                warn_whitespace_values(&mut out);
                return out;
            }
        }
    }

    // 從終端機或 TUI 複製時，過長的行會被硬換行，值（通常是 token）斷成好幾行。
    // open：值以引號開頭還沒收尾，後續行接回直到引號閉合
    // tail：頂到換行寬度的憑證／網址行，後面緊接的片段視為它的續行
    // 被硬換行的行一定頂到這段貼上內容的最大行寬
    let wrap_width = text
        .lines()
        .map(|l| l.trim_end().chars().count())
        .max()
        .unwrap_or(0);
    let mut open: Option<OpenValue> = None;
    let mut tail: Option<Tail> = None;
    let mut colon_empty: Option<String> = None;
    // 頂到行寬、但不符合自動接回條件的行：下一行若像被斷開的後半段就警告
    let mut suspect: Option<String> = None;

    for raw in text.lines() {
        let mut line = raw.trim();
        if line.is_empty() {
            // 硬換行不會產生空行，空行代表上一個值已經結束
            colon_empty = None;
            suspect = None;
            finish_tail(tail.take(), &mut out);
            if let Some(o) = open.take() {
                finish_unclosed(o, &mut out);
            }
            continue;
        }
        if let Some(k) = colon_empty.take() {
            // 引號開頭但其實是帶引號的鍵（"KEY": …）就是新的一項，不是被推下來的值
            let quoted_key = line.chars().next().filter(|c| *c == '"' || *c == '\'').is_some_and(|q| {
                closing_quote(line, q).is_some_and(|e| line[e + 1..].trim_start().starts_with(':'))
            });
            let value_like = (line.starts_with(['"', '\'']) && !quoted_key)
                || line.starts_with("http://")
                || line.starts_with("https://");
            if value_like {
                out.warnings.push(format!("『{k}』的值是空的，疑似被斷到下一行，請確認"));
            }
        }
        let prev_suspect = suspect.take();
        // 行首的 '{'（單行 JSON 物件開頭）先剝掉
        line = line.strip_prefix('{').unwrap_or(line).trim();
        let unstripped = line;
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
        // 被剝掉的行尾逗號：值若在逗號後被斷行，接回時要補回去
        let cut = &unstripped[line.len()..];
        let commas = if cut.chars().all(|c| c == ',' || c.is_whitespace()) {
            cut.trim()
        } else {
            ""
        };

        if let Some(mut o) = open.take() {
            let entry = split_entry(line);
            // 下一行明顯是新的一項（export 開頭、鍵有引號、值以引號開頭；鍵名大小寫不限）：
            // 上一個值確實少了一段，不能因為這行剛好以引號結尾就把它吞掉
            // shell 單引號字串裡什麼都可能出現（例如 JSON 的 "key":），只有 export／KEY= 才算新的一項
            let obvious_new = entry.as_ref().is_some_and(|(k, v)| {
                is_ident(k)
                    && if o.quote == '\'' {
                        line.starts_with("export ") || line.starts_with(&format!("{k}="))
                    } else {
                        line.starts_with("export ")
                            || line.starts_with(['"', '\''])
                            || (v.len() >= 2 && v.starts_with(['"', '\'']))
                    }
            });
            let next_env = entry.is_some_and(|(k, _)| is_env_key(&k));
            let joined = format!("{}{line}", o.raw);
            let closes = closing_quote(&joined, o.quote).is_some();
            // 硬換行的值不會跨這麼多行；超過就當成引號真的沒收尾（也避免大段貼上越接越慢）
            if obvious_new || (!closes && next_env) || o.frags.len() >= MAX_WRAP_LINES {
                finish_unclosed(o, &mut out);
            } else {
                o.raw = joined;
                o.frags.push(line.to_string());
                if closes {
                    finish_closed(o, &mut out);
                } else {
                    o.raw.push_str(commas);
                    open = Some(o);
                }
                continue;
            }
        }

        if let Some(t) = tail.as_mut().filter(|t| {
            is_tail_fragment(line, t.scheme_only && t.frags.is_empty())
                && t.frags.len() < MAX_WRAP_LINES
        }) {
            if let Some(v) = out.entries.get_mut(&t.key) {
                v.push_str(&t.pending);
                v.push_str(line);
                t.pending = commas.to_string();
                t.frags.push(line.to_string());
                continue;
            }
        }
        // 上一行頂到行寬卻沒接上續行：這行若不像正常的環境變數，多半是被斷開的後半段
        let wrapped_head = tail
            .as_ref()
            .filter(|t| t.frags.is_empty())
            .map(|t| t.key.clone())
            .or(prev_suspect);
        finish_tail(tail.take(), &mut out);

        // 值以引號開頭還沒收尾（例如剛好斷在 '{' 之後的 JSON 字串）不是結構行
        let opens_quote = split_entry(line)
            .is_some_and(|(_, v)| unclosed_quote(strip_trailing_comment(v)).is_some());
        // 純結構符號或註解行直接略過（多行區塊開頭可帶行尾註解："env": { // …）
        if line.is_empty()
            || line == "{"
            || line == "}"
            || line == "]"
            || line == "];"
            || ((line.ends_with('{') || line.ends_with('[')) && !opens_quote)
            || split_entry(line).is_some_and(|(_, v)| matches!(strip_trailing_comment(v), "{" | "["))
            || line.starts_with('#')
            || line.starts_with("//")
        {
            continue;
        }

        let Some((key, vraw)) = split_entry(line) else {
            out.warnings.push(format!("無法解析：{}", raw.trim()));
            continue;
        };

        if key.is_empty()
            || !key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            out.warnings.push(format!("無效的鍵名：{}", raw.trim()));
            continue;
        }
        // 被斷開的後半段不會有空白：export 開頭、或分隔符後接空白（key: value）的一定是新的一項
        let body = line.strip_prefix("export ").map_or(line, str::trim_start);
        let new_item = line.starts_with("export ")
            || body
                .find([':', '='])
                .is_some_and(|i| body[i + 1..].starts_with(char::is_whitespace));
        // 網址斷在 scheme 中間（http / s://host）：後半段會被讀成「s: //host」
        let url_tail = vraw.starts_with("//") && line.contains(&format!("{key}://"));
        if let Some(prev) = wrapped_head.as_ref().filter(|_| !new_item) {
            // 鍵不像環境變數，或是沒有底線的空值指派（TLCQ= 這種可能是 base64 尾段）
            let ambiguous_empty = vraw.is_empty() && line.ends_with('=') && !key.contains('_');
            if !is_env_key(&key) || ambiguous_empty || url_tail {
                out.warnings.push(format!(
                    "『{prev}』的值頂到行寬，下一行「{}」疑似是被斷開的後半段，請確認",
                    raw.trim()
                ));
            }
        } else if url_tail {
            out.warnings.push(format!("「{}」像是被斷開的網址後半段，請確認上一項的值", raw.trim()));
        }

        // 值是合法 JSON 物件：單行 "env": {...} 片段 → 展開其內容；
        // 其他鍵的物件值跳過。不是合法物件（如 FOO={a}）則當一般字串。
        if vraw.starts_with('{') {
            if let Some(obj) = parse_json_object(vraw) {
                if key == "env" {
                    flatten_json(&obj, true, &mut out);
                } else {
                    out.warnings.push(format!("略過非純量值：{key}"));
                }
                continue;
            }
            if key == "env" {
                out.warnings.push(format!(
                    "『env』的 JSON 物件不完整，疑似被斷行或少複製一段，請確認：{}",
                    raw.trim()
                ));
                continue;
            }
        }
        if vraw.starts_with('[') {
            out.warnings.push(format!("略過非純量值：{key}"));
            continue;
        }

        warn_if_odd_key(&key, &mut out.notices);
        // "KEY": 冒號後是空的：下一行若像個值，多半是值被換行到下一行（YAML 的 env: 區塊開頭不算）
        if vraw.is_empty() && line.ends_with(':') {
            colon_empty = Some(key.clone());
        }
        // 分隔符後先空白再接註解（KEY= # 說明）：值是空的
        let sep_ws = body
            .find([':', '='])
            .is_some_and(|i| body[i + 1..].starts_with(char::is_whitespace));
        let comment_only = sep_ws && (vraw.starts_with('#') || vraw.starts_with("//"));
        let stripped = if comment_only { "" } else { strip_trailing_comment(vraw) };
        // 值後面還有註解，表示值本身沒有頂到行尾，不可能被斷行
        let had_comment = stripped.len() != vraw.len();
        let vraw = stripped;
        if let Some(quote) = unclosed_quote(vraw) {
            open = Some(OpenValue {
                key,
                quote,
                raw: format!("{vraw}{commas}"),
                frags: Vec::new(),
            });
            continue;
        }
        let head_len = raw.trim_end().chars().count();
        let is_url = key.ends_with("_URL");
        // 值只剩 scheme（https:）的不論鍵名都是網址，後半段一定在下一行
        let scheme_only = is_scheme_only(vraw);
        if !had_comment
            && head_len >= WRAP_MIN_LINE
            && head_len >= wrap_width
            && (crate::is_sensitive_key(&key) || is_url || scheme_only)
            && (vraw.chars().count() >= 8 || scheme_only)
            && is_wrap_fragment(vraw)
        {
            tail = Some(Tail {
                key: key.clone(),
                pending: commas.to_string(),
                frags: Vec::new(),
                scheme_only,
            });
        } else if !had_comment
            && head_len >= WRAP_MIN_LINE
            && head_len >= wrap_width
            && (vraw.is_empty() || is_wrap_fragment(vraw))
        {
            suspect = Some(key.clone());
        }
        out.entries.insert(key, clean_value(vraw));
    }
    finish_tail(tail.take(), &mut out);
    if let Some(o) = open.take() {
        finish_unclosed(o, &mut out);
    }
    warn_whitespace_values(&mut out);
    out
}

/// 低於這個長度的行不會被終端機硬換行（最窄的實用終端寬度也遠大於此）
const WRAP_MIN_LINE: usize = 24;

/// 一個值最多接回幾行續行
const MAX_WRAP_LINES: usize = 16;

/// 以引號開頭、尚未收尾的值
struct OpenValue {
    key: String,
    quote: char,
    raw: String,
    /// 已接上的續行
    frags: Vec<String>,
}

/// 可能被硬換行切斷的未加引號值
struct Tail {
    key: String,
    /// 上一段被剝掉的行尾逗號，接下一段前補回
    pending: String,
    /// 已接上的續行
    frags: Vec<String>,
    /// 值只有網址 scheme（https:），下一行可以是 // 開頭的網址後半
    scheme_only: bool,
}

/// 把一行切成 (鍵, 原始值)：剝掉 export 前綴，以先出現的 ':' 或 '=' 當分隔
/// （值裡的 ':' '=' 不受影響）。沒有分隔符時回傳 None。
fn split_entry(line: &str) -> Option<(String, &str)> {
    let line = match line.strip_prefix("export ") {
        Some(rest) => rest.trim_start(),
        None => line,
    };
    let sep = match (line.find(':'), line.find('=')) {
        (Some(c), Some(e)) => c.min(e),
        (Some(c), None) => c,
        (None, Some(e)) => e,
        (None, None) => return None,
    };
    Some((clean_key(&line[..sep]), line[sep + 1..].trim()))
}

/// 識別字形式的鍵名（大小寫不限）：英文字母或底線開頭，其餘為英數與底線
fn is_ident(key: &str) -> bool {
    key.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// 典型的環境變數名稱：大寫英數與底線、不以數字開頭
fn is_env_key(key: &str) -> bool {
    !key.is_empty()
        && !key.starts_with(|c: char| c.is_ascii_digit())
        && key
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// 像 token／網址被切下來的一段：非空、無空白、不含引號括號等結構字元
fn is_wrap_fragment(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_graphic() && !"\"'`{}[]()<>|\\".contains(c))
}

/// tail 的續行：片段本身沒有分隔符（base64 結尾的 '=' 補位與 //host 開頭的網址後半除外），
/// 且不像一般文字（單字、句子、指令、檔名）。拿不準時寧可不接，退回「無法解析」警告
fn is_tail_fragment(line: &str, after_scheme: bool) -> bool {
    if line == "=" || line == "==" {
        return true;
    }
    // KEY= 這種空值指派不是 base64 補位（ZQ==、QUJD== 這類補位尾段照接）
    let body = line.trim_end_matches('=');
    if body.len() + 1 == line.len()
        && is_ident(body)
        && (body.contains('_') || (body.len() >= 4 && looks_like_word(body)))
    {
        return false;
    }
    is_wrap_fragment(line)
        && line.chars().any(|c| c.is_ascii_alphanumeric())
        && !line.starts_with(['#', '~'])
        && !line.ends_with(['.', '!', '?', ':', ';'])
        && !looks_like_word(line)
        && !looks_like_filename(line)
        && (!body.contains([':', '=']) || (after_scheme && line.starts_with("//")))
}

/// 純英文字母且全小寫、全大寫或首字大寫（claude、EOF、fi、Windows、Optional）
fn looks_like_word(s: &str) -> bool {
    let mut cs = s.chars();
    let Some(first) = cs.next() else {
        return false;
    };
    let rest: Vec<char> = cs.collect();
    s.chars().count() <= 10
        && s.chars().all(|c| c.is_ascii_alphabetic())
        && (s.chars().all(|c| c.is_ascii_lowercase())
            || (first.is_ascii_uppercase()
                && (rest.iter().all(|c| c.is_ascii_lowercase())
                    || rest.iter().all(|c| c.is_ascii_uppercase()))))
}

/// 常見的指令或設定檔名（claude.exe、install.sh）
fn looks_like_filename(s: &str) -> bool {
    const EXTS: &[&str] = &["exe", "sh", "bat", "cmd", "ps1", "json", "md", "txt", "zshrc", "bashrc"];
    s.rsplit_once('.')
        .is_some_and(|(stem, ext)| !stem.is_empty() && EXTS.iter().any(|e| e.eq_ignore_ascii_case(ext)))
}

/// 只有網址的 scheme（https:），值被斷在 // 之前
fn is_scheme_only(v: &str) -> bool {
    v.strip_suffix(':').is_some_and(|s| {
        s.starts_with(|c: char| c.is_ascii_alphabetic())
            && s.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
    })
}

/// s 以引號開頭時，回傳對應收尾引號的位置（雙引號跳過 \" 跳脫；shell 單引號內沒有跳脫）
fn closing_quote(s: &str, quote: char) -> Option<usize> {
    let mut escaped = false;
    for (i, c) in s.char_indices().skip(1) {
        if escaped {
            escaped = false;
        } else if c == '\\' && quote == '"' {
            escaped = true;
        } else if c == quote {
            return Some(i);
        }
    }
    None
}

/// 值以引號開頭卻沒有對應的收尾引號時，回傳該引號
fn unclosed_quote(vraw: &str) -> Option<char> {
    let quote = vraw.chars().next().filter(|c| *c == '"' || *c == '\'')?;
    closing_quote(vraw, quote).is_none().then_some(quote)
}

/// 行尾註解（shell／dotenv 的 # …、JSONC 的 // …）剝掉。
/// 引號值看收尾引號之後；未加引號的值以「空白後接 # 或 //」為註解開頭
/// （網址裡的 #fragment 與 https:// 前面沒有空白，不受影響）
fn strip_trailing_comment(vraw: &str) -> &str {
    let Some(quote) = vraw.chars().next().filter(|c| *c == '"' || *c == '\'') else {
        let cut = vraw.char_indices().find(|&(i, c)| {
            c.is_whitespace() && {
                let rest = vraw[i..].trim_start();
                rest.starts_with('#') || rest.starts_with("//")
            }
        });
        return match cut {
            Some((i, _)) => vraw[..i].trim_end().trim_end_matches(',').trim_end(),
            None => vraw,
        };
    };
    let Some(end) = closing_quote(vraw, quote) else {
        return vraw;
    };
    let rest = vraw[end + 1..].trim_start();
    let rest = rest.strip_prefix(',').unwrap_or(rest).trim_start();
    if rest.starts_with('#') || rest.starts_with("//") {
        &vraw[..end + 1]
    } else {
        vraw
    }
}

/// 接上的續行給使用者看（過長的截短），讓「接錯了」一眼就看得出來
fn describe_frags(frags: &[String]) -> String {
    frags
        .iter()
        .map(|f| {
            if f.chars().count() > 24 {
                format!("「{}…」", f.chars().take(24).collect::<String>())
            } else {
                format!("「{f}」")
            }
        })
        .collect()
}

/// 接回類警告排在最前面，避免被前面的「無法解析」擠出預覽畫面
fn warn_joined(out: &mut Parsed, key: &str, frags: &[String], len: usize) {
    out.warnings.insert(
        0,
        format!(
            "『{key}』疑似被終端機斷行，已把後面 {} 行{}接到值尾（共 {len} 字元），請確認",
            frags.len(),
            describe_frags(frags)
        ),
    );
}

fn finish_tail(tail: Option<Tail>, out: &mut Parsed) {
    let Some(t) = tail.filter(|t| !t.frags.is_empty()) else {
        return;
    };
    let len = out.entries.get(&t.key).map_or(0, |v| v.chars().count());
    warn_joined(out, &t.key, &t.frags, len);
}

fn finish_closed(o: OpenValue, out: &mut Parsed) {
    let v = clean_value(strip_trailing_comment(&o.raw));
    warn_joined(out, &o.key, &o.frags, v.chars().count());
    out.entries.insert(o.key, v);
}

/// 引號到最後都沒收尾：去掉開頭的引號後保留，並警告值可能不完整
fn finish_unclosed(o: OpenValue, out: &mut Parsed) {
    let v = o.raw[o.quote.len_utf8()..].to_string();
    out.warnings.insert(
        0,
        format!(
            "『{}』的值引號沒有收尾，可能被截斷或少複製一段（目前 {} 字元），請確認",
            o.key,
            v.chars().count()
        ),
    );
    out.entries.insert(o.key, v);
}

/// token、API key、網址不該含空白；有的話多半是把多項貼在同一行，或複製時混入了換行。
/// （檔案路徑、passphrase 這類合法含空白的憑證不檢查）
fn warn_whitespace_values(out: &mut Parsed) {
    for (k, v) in &out.entries {
        let u = k.to_ascii_uppercase();
        let checked = u.contains("TOKEN") || u.ends_with("API_KEY") || u.ends_with("_URL");
        if checked && v.contains(char::is_whitespace) {
            out.warnings.push(format!(
                "『{k}』的值含空白，可能把多項貼在同一行或值被截斷，請確認"
            ));
        }
    }
}

fn parse_json_object(s: &str) -> Option<serde_json::Map<String, Value>> {
    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(s) {
        return Some(obj);
    }
    // 移除尾逗號後重試（常見於從 settings.json 部分複製）
    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&strip_trailing_commas(s)) {
        return Some(obj);
    }
    // 帶註解的 JSONC（教學文件常見的行尾說明）
    let no_comments = strip_trailing_commas(&strip_json_comments(s));
    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&no_comments) {
        return Some(obj);
    }
    None
}

/// 移除字串字面值以外的 // … 與 # … 行尾註解
fn strip_json_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_str = false;
    let mut escape = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if escape {
                escape = false;
            } else if c == '\\' {
                escape = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        if c == '#' || (c == '/' && chars.peek() == Some(&'/')) {
            while chars.peek().is_some_and(|n| *n != '\n') {
                chars.next();
            }
            continue;
        }
        if c == '"' {
            in_str = true;
        }
        out.push(c);
    }
    out
}

/// 把字串字面值內的換行（連同續行開頭的空白）移除，回傳處理後的內容與接回的處數
fn join_newlines_in_strings(s: &str) -> (String, usize) {
    let mut out = String::with_capacity(s.len());
    let mut in_str = false;
    let mut escape = false;
    let mut joined = 0;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if !in_str {
            if c == '"' {
                in_str = true;
            }
            out.push(c);
            continue;
        }
        // 換行先處理：斷點可能剛好落在 \\ 之後，跳脫狀態要留給下一行的第一個字元
        if c == '\n' || c == '\r' {
            while chars.peek().is_some_and(|n| n.is_whitespace()) {
                chars.next();
            }
            joined += 1;
            continue;
        }
        if escape {
            escape = false;
        } else if c == '\\' {
            escape = true;
        } else if c == '"' {
            in_str = false;
        }
        out.push(c);
    }
    (out, joined)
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

fn flatten_json(obj: &serde_json::Map<String, Value>, in_env: bool, out: &mut Parsed) {
    // 貼的是整份 settings.json 的話只取 env 區塊
    let (src, from_env) = if in_env {
        (obj, true)
    } else if let Some(Value::Object(env)) = obj.get("env") {
        if obj.len() > 1 {
            out.notices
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
                    warn_if_odd_key(k, &mut out.notices);
                }
                out.entries.insert(k.clone(), s.clone());
            }
            Value::Number(n) => {
                if !from_env {
                    warn_if_odd_key(k, &mut out.notices);
                }
                out.entries.insert(k.clone(), n.to_string());
            }
            Value::Bool(b) => {
                if !from_env {
                    warn_if_odd_key(k, &mut out.notices);
                }
                out.entries.insert(k.clone(), b.to_string());
            }
            // env 裡的值本該是字串，被略過就是少了一項；一般設定物件的巢狀值則是預期中的略過
            _ if from_env => out.warnings.push(format!("略過非純量值：{k}")),
            _ => out.notices.push(format!("略過非純量值：{k}")),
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
        let p = parse("export ANTHROPIC_BASE_URL=\"http://10.0.0.5:8317\"\nexport ANTHROPIC_AUTH_TOKEN=\"tok\"");
        assert_eq!(p.entries["ANTHROPIC_BASE_URL"], "http://10.0.0.5:8317");
        assert_eq!(p.entries["ANTHROPIC_AUTH_TOKEN"], "tok");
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
        assert!(p.notices.iter().any(|w| w.contains("model")));
        assert!(p.notices.iter().any(|w| w.contains("alwaysThinkingEnabled")));
        assert!(p.warnings.is_empty());
    }

    #[test]
    fn array_values_skipped_with_warning() {
        let p = parse("\"allow\": [\n\"deny\": []");
        assert!(p.entries.is_empty());
    }

    // ── 終端機硬換行（值被切成多行）的回歸測試 ──

    const HEAD: &str = "sk-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn joined_warning(p: &Parsed) -> bool {
        p.warnings.iter().any(|w| w.contains("接到值尾"))
    }

    #[test]
    fn wrapped_unquoted_token_rejoined() {
        let p = parse(&format!(
            "ANTHROPIC_BASE_URL=http://127.0.0.1:8787\nANTHROPIC_AUTH_TOKEN={HEAD}\nbB9x_Q\nCLAUDE_CODE_X=1"
        ));
        assert_eq!(p.entries["ANTHROPIC_AUTH_TOKEN"], format!("{HEAD}bB9x_Q"));
        assert!(p.warnings[0].contains("「bB9x_Q」"), "{:?}", p.warnings);
        assert_eq!(p.entries["CLAUDE_CODE_X"], "1");
        assert!(joined_warning(&p));
        assert!(!p.warnings.iter().any(|w| w.contains("無法解析")));
    }

    #[test]
    fn wrapped_token_over_three_lines() {
        let p = parse(&format!("ANTHROPIC_AUTH_TOKEN={HEAD}\n{HEAD}\nc7D"));
        assert_eq!(p.entries["ANTHROPIC_AUTH_TOKEN"], format!("{HEAD}{HEAD}c7D"));
        assert!(p.warnings.iter().any(|w| w.contains("後面 2 行")));
    }

    #[test]
    fn wrapped_export_quoted_token_rejoined() {
        let p = parse(&format!(
            "export ANTHROPIC_AUTH_TOKEN=\"{HEAD}\nbbbbbb\"\nexport B=1"
        ));
        assert_eq!(p.entries["ANTHROPIC_AUTH_TOKEN"], format!("{HEAD}bbbbbb"));
        assert_eq!(p.entries["B"], "1");
        assert!(joined_warning(&p));
    }

    #[test]
    fn wrapped_json_token_rejoined() {
        let p = parse(&format!(
            "\"ANTHROPIC_AUTH_TOKEN\": \"{HEAD}\n  bbbbbb\",\n\"B\": \"1\""
        ));
        assert_eq!(p.entries["ANTHROPIC_AUTH_TOKEN"], format!("{HEAD}bbbbbb"));
        assert_eq!(p.entries["B"], "1");
    }

    #[test]
    fn quoted_tail_with_equals_rejoined() {
        // base64 尾巴的 '=' 不能被當成分隔符
        let p = parse(&format!("export K=\"{HEAD}\nxyz==\""));
        assert_eq!(p.entries["K"], format!("{HEAD}xyz=="));
    }

    #[test]
    fn unclosed_quote_stops_at_next_entry() {
        let p = parse("export A=\"abc\nexport B=1");
        assert_eq!(p.entries["A"], "abc");
        assert_eq!(p.entries["B"], "1");
        assert!(p.warnings.iter().any(|w| w.contains("引號沒有收尾")));
    }

    #[test]
    fn unclosed_quote_at_end_warns() {
        let p = parse(&format!("ANTHROPIC_AUTH_TOKEN=\"{HEAD}"));
        assert_eq!(p.entries["ANTHROPIC_AUTH_TOKEN"], HEAD);
        assert!(p.warnings.iter().any(|w| w.contains("引號沒有收尾")));
    }

    #[test]
    fn short_line_not_treated_as_wrapped() {
        let p = parse("X=1\nfoo");
        assert_eq!(p.entries["X"], "1");
        assert!(p.warnings.iter().any(|w| w.contains("無法解析")));
    }

    #[test]
    fn structural_fragment_not_joined() {
        let p = parse(&format!("ANTHROPIC_AUTH_TOKEN={HEAD}\n```"));
        assert_eq!(p.entries["ANTHROPIC_AUTH_TOKEN"], HEAD);
        assert!(p.warnings.iter().any(|w| w.contains("無法解析")));
    }

    #[test]
    fn blank_line_ends_wrapped_value() {
        let p = parse(&format!("ANTHROPIC_AUTH_TOKEN={HEAD}\n\nbbbbbb"));
        assert_eq!(p.entries["ANTHROPIC_AUTH_TOKEN"], HEAD);
    }

    #[test]
    fn closed_quoted_value_not_extended() {
        let p = parse(&format!("export ANTHROPIC_AUTH_TOKEN=\"{HEAD}\"\nbbbbbb"));
        assert_eq!(p.entries["ANTHROPIC_AUTH_TOKEN"], HEAD);
        assert!(p.warnings.iter().any(|w| w.contains("無法解析")));
    }

    #[test]
    fn escaped_quote_does_not_close() {
        let p = parse("\"A\": \"x\\\"\n y\"");
        assert_eq!(p.entries["A"], "x\"y");
    }

    #[test]
    fn whitespace_in_credential_warns() {
        let p = parse("export ANTHROPIC_AUTH_TOKEN=sk-a export ANTHROPIC_BASE_URL=http://x");
        assert!(p.warnings.iter().any(|w| w.contains("含空白")));
        let p = parse("{\"ANTHROPIC_BASE_URL\": \"http://a b\"}");
        assert!(p.warnings.iter().any(|w| w.contains("含空白")));
    }

    // ── 審查回報的誤接／誤判 ──

    #[test]
    fn trailing_comment_after_quoted_value() {
        let p = parse(
            "export ANTHROPIC_BASE_URL=\"https://relay.example.com\"  # 中轉站\n\
             export ANTHROPIC_AUTH_TOKEN=\"sk-test-aaaaaaaaaaaaaaaa\"\n\
             export ANTHROPIC_MODEL=\"claude-sonnet-4\"",
        );
        assert_eq!(p.entries["ANTHROPIC_BASE_URL"], "https://relay.example.com");
        assert_eq!(p.entries["ANTHROPIC_AUTH_TOKEN"], "sk-test-aaaaaaaaaaaaaaaa");
        assert_eq!(p.entries["ANTHROPIC_MODEL"], "claude-sonnet-4");
        assert!(p.warnings.is_empty(), "{:?}", p.warnings);
    }

    #[test]
    fn jsonc_line_comment() {
        let p = parse("\"ANTHROPIC_BASE_URL\": \"https://x.example\", // relay\n\"ANTHROPIC_AUTH_TOKEN\": \"sk-1\",");
        assert_eq!(p.entries["ANTHROPIC_BASE_URL"], "https://x.example");
        assert_eq!(p.entries["ANTHROPIC_AUTH_TOKEN"], "sk-1");
        assert!(p.warnings.is_empty(), "{:?}", p.warnings);
    }

    #[test]
    fn unclosed_quote_does_not_swallow_quoted_entry() {
        let p = parse("export A=\"abc\nexport B=\"1\"");
        assert_eq!(p.entries["A"], "abc");
        assert_eq!(p.entries["B"], "1");
        let p = parse("\"ANTHROPIC_AUTH_TOKEN\": \"sk-ant-api03-xxxxxxxx\n\"ANTHROPIC_BASE_URL\": \"https://x.example.com\",");
        assert_eq!(p.entries["ANTHROPIC_AUTH_TOKEN"], "sk-ant-api03-xxxxxxxx");
        assert_eq!(p.entries["ANTHROPIC_BASE_URL"], "https://x.example.com");
    }

    #[test]
    fn single_quote_backslash_is_literal() {
        let p = parse("export CLAUDE_CODE_GIT_BASH_PATH='C:\\Git\\bin\\'\nexport ANTHROPIC_MODEL='opus'");
        assert_eq!(p.entries["CLAUDE_CODE_GIT_BASH_PATH"], "C:\\Git\\bin\\");
        assert_eq!(p.entries["ANTHROPIC_MODEL"], "opus");
        assert!(p.warnings.is_empty(), "{:?}", p.warnings);
    }

    #[test]
    fn trailing_command_lines_not_joined() {
        for tail in ["claude", "EOF", "fi", "---", "export"] {
            let p = parse(&format!(
                "export ANTHROPIC_BASE_URL=https://api.example.com\nexport ANTHROPIC_AUTH_TOKEN={HEAD}\n{tail}"
            ));
            assert_eq!(p.entries["ANTHROPIC_AUTH_TOKEN"], HEAD, "tail {tail}");
            assert!(!joined_warning(&p), "tail {tail}");
        }
        let p = parse("export ANTHROPIC_BASE_URL=https://api.deepseek.com/anthropic\nexport CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1\nclaude");
        assert_eq!(p.entries["CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"], "1");
    }

    #[test]
    fn line_shorter_than_wrap_width_not_joined() {
        // word-wrap 斷出的 BASE_URL 行沒頂到最大行寬，後面的片段不是它的續行
        let p = parse(&format!(
            "export ANTHROPIC_BASE_URL=https://relay.example.com/api/v1\nmisc\nexport ANTHROPIC_AUTH_TOKEN={HEAD}"
        ));
        assert_eq!(p.entries["ANTHROPIC_BASE_URL"], "https://relay.example.com/api/v1");
    }

    #[test]
    fn base64_padding_tail_rejoined() {
        let p = parse(&format!("ANTHROPIC_BASE_URL=https://relay.example.com\nANTHROPIC_AUTH_TOKEN={HEAD}\nZQ=="));
        assert_eq!(p.entries["ANTHROPIC_AUTH_TOKEN"], format!("{HEAD}ZQ=="));
        assert!(!p.entries.contains_key("ZQ"));
        assert!(joined_warning(&p));
    }

    #[test]
    fn url_split_after_scheme_rejoined() {
        let p = parse("ANTHROPIC_BASE_URL=https://relay.example.com/a\n//b.example.com/c\nX=1");
        assert_eq!(p.entries["ANTHROPIC_BASE_URL"], "https://relay.example.com/a//b.example.com/c");
    }

    #[test]
    fn comma_at_wrap_point_kept() {
        let p = parse("\"ANTHROPIC_CUSTOM_HEADERS\": \"a,b,c,\nd,e\",\n\"B\": \"1\"");
        assert_eq!(p.entries["ANTHROPIC_CUSTOM_HEADERS"], "a,b,c,d,e");
        let p = parse(&format!("ANTHROPIC_AUTH_TOKEN={HEAD},\nx9Z"));
        assert_eq!(p.entries["ANTHROPIC_AUTH_TOKEN"], format!("{HEAD},x9Z"));
    }

    #[test]
    fn paths_and_passphrases_may_contain_spaces() {
        let p = parse(
            "export CLAUDE_CODE_CLIENT_KEY=\"/Users/a/Application Support/client.key\"\n\
             export CLAUDE_CODE_CLIENT_KEY_PASSPHRASE=\"correct horse battery staple\"",
        );
        assert!(p.warnings.is_empty(), "{:?}", p.warnings);
    }

    #[test]
    fn informational_messages_are_notices() {
        let p = parse("{\"env\": {\"ANTHROPIC_BASE_URL\": \"http://x\"}, \"model\": \"opus\"}");
        assert!(p.warnings.is_empty());
        assert!(p.notices.iter().any(|n| n.contains("只擷取 env")));
        let p = parse("http_proxy=http://127.0.0.1:7890");
        assert!(p.warnings.is_empty());
        assert!(!p.notices.is_empty());
    }


    // ── 第二輪審查回報 ──

    #[test]
    fn word_like_trailing_lines_not_joined() {
        for tail in ["Windows", "Optional", "Done.", "ok", "ccr", "EOT", "ENDSSH", "~/.zshrc", "claude.exe"] {
            let p = parse(&format!(
                "macOS / Linux\nexport ANTHROPIC_BASE_URL=https://api.relay.example\nexport ANTHROPIC_AUTH_TOKEN={HEAD}\n{tail}"
            ));
            assert_eq!(p.entries["ANTHROPIC_AUTH_TOKEN"], HEAD, "tail {tail}");
            assert!(!joined_warning(&p), "tail {tail}");
        }
    }

    #[test]
    fn url_split_right_after_scheme() {
        let p = parse("        export ANTHROPIC_BASE_URL=https:\n//relay.example.com/api/anthropic\n        export API_TIMEOUT_MS=600000");
        assert_eq!(p.entries["ANTHROPIC_BASE_URL"], "https://relay.example.com/api/anthropic");
        assert!(joined_warning(&p));
    }

    #[test]
    fn bare_padding_tail_rejoined() {
        let p = parse("ANTHROPIC_BASE_URL=http://127.0.0.1:8787\nANTHROPIC_AUTH_TOKEN=dGhpcyBpcyBhIHRlc3QgdG9rZW4gZm9yIGJhc2U2NCBwYWRkaW5nIGNoZWNr\n==\nAPI_TIMEOUT_MS=600000");
        assert_eq!(
            p.entries["ANTHROPIC_AUTH_TOKEN"],
            "dGhpcyBpcyBhIHRlc3QgdG9rZW4gZm9yIGJhc2U2NCBwYWRkaW5nIGNoZWNr=="
        );
        assert_eq!(p.entries["API_TIMEOUT_MS"], "600000");
    }

    #[test]
    fn lowercase_key_entry_not_swallowed_by_open_quote() {
        let p = parse("export ANTHROPIC_AUTH_TOKEN=\"sk-ant-trunc\nexport https_proxy=\"http://127.0.0.1:7890\"");
        assert_eq!(p.entries["ANTHROPIC_AUTH_TOKEN"], "sk-ant-trunc");
        assert_eq!(p.entries["https_proxy"], "http://127.0.0.1:7890");
        let p = parse("\"ANTHROPIC_AUTH_TOKEN\": \"sk-ant-trunc\n\"model\": \"opus\",");
        assert_eq!(p.entries["ANTHROPIC_AUTH_TOKEN"], "sk-ant-trunc");
        assert_eq!(p.entries["model"], "opus");
    }

    #[test]
    fn hard_wrapped_single_line_json_object() {
        let p = parse(&format!(
            "{{\"ANTHROPIC_AUTH_TOKEN\": \"{HEAD}\nbB9x\", \"ANTHROPIC_BASE_URL\": \"https://relay.example.com\"}}"
        ));
        assert_eq!(p.entries["ANTHROPIC_AUTH_TOKEN"], format!("{HEAD}bB9x"));
        assert_eq!(p.entries["ANTHROPIC_BASE_URL"], "https://relay.example.com");
        assert!(p.warnings.iter().any(|w| w.contains("已自動接回")));
    }

    #[test]
    fn hard_wrapped_pretty_settings_takes_env_only() {
        let p = parse(&format!(
            "{{\n  \"model\": \"opus\",\n  \"env\": {{\n    \"ANTHROPIC_AUTH_TOKEN\": \"{HEAD}\n  bB9x\"\n  }},\n  \"statusLine\": {{ \"type\": \"command\" }}\n}}"
        ));
        assert_eq!(p.entries.len(), 1);
        assert_eq!(p.entries["ANTHROPIC_AUTH_TOKEN"], format!("{HEAD}bB9x"));
    }

    #[test]
    fn jsonc_full_settings_takes_env_only() {
        let p = parse("{\n  \"env\": {\n    \"ANTHROPIC_AUTH_TOKEN\": \"sk-1\", // 你的 API Key\n    \"ANTHROPIC_BASE_URL\": \"https://relay.example.com\", // 中轉地址\n    \"API_TIMEOUT_MS\": 600000 # 十分鐘\n  },\n  \"model\": \"opus\"\n}");
        assert_eq!(p.entries.len(), 3, "{:?}", p.entries);
        assert_eq!(p.entries["ANTHROPIC_BASE_URL"], "https://relay.example.com");
        assert_eq!(p.entries["API_TIMEOUT_MS"], "600000");
        assert!(p.warnings.is_empty(), "{:?}", p.warnings);
    }

    #[test]
    fn unquoted_trailing_comment_stripped() {
        let p = parse("export ANTHROPIC_MODEL=claude-opus-4-1  # 主模型\n\"API_TIMEOUT_MS\": 600000, // 10 分鐘\nANTHROPIC_BASE_URL=https://x.example/#frag");
        assert_eq!(p.entries["ANTHROPIC_MODEL"], "claude-opus-4-1");
        assert_eq!(p.entries["API_TIMEOUT_MS"], "600000");
        assert_eq!(p.entries["ANTHROPIC_BASE_URL"], "https://x.example/#frag");
    }

    #[test]
    fn long_unclosed_quote_is_bounded() {
        let mut text = String::from("export ANTHROPIC_AUTH_TOKEN=\"sk-abc\n");
        for i in 0..5000 {
            text.push_str(&format!("lorem ipsum line {i}\n"));
        }
        let p = parse(&text);
        assert_eq!(p.entries["ANTHROPIC_AUTH_TOKEN"].matches("lorem").count(), MAX_WRAP_LINES);
        assert!(p.warnings.iter().any(|w| w.contains("引號沒有收尾")));
    }

    #[test]
    fn skipped_object_value_in_line_mode_warns() {
        let p = parse("CLAUDE_CODE_EXTRA_BODY={\"service_tier\":\"priority\"}");
        assert!(p.warnings.iter().any(|w| w.contains("略過非純量值")));
    }

    // ── 第三輪審查回報 ──

    #[test]
    fn empty_assignment_after_token_not_joined() {
        let p = parse(&format!(
            "ANTHROPIC_BASE_URL=https://relay.example.com\nANTHROPIC_AUTH_TOKEN={HEAD}\nANTHROPIC_API_KEY=\nMODEL=\nAPI_TIMEOUT_MS=600000"
        ));
        assert_eq!(p.entries["ANTHROPIC_AUTH_TOKEN"], HEAD);
        assert_eq!(p.entries["ANTHROPIC_API_KEY"], "");
        assert_eq!(p.entries["MODEL"], "");
        assert!(p.warnings.is_empty(), "{:?}", p.warnings);
    }

    #[test]
    fn url_wrapped_at_port_warns() {
        let p = parse("export ANTHROPIC_BASE_URL=http://localho\nst:8787\nexport ANTHROPIC_AUTH_TOKEN=sk-xxxxxxxx");
        assert!(p.warnings.iter().any(|w| w.contains("被斷開的後半段")), "{:?}", p.warnings);
        let p = parse("export ANTHROPIC_BASE_URL=http://127.0.0.\n1:8787");
        assert!(!p.warnings.is_empty());
    }

    #[test]
    fn value_with_trailing_comment_is_not_a_wrap_head() {
        let p = parse("export ANTHROPIC_BASE_URL=https://relay.example.com\nexport ANTHROPIC_AUTH_TOKEN=sk-relay-4f9a2c7e1b8d  # get it at https://relay.example.com/console/\napi-keys");
        assert_eq!(p.entries["ANTHROPIC_AUTH_TOKEN"], "sk-relay-4f9a2c7e1b8d");
    }

    #[test]
    fn commented_out_line_not_joined_after_full_url() {
        let p = parse("export ANTHROPIC_BASE_URL=https://relay-a.example.com/api/anthropic\n//ANTHROPIC_BASE_URL=https://relay-b.example.com\nexport ANTHROPIC_AUTH_TOKEN=sk-relay-0123456789");
        assert_eq!(p.entries["ANTHROPIC_BASE_URL"], "https://relay-a.example.com/api/anthropic");
    }

    #[test]
    fn single_line_env_fragment_non_scalar_warns() {
        let p = parse("\"env\": {\"ANTHROPIC_AUTH_TOKEN\": \"sk-x\", \"CLAUDE_CODE_EXTRA_BODY\": {\"service_tier\": \"priority\"}},");
        assert!(p.warnings.iter().any(|w| w.contains("略過非純量值")));
    }

    #[test]
    fn json_wrapped_right_after_backslash() {
        let p = parse(&format!(
            "{{\n  \"env\": {{ \"ANTHROPIC_AUTH_TOKEN\": \"{HEAD}\nbB9x\" }},\n  \"statusLine\": {{ \"command\": \"C:\\\n\\Users\\\\me\\\\statusline.ps1\" }}\n}}"
        ));
        assert_eq!(p.entries.len(), 1, "{:?}", p.entries);
        assert_eq!(p.entries["ANTHROPIC_AUTH_TOKEN"], format!("{HEAD}bB9x"));
    }

    // ── 第四輪審查回報 ──

    #[test]
    fn json_value_pushed_to_next_line_warns() {
        let p = parse("\"env\": {\n    \"ANTHROPIC_BASE_URL\":\n\"https://relay.example.com/api/anthropic\",\n    \"ANTHROPIC_AUTH_TOKEN\": \"sk-0123456789abcdef\"\n}");
        assert!(p.warnings.iter().any(|w| w.contains("值是空的")), "{:?}", p.warnings);
        let p = parse("ANTHROPIC_BASE_URL:\nhttps://relay.example.com/api/anthropic");
        assert!(p.warnings.iter().any(|w| w.contains("值是空的")), "{:?}", p.warnings);
        // YAML 的區塊開頭不是被斷行的值
        let p = parse("env:\n  ANTHROPIC_BASE_URL: https://relay.example.com\nenvironment:\n  - X=1");
        assert!(!p.warnings.iter().any(|w| w.contains("值是空的")), "{:?}", p.warnings);
    }

    #[test]
    fn upper_case_base64_tail_with_padding_rejoined() {
        let p = parse("export ANTHROPIC_BASE_URL=https://relay.example.com\nexport ANTHROPIC_AUTH_TOKEN=c2stMDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWYwMTIzNDU2Nzg5\nQUJD==\nexport API_TIMEOUT_MS=600000");
        assert_eq!(
            p.entries["ANTHROPIC_AUTH_TOKEN"],
            "c2stMDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWYwMTIzNDU2Nzg5QUJD=="
        );
        assert!(joined_warning(&p));
    }

    #[test]
    fn ambiguous_single_padding_tail_warns() {
        let p = parse("export ANTHROPIC_BASE_URL=https://relay.example.com\nexport ANTHROPIC_AUTH_TOKEN=c2stMDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWYwMTIzNDU2Nzg5\nTLCQ=");
        assert!(!p.warnings.is_empty());
    }

    // ── 第五輪審查回報 ──

    #[test]
    fn short_or_non_credential_wrapped_values_warn() {
        for text in [
            "export ANTHROPIC_VERTEX_BASE_URL=htt\nps://vertex.example.com/v1\nexport CLAUDE_CODE_USE_VERTEX=1",
            "export HTTPS_PROXY=http://alice:s3cret@proxy.corp.inte\nrnal:3128\nexport ANTHROPIC_BASE_URL=https://relay.example.com",
            "   export ANTHROPIC_BASE_URL=http://\nlocalhost:8787/v1\n   export API_TIMEOUT_MS=600000",
            "          export ANTHROPIC_BASE_URL=\nhttps://relay.example.com/api\n          export DISABLE_TELEMETRY=1",
        ] {
            let p = parse(text);
            assert!(!p.warnings.is_empty(), "{text:?} → {:?}", p.entries);
        }
    }

    #[test]
    fn url_split_inside_scheme_warns() {
        let p = parse("export API_TIMEOUT_MS=600000\nexport ANTHROPIC_BASE_URL=http\ns://relay.example.com");
        assert!(!p.warnings.is_empty(), "{:?}", p.entries);
    }

    #[test]
    fn wrapped_single_line_env_fragment_warns() {
        let p = parse("\"env\": {\"ANTHROPIC_BASE_URL\": \"https://relay.fake.example.com\", \"ANTHROPIC_AUTH_TO\nKEN\": \"sk-FAKE-r5Xq9\"},");
        assert!(p.warnings.iter().any(|w| w.contains("JSON 物件不完整")), "{:?}", p.warnings);
        assert!(!p.entries.contains_key("env"));
    }

    #[test]
    fn yaml_block_with_proxy_or_quoted_key_has_no_warning() {
        for text in [
            "env:\n  https_proxy: http://127.0.0.1:7890\n  ANTHROPIC_BASE_URL: https://relay.example.com",
            "env:\n  \"ANTHROPIC_BASE_URL\": \"https://relay.example.com\"",
            "ENV:\n  \"ANTHROPIC_BASE_URL\": \"https://relay.example.com/api/anthropic\"",
        ] {
            let p = parse(text);
            assert!(p.warnings.is_empty(), "{text:?} → {:?}", p.warnings);
        }
    }

    #[test]
    fn clean_lowercase_entry_after_longest_line_has_no_warning() {
        let p = parse("export ANTHROPIC_BASE_URL=https://relay.example.com\nexport ANTHROPIC_AUTH_TOKEN=sk-0123456789abcdef0123456789abcdef0123\nexport https_proxy=http://127.0.0.1:7890");
        assert!(p.warnings.is_empty(), "{:?}", p.warnings);
        let p = parse("  env:\n    ANTHROPIC_AUTH_TOKEN: sk-0123456789abcdefABCDEF0123456789abcdefABCDEF01\n    http_proxy: http://127.0.0.1:7890");
        assert!(p.warnings.is_empty(), "{:?}", p.warnings);
    }

    // ── 第六輪審查回報 ──

    #[test]
    fn quoted_value_wrapped_after_brace_rejoined_or_warned() {
        let p = parse("export ANTHROPIC_BASE_URL=https://relay.example.com\nexport CLAUDE_CODE_EXTRA_BODY='{\"service_tier\":\"priority\",\"metadata\":{\n\"user_id\":\"u-123\"}}'");
        assert!(!p.warnings.is_empty(), "{:?}", p.entries);
        assert!(!p.entries.contains_key("user_id"));
        let p = parse("\"CLAUDE_CODE_EXTRA_BODY\": \"{\\\"a\\\":{\n\\\"b\\\":1}}\",");
        assert_eq!(p.entries["CLAUDE_CODE_EXTRA_BODY"], "{\"a\":{\"b\":1}}");
    }

    #[test]
    fn empty_value_with_comment_is_empty() {
        let p = parse("export ANTHROPIC_API_KEY= #清空避免衝突\nexport ANTHROPIC_MODEL=   # 可選\nexport X=a  # c");
        assert_eq!(p.entries["ANTHROPIC_API_KEY"], "");
        assert_eq!(p.entries["ANTHROPIC_MODEL"], "");
        assert_eq!(p.entries["X"], "a");
        assert!(p.warnings.is_empty(), "{:?}", p.warnings);
    }

    #[test]
    fn scheme_only_value_rejoined_for_any_key() {
        let p = parse("export CLAUDE_CODE_ENABLE_TELEMETRY=1\nexport OTEL_EXPORTER_OTLP_PROTOCOL=grpc\nexport OTEL_EXPORTER_OTLP_ENDPOINT=http:\n//collector.example.com:4317");
        assert_eq!(p.entries["OTEL_EXPORTER_OTLP_ENDPOINT"], "http://collector.example.com:4317");
        assert!(joined_warning(&p));
    }

    #[test]
    fn block_opener_with_comment_is_quiet() {
        for text in [
            "\"env\": { // 環境變數\n    \"ANTHROPIC_AUTH_TOKEN\": \"sk-FAKE-1\",\n    \"ANTHROPIC_BASE_URL\": \"https://relay.example.com\"\n},",
            "\"env\": { # 在這裡填\n    \"ANTHROPIC_AUTH_TOKEN\": \"sk-FAKE-1\"\n},\n\"permissions\": { // perms\n}",
        ] {
            let p = parse(text);
            assert!(p.warnings.is_empty(), "{text:?} → {:?}", p.warnings);
            assert!(!p.entries.contains_key("env") && !p.entries.contains_key("permissions"));
        }
    }

    #[test]
    fn clean_paste_has_no_warnings() {
        let p = parse(&format!(
            "ANTHROPIC_BASE_URL=https://api.example.com\nANTHROPIC_AUTH_TOKEN={HEAD}\nCLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1"
        ));
        assert_eq!(p.entries.len(), 3);
        assert!(p.warnings.is_empty(), "{:?}", p.warnings);
    }
}
