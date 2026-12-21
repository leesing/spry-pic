//! 界面多语言：简体中文原文即词典 key，英译放在 `i18n_en.tsv`，繁中放在 `i18n_zh_hant.tsv`。
//!
//! 为什么用中文原文当 key：
//! - 改造量小，界面代码里 `t("开始压缩")` 一眼能看出对应哪句；
//! - 不存在的词条会原样回退中文，漏翻只是某一处还显示中文，不会空白或崩溃；
//! - 词条格式是 `中文<TAB>English`，一行一条，`;` 开头是注释，方便直接改。
//!
//! 约定：
//! - 带占位符的文案用 `{}`（顺序填充，见 [`tf`]），中英文的 `{}` 个数必须一致；
//! - 中文 key 里不要出现换行/制表符（真要换行就拆成两句，或在代码里 `\n` 拼接）；
//! - 源码里所有面向用户的中文字面量都应经 `t()` / `tf()`，测试 `i18n::tests::no_bare_cjk_literals`
//!   会扫描源码兜底。

use std::collections::HashMap;
use std::fmt::Display;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;

/// 实际生效的界面语言
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Lang {
    #[default]
    Zh,
    En,
    ZhTw,
}

impl Lang {
    pub fn key(self) -> &'static str {
        match self {
            Self::Zh => "zh",
            Self::En => "en",
            Self::ZhTw => "zh-tw",
        }
    }

    pub fn of_key(v: &str) -> Option<Self> {
        match v.trim().to_ascii_lowercase().as_str() {
            "zh" | "zh-cn" | "zh_cn" => Some(Self::Zh),
            "en" | "en-us" | "en_us" => Some(Self::En),
            "zh-tw" | "zh_tw" | "zh-hant" | "zh_hant" | "zh-hk" | "zh_hk" => Some(Self::ZhTw),
            _ => None,
        }
    }

    /// 语言自己的名字（下拉里永远用本族语写法，切错了也认得回来）
    pub fn native_name(self) -> &'static str {
        match self {
            Self::Zh => "简体中文",
            Self::En => "English",
            Self::ZhTw => "繁體中文",
        }
    }

    fn code(self) -> u8 {
        match self {
            Self::Zh => 0,
            Self::En => 1,
            Self::ZhTw => 2,
        }
    }

    fn from_code(c: u8) -> Self {
        match c {
            1 => Self::En,
            2 => Self::ZhTw,
            _ => Self::Zh,
        }
    }
}

/// 设置里存的界面语言偏好：跟随系统 / 简体中文 / 繁體中文 / English
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum LangChoice {
    #[default]
    System,
    Zh,
    En,
    ZhTw,
}

impl LangChoice {
    pub fn key(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Zh => "zh",
            Self::En => "en",
            Self::ZhTw => "zh-tw",
        }
    }

    pub fn of_key(v: &str) -> Self {
        match v.trim().to_ascii_lowercase().as_str() {
            "zh" | "zh-cn" | "zh_cn" => Self::Zh,
            "en" | "en-us" | "en_us" => Self::En,
            "zh-tw" | "zh_tw" | "zh-hant" | "zh_hant" | "zh-hk" | "zh_hk" => Self::ZhTw,
            _ => Self::System,
        }
    }

    /// 偏好落到实际语言：跟随系统时看系统 locale
    pub fn resolve(self, system: Lang) -> Lang {
        match self {
            Self::System => system,
            Self::Zh => Lang::Zh,
            Self::En => Lang::En,
            Self::ZhTw => Lang::ZhTw,
        }
    }

    /// 设置页胶囊里的显示名（跟着当前语言走）
    pub fn label(self) -> &'static str {
        match self {
            Self::System => t("跟随系统"),
            Self::Zh => "简体中文",
            Self::En => "English",
            Self::ZhTw => "繁體中文",
        }
    }

    pub const ALL: [LangChoice; 4] = [
        LangChoice::System,
        LangChoice::Zh,
        LangChoice::ZhTw,
        LangChoice::En,
    ];
}

/// 当前语言：只在启动、设置页切换时写
static CURRENT: AtomicU8 = AtomicU8::new(0);

pub fn set_lang(l: Lang) {
    CURRENT.store(l.code(), Ordering::Relaxed);
}

#[inline]
pub fn lang() -> Lang {
    Lang::from_code(CURRENT.load(Ordering::Relaxed))
}

/// 英文词典：`中文<TAB>English`，首次用到时解析一次
fn en_table() -> &'static HashMap<&'static str, &'static str> {
    static TABLE: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    TABLE.get_or_init(|| parse_table(include_str!("i18n_en.tsv")))
}

/// 繁中词典：`简体 key<TAB>繁體`，首次用到时解析一次
fn hant_table() -> &'static HashMap<&'static str, &'static str> {
    static TABLE: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    TABLE.get_or_init(|| parse_table(include_str!("i18n_zh_hant.tsv")))
}

fn parse_table(src: &'static str) -> HashMap<&'static str, &'static str> {
    let mut map = HashMap::new();
    for line in src.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        let Some((zh, en)) = line.split_once('\t') else {
            continue;
        };
        if !zh.is_empty() && !en.is_empty() {
            map.insert(zh, en);
        }
    }
    map
}

/// 指定语言下查词：`zh` 是源码里的中文原文。没译文时回退中文。
pub fn tr(lang: Lang, zh: &'static str) -> &'static str {
    match lang {
        Lang::Zh => zh,
        Lang::En => en_table().get(zh).copied().unwrap_or(zh),
        Lang::ZhTw => hant_table().get(zh).copied().unwrap_or(zh),
    }
}

/// 翻译一句静态文案（按当前界面语言）
#[inline]
pub fn t(zh: &'static str) -> &'static str {
    tr(lang(), zh)
}

/// 按顺序把 `args` 填进模板里的 `{}` 占位符（多出来的占位符原样保留）
pub fn fill(tpl: &str, args: &[&dyn Display]) -> String {
    let mut out = String::with_capacity(tpl.len() + 24);
    let mut rest = tpl;
    for a in args {
        if let Some((head, tail)) = rest.split_once("{}") {
            out.push_str(head);
            let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{a}"));
            rest = tail;
        } else {
            break;
        }
    }
    out.push_str(rest);
    out
}

/// 带 `{}` 占位符的文案：先翻译模板，再按顺序填空
#[inline]
pub fn tf(zh: &'static str, args: &[&dyn Display]) -> String {
    fill(t(zh), args)
}

/// 标题栏品牌后缀：中文界面显示「轻捷 / 輕捷」（与 SpryPic 之间留空格，不加间隔点），英文界面只留 SpryPic
pub fn brand_suffix() -> &'static str {
    match lang() {
        Lang::Zh => "轻捷",
        Lang::ZhTw => "輕捷",
        Lang::En => "",
    }
}

/// 主按钮宽度：英文标签更长，单独给宽一点，免得文字和图标挤在一起
pub fn primary_btn_width() -> f32 {
    match lang() {
        Lang::En => 196.0,
        _ => 148.0,
    }
}

/// 提示浮层判断「是不是错误」：错误留 6 秒并标红，普通提示 3 秒。
/// 中英文关键词都查（与当前语言无关），翻译错误提示时记得带上 failed / cannot / could not 这类词。
pub fn looks_like_error(msg: &str) -> bool {
    const KEYS: &[&str] = &[
        "失败",
        "错误",
        "没能",
        "不可写",
        "不能为空",
        "不存在",
        "没有识别到",
        "failed",
        "error",
        "could not",
        "cannot",
        "can't",
        "missing",
        "not writable",
        "denied",
        "unwritable",
        "no supported",
        "exceeds",
    ];
    let lower = msg.to_ascii_lowercase();
    KEYS.iter().any(|k| lower.contains(k))
}

/// 系统界面语言：Windows 取 `GetUserDefaultUILanguage`：中文按子语言分简繁（台/港/澳 → 繁中），
/// 其余非中文一律英文。
#[cfg(target_os = "windows")]
pub fn system_lang() -> Lang {
    // LANGID 低 10 位是主语言 ID（0x04 = LANG_CHINESE），高 6 位是子语言
    let id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
    if id & 0x03ff != 0x04 {
        return Lang::En;
    }
    match (id >> 10) & 0x3f {
        // SUBLANG_CHINESE_TRADITIONAL / HONGKONG / MACAU
        0x01 | 0x03 | 0x05 => Lang::ZhTw,
        _ => Lang::Zh,
    }
}

#[cfg(not(target_os = "windows"))]
pub fn system_lang() -> Lang {
    match std::env::var("LANG") {
        Ok(v) => {
            let l = v.to_ascii_lowercase();
            if l.starts_with("zh") {
                if l.contains("tw") || l.contains("hk") || l.contains("mo") || l.contains("hant") {
                    Lang::ZhTw
                } else {
                    Lang::Zh
                }
            } else {
                Lang::En
            }
        }
        Err(_) => Lang::En,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_has_no_duplicates_or_placeholder_mismatch() {
        let mut seen: HashMap<&str, &str> = HashMap::new();
        for line in include_str!("i18n_en.tsv").lines() {
            let line = line.trim_end_matches('\r');
            if line.is_empty() || line.starts_with(';') {
                continue;
            }
            let (zh, en) = line.split_once('\t').unwrap_or_else(|| panic!("缺制表符：{line}"));
            assert!(!zh.trim().is_empty() && !en.trim().is_empty(), "空词条：{line}");
            assert!(seen.insert(zh, en).is_none(), "重复词条：{zh}");
            let zc = zh.matches("{}").count();
            let ec = en.matches("{}").count();
            assert_eq!(zc, ec, "占位符数量不一致：{zh} => {en}");
        }
        assert!(seen.len() > 100, "词典太小，像是路径错了：{} 条", seen.len());
    }

    #[test]
    fn tr_falls_back_to_chinese_when_missing() {
        assert_eq!(tr(Lang::Zh, "开始压缩"), "开始压缩");
        assert_eq!(tr(Lang::En, "开始压缩"), "Start compress");
        // 词典里没有的 key 英文下回退原文，不会是空串
        assert_eq!(tr(Lang::En, "这句没有翻译"), "这句没有翻译");
    }

    #[test]
    fn fill_replaces_placeholders_in_order() {
        assert_eq!(fill("已加入 {} 张，共 {}", &[&3, &"5 MB"]), "已加入 3 张，共 5 MB");
        assert_eq!(fill("no holes", &[&1]), "no holes");
        assert_eq!(fill("{} and {}", &[&"a"]), "a and {}");
        assert_eq!(
            tf("已加入 {} 张图片", &[&12]),
            fill(tr(lang(), "已加入 {} 张图片"), &[&12])
        );
    }

    #[test]
    fn lang_choice_round_trips() {
        for c in LangChoice::ALL {
            assert_eq!(LangChoice::of_key(c.key()), c);
        }
        assert_eq!(LangChoice::of_key("???"), LangChoice::System);
        assert_eq!(LangChoice::System.resolve(Lang::En), Lang::En);
        assert_eq!(LangChoice::Zh.resolve(Lang::En), Lang::Zh);
        assert_eq!(LangChoice::En.resolve(Lang::Zh), Lang::En);
        assert_eq!(LangChoice::ZhTw.resolve(Lang::En), Lang::ZhTw);
        assert_eq!(Lang::of_key("EN"), Some(Lang::En));
        assert_eq!(Lang::of_key("zh-TW"), Some(Lang::ZhTw));
        assert_eq!(LangChoice::of_key("zh-Hant"), LangChoice::ZhTw);
    }

    /// 繁中词典：key 与英文词典一一对应，占位符个数一致，且确实翻成了繁体
    #[test]
    fn hant_table_covers_every_key() {
        let en = en_table();
        let hant = hant_table();
        let mut missing: Vec<&str> = Vec::new();
        for zh in en.keys() {
            match hant.get(zh) {
                None => missing.push(zh),
                Some(tw) => {
                    assert_eq!(
                        zh.matches("{}").count(),
                        tw.matches("{}").count(),
                        "占位符数量不一致：{zh} => {tw}"
                    );
                    assert!(!tw.trim().is_empty(), "空译文：{zh}");
                }
            }
        }
        assert!(missing.is_empty(), "这些 key 缺繁中译文：{missing:?}");
        assert_eq!(hant.len(), en.len(), "繁中词典有多余或重复的 key");
        assert_eq!(tr(Lang::ZhTw, "开始压缩"), "開始壓縮");
        assert_eq!(tr(Lang::ZhTw, "没有这个词"), "没有这个词");
    }

    // ---- 源码扫描：UI 中文必须经过 t()/tf()，并且都在词典里 ----

    fn is_cjk(c: char) -> bool {
        ('\u{4e00}'..='\u{9fff}').contains(&c)
    }

    /// 去掉测试模块：`#[cfg(test)]` 后面紧跟 `mod ... {` 的位置截断
    fn without_tests(src: &str) -> &str {
        let mut from = 0usize;
        while let Some(at) = src[from..].find("#[cfg(test)]") {
            let abs = from + at;
            let rest = src[abs + "#[cfg(test)]".len()..].trim_start();
            if rest.starts_with("mod ") {
                return &src[..abs];
            }
            from = abs + 11;
        }
        src
    }

    /// 字面量前面（跳过空白）是不是 `t(` 或 `tf(`
    fn wrapped_in_t(chars: &[(usize, char)], lit_start: usize) -> bool {
        let mut i = lit_start;
        loop {
            if i == 0 {
                return false;
            }
            i -= 1;
            if !chars[i].1.is_whitespace() {
                break;
            }
        }
        if chars[i].1 != '(' {
            return false;
        }
        let mut end = i;
        while end > 0 && chars[end - 1].1.is_whitespace() {
            end -= 1;
        }
        let mut k = end;
        while k > 0 && (chars[k - 1].1.is_alphanumeric() || chars[k - 1].1 == '_') {
            k -= 1;
        }
        let ident: String = chars[k..end].iter().map(|(_, c)| *c).collect();
        ident == "t" || ident == "tf"
    }

    /// 极简 Rust 词法扫描：跳过注释 / 字符字面量 / 原始字符串，返回 (行号, 内容, 是否被 t/tf 包裹)
    fn scan_literals(src: &str) -> Vec<(usize, String, bool)> {
        let chars: Vec<(usize, char)> = src.char_indices().collect();
        let n = chars.len();
        let mut out = Vec::new();
        let mut i = 0usize;
        let mut line = 1usize;
        while i < n {
            let c = chars[i].1;
            if c == '\n' {
                line += 1;
                i += 1;
                continue;
            }
            if c == '/' && i + 1 < n && chars[i + 1].1 == '/' {
                while i < n && chars[i].1 != '\n' {
                    i += 1;
                }
                continue;
            }
            if c == '/' && i + 1 < n && chars[i + 1].1 == '*' {
                let mut depth = 1;
                i += 2;
                while i < n && depth > 0 {
                    if chars[i].1 == '/' && i + 1 < n && chars[i + 1].1 == '*' {
                        depth += 1;
                        i += 2;
                    } else if chars[i].1 == '*' && i + 1 < n && chars[i + 1].1 == '/' {
                        depth -= 1;
                        i += 2;
                    } else {
                        if chars[i].1 == '\n' {
                            line += 1;
                        }
                        i += 1;
                    }
                }
                continue;
            }
            // 原始字符串 r"..." / r#"..."#
            if c == 'r' && i + 1 < n && (chars[i + 1].1 == '#' || chars[i + 1].1 == '"') {
                let mut j = i + 1;
                let mut hashes = 0usize;
                while j < n && chars[j].1 == '#' {
                    hashes += 1;
                    j += 1;
                }
                if j < n && chars[j].1 == '"' {
                    let start_line = line;
                    let wrapped = wrapped_in_t(&chars, i);
                    j += 1;
                    let mut body = String::new();
                    while j < n {
                        if chars[j].1 == '"' {
                            let mut ok = true;
                            for k in 0..hashes {
                                if j + 1 + k >= n || chars[j + 1 + k].1 != '#' {
                                    ok = false;
                                    break;
                                }
                            }
                            if ok {
                                j += 1 + hashes;
                                break;
                            }
                        }
                        if chars[j].1 == '\n' {
                            line += 1;
                        }
                        body.push(chars[j].1);
                        j += 1;
                    }
                    out.push((start_line, body, wrapped));
                    i = j;
                    continue;
                }
            }
            if c == '\'' {
                // 字符字面量（'"'、'\n'）或生命周期
                if i + 2 < n && chars[i + 2].1 == '\'' {
                    i += 3;
                    continue;
                }
                if i + 3 < n && chars[i + 1].1 == '\\' && chars[i + 3].1 == '\'' {
                    i += 4;
                    continue;
                }
                i += 1;
                continue;
            }
            if c == '"' || (c == 'b' && i + 1 < n && chars[i + 1].1 == '"') {
                let start_line = line;
                let wrapped = wrapped_in_t(&chars, i);
                let mut j = if c == 'b' { i + 2 } else { i + 1 };
                let mut body = String::new();
                while j < n && chars[j].1 != '"' {
                    if chars[j].1 == '\\' && j + 1 < n {
                        let esc = chars[j + 1].1;
                        match esc {
                            'n' => body.push('\n'),
                            't' => body.push('\t'),
                            'r' => body.push('\r'),
                            other => body.push(other),
                        }
                        if esc == '\n' {
                            line += 1;
                        }
                        j += 2;
                        continue;
                    }
                    if chars[j].1 == '\n' {
                        line += 1;
                    }
                    body.push(chars[j].1);
                    j += 1;
                }
                j += 1;
                out.push((start_line, body, wrapped));
                i = j;
                continue;
            }
            i += 1;
        }
        out
    }

    #[test]
    fn no_bare_cjk_literals_and_every_key_translated() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut bare: Vec<String> = Vec::new();
        let mut missing: Vec<String> = Vec::new();
        let table = en_table();
        for entry in std::fs::read_dir(&dir).expect("应能读取 src 目录") {
            let path = entry.unwrap().path();
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            if name == "i18n.rs" {
                continue;
            }
            let src = std::fs::read_to_string(&path).unwrap();
            let src = without_tests(&src);
            for (line, body, wrapped) in scan_literals(src) {
                if !body.chars().any(is_cjk) {
                    continue;
                }
                if wrapped {
                    if !table.contains_key(body.as_str()) {
                        missing.push(format!("{name}:{line}: {body}"));
                    }
                } else {
                    // 哨兵常量是写进配置文件的协议值，不参与翻译
                    if name == "model.rs" && body == "与原图同目录" {
                        continue;
                    }
                    bare.push(format!("{name}:{line}: {body}"));
                }
            }
        }
        assert!(bare.is_empty(), "这些中文没有经过 t()/tf()：\n{}", bare.join("\n"));
        assert!(missing.is_empty(), "这些 key 在 i18n_en.tsv 里没有译文：\n{}", missing.join("\n"));
    }
}
