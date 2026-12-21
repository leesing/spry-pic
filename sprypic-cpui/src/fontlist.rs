//! 系统字体清单：扫描字体文件、解析 `name` / `OS/2` 表，得到「族名 → 文件 + 面序号」。
//!
//! 为什么不用 DirectWrite 的字体集合来枚举：那个集合能给出族名，但要拿到**文件路径**
//! 还得走 `GetReferenceKey` + `IDWriteLocalFontFileLoader`，中间有一块要手工
//! `CoTaskMemFree` 的内存，写错就是崩溃。这里改成自己读文件头：
//!
//! - 只 seek 读 `name` 和 `OS/2` 两张表，不整文件读入（字体目录几百 MB，全读要好几秒）
//! - `.ttc`（字体集）按里面的面逐个处理，面序号正好是 egui `FontData.index`
//!   和 DirectWrite `CreateFontFace(face_index)` 要的那个值
//! - 族名优先取 Windows 平台英文（0x409）；顺带记一份本地化名字，
//!   以后要按中文名显示时能用上
//!
//! 解析全程做边界检查：字体文件是用户机器上的数据，格式不对就当没有，绝不 panic。

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// 字体文件里的一个「面」。
#[derive(Clone, Debug)]
pub struct FaceInfo {
    /// 英文族名（`name` 表 nameID 1 / 16，Windows 平台 0x409）
    pub family: String,
    /// 中文等本地化族名（有就填）
    pub family_local: Option<String>,
    pub path: PathBuf,
    /// 在字体集文件里的序号（普通 ttf 恒为 0）
    pub index: u32,
    /// `OS/2.usWeightClass`，400 = Regular，700 = Bold
    pub weight: u16,
}

/// 系统字体清单（进程内缓存一次）。
///
/// 扫描一次大约几十毫秒（几百个字体文件，每个只 seek 读两张表）。
/// 用户在运行中装了新字体不会自动出现——重启后才会。
pub fn system() -> &'static Vec<FaceInfo> {
    static LIST: std::sync::OnceLock<Vec<FaceInfo>> = std::sync::OnceLock::new();
    LIST.get_or_init(scan_system)
}

/// 扫描系统字体目录。结果按「族名 + 字重」排序，重复的只留第一个。
pub fn scan_system() -> Vec<FaceInfo> {
    let mut dirs: Vec<PathBuf> = vec![PathBuf::from(r"C:\Windows\Fonts")];
    if let Some(base) = std::env::var_os("LOCALAPPDATA") {
        dirs.push(PathBuf::from(base).join(r"Microsoft\Windows\Fonts"));
    }
    scan_dirs(&dirs)
}

fn scan_dirs(dirs: &[PathBuf]) -> Vec<FaceInfo> {
    let mut out: Vec<FaceInfo> = Vec::new();
    for dir in dirs {
        let Ok(rd) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            let ext = path
                .extension()
                .map(|e| e.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            if !matches!(ext.as_str(), "ttf" | "ttc" | "otf") {
                continue;
            }
            for mut face in faces_in_file(&path) {
                face.path = path.clone();
                out.push(face);
            }
        }
    }
    // 同名字体装了两份（系统 + 用户目录）时留第一份
    let mut seen = std::collections::HashSet::new();
    out.retain(|f| seen.insert((f.family.clone(), f.weight)));
    out.sort_by(|a, b| {
        a.family
            .to_lowercase()
            .cmp(&b.family.to_lowercase())
            .then(a.weight.cmp(&b.weight))
    });
    out
}

/// 供应商们会把同一族拆成好几个 face；这里按族归并，取常规 + 粗体
pub fn resolve(list: &[FaceInfo], family: &str) -> Option<(FaceInfo, Option<FaceInfo>)> {
    let mut same: Vec<&FaceInfo> = list
        .iter()
        .filter(|f| f.family.eq_ignore_ascii_case(family))
        .collect();
    if same.is_empty() {
        // 英文名对不上再试本地化名（用户可能在列表里看到的是中文名）
        same = list
            .iter()
            .filter(|f| f.family_local.as_deref() == Some(family))
            .collect();
    }
    if same.is_empty() {
        return None;
    }
    let pick = |target: u16| -> Option<FaceInfo> {
        same.iter()
            .min_by_key(|f| (f.weight as i32 - target as i32).abs())
            .map(|f| (*f).clone())
    };
    let regular = pick(400)?;
    let bold = pick(700).filter(|b| b.weight != regular.weight || b.index != regular.index);
    Some((regular, bold))
}

/// 把面列表归并成族名列表（显示用）
pub fn family_names(list: &[FaceInfo]) -> Vec<String> {
    let mut map: BTreeMap<String, String> = BTreeMap::new();
    for f in list {
        map.entry(f.family.to_lowercase())
            .or_insert_with(|| f.family.clone());
    }
    map.into_values().collect()
}

// ---------------------------------------------------------------- 解析

fn faces_in_file(path: &Path) -> Vec<FaceInfo> {
    let Ok(mut f) = File::open(path) else {
        return Vec::new();
    };
    let mut head = [0u8; 12];
    if f.read_exact(&mut head).is_err() {
        return Vec::new();
    }

    // 字体集：'ttcf' + 版本 + 面数 + 各面 offset
    let offsets: Vec<u32> = if &head[0..4] == b"ttcf" {
        let n = u32::from_be_bytes([head[8], head[9], head[10], head[11]]).min(64);
        let mut buf = vec![0u8; n as usize * 4];
        if f.read_exact(&mut buf).is_err() {
            return Vec::new();
        }
        (0..n as usize)
            .map(|i| u32::from_be_bytes([buf[i * 4], buf[i * 4 + 1], buf[i * 4 + 2], buf[i * 4 + 3]]))
            .collect()
    } else {
        vec![0]
    };

    let mut out = Vec::new();
    for (i, off) in offsets.iter().enumerate() {
        if let Some(face) = face_at(&mut f, *off, i as u32, path) {
            out.push(face);
        }
    }
    out
}

fn face_at(f: &mut File, offset: u32, index: u32, path: &Path) -> Option<FaceInfo> {
    if f.seek(SeekFrom::Start(offset as u64)).is_err() {
        return None;
    }
    let mut dir = [0u8; 12];
    f.read_exact(&mut dir).ok()?;
    let num_tables = u16::from_be_bytes([dir[4], dir[5]]) as usize;
    if num_tables == 0 || num_tables > 512 {
        return None;
    }

    let (mut name_off, mut name_len) = (0u32, 0u32);
    let (mut os2_off, mut os2_len) = (0u32, 0u32);
    let mut rec = [0u8; 16];
    for _ in 0..num_tables {
        f.read_exact(&mut rec).ok()?;
        let tag = &rec[0..4];
        let off = u32::from_be_bytes([rec[8], rec[9], rec[10], rec[11]]);
        let len = u32::from_be_bytes([rec[12], rec[13], rec[14], rec[15]]);
        match tag {
            b"name" => {
                name_off = off;
                name_len = len;
            }
            b"OS/2" => {
                os2_off = off;
                os2_len = len;
            }
            _ => {}
        }
    }

    // OS/2 的前 6 字节：version(2) + xAvgCharWidth(2) + usWeightClass(2)
    let weight = if os2_len >= 6 {
        f.seek(SeekFrom::Start(os2_off as u64)).ok()?;
        let mut b = [0u8; 6];
        f.read_exact(&mut b).ok()?;
        u16::from_be_bytes([b[4], b[5]])
    } else {
        400
    };

    if name_len == 0 || name_len > 1 << 20 {
        return None;
    }
    f.seek(SeekFrom::Start(name_off as u64)).ok()?;
    let mut table = vec![0u8; name_len as usize];
    f.read_exact(&mut table).ok()?;

    let (family, family_local) = parse_name_table(&table)?;
    Some(FaceInfo {
        family,
        family_local,
        path: path.to_path_buf(),
        index,
        weight,
    })
}

/// 从 `name` 表里取族名：英文一份，本地化（简中）一份
fn parse_name_table(t: &[u8]) -> Option<(String, Option<String>)> {
    if t.len() < 6 {
        return None;
    }
    let count = u16::from_be_bytes([t[2], t[3]]) as usize;
    let string_off = u16::from_be_bytes([t[4], t[5]]) as usize;
    if count > 1024 || 6 + count * 12 > t.len() {
        return None;
    }

    let mut english: Option<String> = None;
    let mut local: Option<String> = None;
    let mut any: Option<String> = None;

    for i in 0..count {
        let r = 6 + i * 12;
        let platform = u16::from_be_bytes([t[r], t[r + 1]]);
        let encoding = u16::from_be_bytes([t[r + 2], t[r + 3]]);
        let language = u16::from_be_bytes([t[r + 4], t[r + 5]]);
        let name_id = u16::from_be_bytes([t[r + 6], t[r + 7]]);
        let len = u16::from_be_bytes([t[r + 8], t[r + 9]]) as usize;
        let off = u16::from_be_bytes([t[r + 10], t[r + 11]]) as usize;

        // 族名用 nameID 1；有 typographic family（16）的话更准，优先它
        if name_id != 1 && name_id != 16 {
            continue;
        }
        let start = string_off.checked_add(off)?;
        let end = start.checked_add(len)?;
        if end > t.len() {
            continue;
        }
        let raw = &t[start..end];

        let text = match (platform, encoding) {
            // Windows：UCS-2/UTF-16BE
            (3, _) => decode_utf16_be(raw),
            // Mac：基本是 MacRoman，ASCII 部分是兼容的
            (1, _) => Some(raw.iter().map(|&b| b as char).collect()),
            _ => None,
        };
        let Some(text) = text.filter(|s| !s.trim().is_empty()) else {
            continue;
        };

        if platform == 3 && language == 0x0409 {
            if name_id == 16 || english.is_none() {
                english = Some(text.clone());
            }
        } else if platform == 3 && language == 0x0804 {
            if name_id == 16 || local.is_none() {
                local = Some(text.clone());
            }
        }
        if any.is_none() {
            any = Some(text);
        }
    }

    let family = english.or(any)?;
    let local = local.filter(|l| l != &family);
    Some((family, local))
}

fn decode_utf16_be(raw: &[u8]) -> Option<String> {
    if raw.len() % 2 != 0 || raw.is_empty() {
        return None;
    }
    let units: Vec<u16> = raw
        .chunks_exact(2)
        .map(|c| u16::from_be_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16(&units).ok()
}
