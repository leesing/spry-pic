//! 构建脚本：把应用图标编进 exe 的 PE 资源。
//!
//! 不引入额外的 crate：直接找本机的 `rc.exe`（Windows SDK 自带）编译一个 .rc，
//! 再把它作为链接输入交给 MSVC 的 linker。
//!
//! 为什么必须走资源：`eframe` 的 `with_icon()` 只设置**窗口图标**（任务栏、Alt-Tab
//! 从窗口取），而资源管理器里那个图标读的是 exe 的 `RT_GROUP_ICON` 资源。
//! 两者是两套东西，所以之前任务栏正常、文件上却是默认图标。
//!
//! 找不到 rc.exe 时只打印一条警告、跳过——不能因为图标让整个构建失败。

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=build.rs");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let Some(rc) = find_rc() else {
        println!("cargo:warning=没找到 rc.exe（Windows SDK），跳过 exe 图标资源");
        return;
    };

    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let ico = match std::fs::canonicalize("assets/icon.ico") {
        Ok(p) => p,
        Err(_) => {
            println!("cargo:warning=assets/icon.ico 不存在，跳过 exe 图标资源");
            return;
        }
    };

    // rc 里的路径用正斜杠：反斜杠在字符串里容易被当成转义
    let ico_path = ico.display().to_string().replace('\\', "/");
    let rc_src = out.join("sprypic-cpui.rc");

    // 版本资源：文件属性里能看到版本号，安装器也读这个
    let ver = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| String::from("0.0.0"));
    let nums: Vec<u32> = ver
        .split('.')
        .map(|x| x.parse::<u32>().unwrap_or(0))
        .collect();
    let (a, b, c) = (
        nums.first().copied().unwrap_or(0),
        nums.get(1).copied().unwrap_or(0),
        nums.get(2).copied().unwrap_or(0),
    );
    let rc_body = format!(
        "IDI_ICON1 ICON \"{ico_path}\"\n\
         1 VERSIONINFO\n\
         FILEVERSION {a},{b},{c},0\n\
         PRODUCTVERSION {a},{b},{c},0\n\
         FILEFLAGSMASK 0x3fL\n\
         FILEFLAGS 0x0L\n\
         FILEOS 0x40004L\n\
         FILETYPE 0x1L\n\
         FILESUBTYPE 0x0L\n\
         BEGIN\n\
         BLOCK \"StringFileInfo\"\n\
         BEGIN\n\
         BLOCK \"080404B0\"\n\
         BEGIN\n\
         VALUE \"FileVersion\", \"{ver}\"\n\
         VALUE \"ProductVersion\", \"{ver}\"\n\
         VALUE \"ProductName\", \"SpryPic\"\n\
         VALUE \"FileDescription\", \"SpryPic 轻捷\"\n\
         END\n\
         END\n\
         BLOCK \"VarFileInfo\"\n\
         BEGIN\n\
         VALUE \"Translation\", 0x804, 1200\n\
         END\n\
         END\n"
    );
    // rc.exe 对 "#pragma code_page" 的支持不稳，改用 UTF-16LE + BOM 的脚本，
    // 这样中文 FileDescription 一定不会按系统 ANSI 代码页被误解码
    let mut bytes: Vec<u8> = vec![0xFF, 0xFE];
    for u in rc_body.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    if std::fs::write(&rc_src, bytes).is_err() {
        return;
    }

    let res = out.join("sprypic-cpui.res");
    let status = Command::new(&rc)
        .arg("/nologo")
        .arg(format!("/fo{}", res.display()))
        .arg(&rc_src)
        .status();

    match status {
        Ok(s) if s.success() && res.exists() => {
            println!("cargo:rustc-link-arg={}", res.display());
        }
        _ => println!("cargo:warning=rc.exe 编译图标失败，exe 将使用默认图标"),
    }
}

/// 找 rc.exe：先看环境变量，再按 SDK 版本目录倒序找 x64 的那份
fn find_rc() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("WindowsSdkDir") {
        let base = Path::new(&dir).join("bin");
        if let Some(p) = scan_sdk(&base) {
            return Some(p);
        }
    }
    for base in [
        r"C:\Program Files (x86)\Windows Kits\10\bin",
        r"C:\Program Files\Windows Kits\10\bin",
    ] {
        if let Some(p) = scan_sdk(Path::new(base)) {
            return Some(p);
        }
    }
    None
}

fn scan_sdk(base: &Path) -> Option<PathBuf> {
    let mut versions: Vec<PathBuf> = std::fs::read_dir(base)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    versions.sort();
    // 版本目录名（10.0.26100.0）按字典序倒序 ≈ 从新到旧
    for v in versions.iter().rev() {
        for arch in ["x64", "x86", "arm64"] {
            let p = v.join(arch).join("rc.exe");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}
