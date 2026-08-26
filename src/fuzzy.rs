use crate::config::Config;
use anyhow::{bail, Result};
use std::io::{self, IsTerminal, Write};

/// 名稱匹配強度（數字越小越強）
pub fn tier(name: &str, query: &str) -> Option<u8> {
    if name == query {
        return Some(0);
    }
    let n = name.to_ascii_lowercase();
    let q = query.to_ascii_lowercase();
    if n == q {
        return Some(1);
    }
    if n.starts_with(&q) {
        return Some(2);
    }
    if n.contains(&q) {
        return Some(3);
    }
    if is_subsequence(&q, &n) {
        return Some(4);
    }
    None
}

/// q 的字元是否依序出現在 n 中（如 "wk" 匹配 "work"）
fn is_subsequence(q: &str, n: &str) -> bool {
    let mut it = n.chars();
    q.chars().all(|c| it.any(|x| x == c))
}

/// 以模糊搜尋把使用者輸入解析成唯一的 profile 名稱。
/// 唯一最佳匹配直接採用（非精確時印出提示）；多個同強度時互動選擇，非互動則列出後失敗。
pub fn resolve(cfg: &Config, query: &str) -> Result<String> {
    resolve_inner(cfg, query, false)
}

/// 破壞性指令（cs d / cs u）用：非互動環境只接受精確名稱，
/// 避免腳本裡打錯字經模糊匹配後無確認地刪除/覆寫別的 profile
pub fn resolve_exact_if_scripted(cfg: &Config, query: &str) -> Result<String> {
    resolve_inner(cfg, query, true)
}

fn resolve_inner(cfg: &Config, query: &str, destructive: bool) -> Result<String> {
    if cfg.profiles.contains_key(query) {
        return Ok(query.to_string());
    }
    if destructive && !io::stdin().is_terminal() {
        bail!("找不到 profile '{query}'（非互動環境下此指令只接受精確名稱；cs ls 可列出全部）");
    }
    let mut best: u8 = u8::MAX;
    let mut hits: Vec<&str> = Vec::new();
    for name in cfg.profiles.keys() {
        if let Some(t) = tier(name, query) {
            if t < best {
                best = t;
                hits = vec![name];
            } else if t == best {
                hits.push(name);
            }
        }
    }
    match hits.len() {
        0 => bail!("找不到 profile '{query}'（cs ls 可列出全部；cs n {query} 可建立）"),
        1 => {
            let name = hits[0].to_string();
            eprintln!("→ 模糊匹配到 '{name}'");
            Ok(name)
        }
        _ => {
            if !io::stdin().is_terminal() {
                bail!(
                    "'{query}' 匹配到多個 profile：{}，請輸入更明確的名稱",
                    hits.join("、")
                );
            }
            println!("'{query}' 匹配到多個 profile：");
            for (i, name) in hits.iter().enumerate() {
                println!("  [{}] {name}", i + 1);
            }
            print!("選擇編號（Enter 取消）> ");
            io::stdout().flush()?;
            let mut line = String::new();
            io::stdin().read_line(&mut line)?;
            match line.trim().parse::<usize>() {
                Ok(i) if (1..=hits.len()).contains(&i) => Ok(hits[i - 1].to_string()),
                _ => bail!("已取消"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiers() {
        assert_eq!(tier("work", "work"), Some(0));
        assert_eq!(tier("Work", "work"), Some(1));
        assert_eq!(tier("work-proxy", "work"), Some(2));
        assert_eq!(tier("my-work", "work"), Some(3));
        assert_eq!(tier("wolf-rack", "wk"), Some(4));
        assert_eq!(tier("home", "xyz"), None);
    }

    #[test]
    fn subsequence() {
        assert!(is_subsequence("ofc", "official"));
        assert!(!is_subsequence("cfo", "official"));
    }
}
