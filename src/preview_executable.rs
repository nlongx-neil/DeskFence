//! 可执行文件（PE）快速预览：抽取版本资源与架构，按快捷方式预览的口径输出
//! 结构化信息，避免把二进制原始字节当成文本解码成乱码。
//!
//! 不加载、不执行目标文件：只读 PE 头里的机器类型，以及 `version.dll` 的版本资源。

use std::ffi::c_void;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};

/// 可执行文件预览的整理结果（字段语义与 `preview_shortcut` 保持一致）。
pub struct ExecutablePreview {
    /// 可复制的正文；没有任何可读字段时为 `None`。
    pub text: Option<String>,
    /// 底部提示（只在有信息量时出现）。
    pub note: Option<String>,
    /// 元数据行显示的格式：EXE / DLL / SYS 等。
    pub encoding: String,
}

/// 版本资源里会用到的字符串字段。
#[derive(Default)]
struct VersionInfo {
    description: String,
    product_name: String,
    company: String,
    file_version: String,
    product_version: String,
    copyright: String,
}

pub fn build(path: &Path) -> ExecutablePreview {
    let encoding = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_uppercase())
        .unwrap_or_else(|| "EXE".into());
    let arch = pe_arch(path);
    let version = version_strings(path);

    let mut lines: Vec<String> = Vec::new();
    if let Some(info) = &version {
        push_field(&mut lines, crate::i18n::tr("文件说明"), &info.description);
        push_field(&mut lines, crate::i18n::tr("产品名称"), &info.product_name);
        push_field(&mut lines, crate::i18n::tr("公司"), &info.company);
        push_field(&mut lines, crate::i18n::tr("文件版本"), &info.file_version);
        // 产品版本与文件版本不同才单列，避免同一串数字重复两行。
        if info.product_version != info.file_version {
            push_field(
                &mut lines,
                crate::i18n::tr("产品版本"),
                &info.product_version,
            );
        }
        push_field(&mut lines, crate::i18n::tr("版权"), &info.copyright);
    }
    if let Some(arch) = arch {
        lines.push(crate::i18n::trf("架构：{}", &[&arch]));
    }
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        lines.push(crate::i18n::trf("位置：{}", &[&dir.display()]));
    }

    let note = match (&version, arch) {
        (Some(_), _) => None,
        (None, Some(_)) => Some(crate::i18n::tr("该文件没有版本信息").to_string()),
        (None, None) => Some(crate::i18n::tr("没有可识别的 PE 头与版本信息").to_string()),
    };
    ExecutablePreview {
        text: (!lines.is_empty()).then(|| lines.join("\n")),
        note,
        encoding,
    }
}

fn push_field(lines: &mut Vec<String>, label: &str, value: &str) {
    let value = value.trim();
    if !value.is_empty() {
        lines.push(crate::i18n::trf("{}：{}", &[&label, &value]));
    }
}

/// 从 PE 头读机器类型；不是 PE（例如被改名的普通文件）时返回 `None`。
fn pe_arch(path: &Path) -> Option<&'static str> {
    let mut f = File::open(path).ok()?;
    let mut dos = [0u8; 64];
    f.read_exact(&mut dos).ok()?;
    if &dos[0..2] != b"MZ" {
        return None;
    }
    let e_lfanew = u32::from_le_bytes(dos[0x3C..0x40].try_into().ok()?) as u64;
    f.seek(SeekFrom::Start(e_lfanew)).ok()?;
    let mut head = [0u8; 6];
    f.read_exact(&mut head).ok()?;
    if &head[0..4] != b"PE\0\0" {
        return None;
    }
    let machine = u16::from_le_bytes([head[4], head[5]]);
    Some(match machine {
        0x014C => "PE32 x86",
        0x8664 => "PE32+ x64",
        0x01C0 => "PE32 ARM",
        0x01C4 => "PE32 ARMv7",
        0x0200 => "PE32+ IA64",
        0xAA64 => "PE32+ ARM64",
        _ => "PE",
    })
}

/// 读取版本资源里的字符串；没有版本资源时返回 `None`。
fn version_strings(path: &Path) -> Option<VersionInfo> {
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: wide 以 NUL 结尾且在调用期间有效；句柄参数可省略。
    let size = unsafe { GetFileVersionInfoSizeW(PCWSTR(wide.as_ptr()), None) };
    if size == 0 {
        return None;
    }
    let mut block = vec![0u8; size as usize];
    // SAFETY: block 按 size 分配，正好容纳版本数据。
    unsafe {
        GetFileVersionInfoW(
            PCWSTR(wide.as_ptr()),
            None,
            size,
            block.as_mut_ptr() as *mut c_void,
        )
        .ok()?;
    }

    let mut pairs = translations(&block);
    if pairs.is_empty() {
        // 少数资源没有 VarFileInfo；退到常见的中英文代码页。
        pairs = vec![(0x0804, 0x04B0), (0x0409, 0x04B0)];
    }
    let mut info = VersionInfo {
        description: query_string_any(&block, &pairs, "FileDescription"),
        product_name: query_string_any(&block, &pairs, "ProductName"),
        company: query_string_any(&block, &pairs, "CompanyName"),
        file_version: query_string_any(&block, &pairs, "FileVersion"),
        product_version: query_string_any(&block, &pairs, "ProductVersion"),
        copyright: query_string_any(&block, &pairs, "LegalCopyright"),
    };
    if info.file_version.is_empty() {
        info.file_version = fixed_file_version(&block).unwrap_or_default();
    }
    let empty = info.description.is_empty()
        && info.product_name.is_empty()
        && info.company.is_empty()
        && info.file_version.is_empty()
        && info.product_version.is_empty()
        && info.copyright.is_empty();
    (!empty).then_some(info)
}

/// `\VarFileInfo\Translation` 里的 (语言, 代码页) 列表。
fn translations(block: &[u8]) -> Vec<(u16, u16)> {
    let Some(raw) = query(block, &wide_str("\\VarFileInfo\\Translation")) else {
        return Vec::new();
    };
    raw.as_chunks::<4>()
        .0
        .iter()
        .map(|c| {
            (
                u16::from_le_bytes([c[0], c[1]]),
                u16::from_le_bytes([c[2], c[3]]),
            )
        })
        .collect()
}

fn query_string_any(block: &[u8], pairs: &[(u16, u16)], key: &str) -> String {
    for (lang, codepage) in pairs {
        let sub = format!("\\StringFileInfo\\{lang:04x}{codepage:04x}\\{key}");
        if let Some(text) = query_string(block, &wide_str(&sub)) {
            return text;
        }
    }
    String::new()
}

/// 查询一个字符串值：`pulLen` 是 WCHAR 个数（不是字节数），按 u16 序列转成 Rust 字符串。
fn query_string(block: &[u8], sub: &[u16]) -> Option<String> {
    let (ptr, chars) = query_raw(block, sub)?;
    // SAFETY: 字符串值的长度单位是 WCHAR，按 2 倍字节数取。
    let raw = unsafe { std::slice::from_raw_parts(ptr, chars as usize * 2) };
    let units: Vec<u16> = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    let end = units.iter().position(|&c| c == 0).unwrap_or(units.len());
    let text = String::from_utf16_lossy(&units[..end]).trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// 根块里的 `VS_FIXEDFILEINFO`：字符串版本缺失时用它拼出四段式版本号。
fn fixed_file_version(block: &[u8]) -> Option<String> {
    let (ptr, len) = query_raw(block, &wide_str("\\"))?;
    // 根块的长度单位是字节。
    let raw = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
    if raw.len() < 16 {
        return None;
    }
    let ms = u32::from_le_bytes(raw[8..12].try_into().ok()?);
    let ls = u32::from_le_bytes(raw[12..16].try_into().ok()?);
    Some(format!(
        "{}.{}.{}.{}",
        ms >> 16,
        ms & 0xFFFF,
        ls >> 16,
        ls & 0xFFFF
    ))
}

/// `VerQueryValueW` 的最小封装：返回数据指针与 API 报告的长度（单位随查询内容而变）。
fn query_raw(block: &[u8], sub: &[u16]) -> Option<(*const u8, u32)> {
    let mut ptr: *mut c_void = std::ptr::null_mut();
    let mut len: u32 = 0;
    // SAFETY: block 来自 GetFileVersionInfoW 的缓冲区，sub 以 NUL 结尾。
    let ok = unsafe {
        VerQueryValueW(
            block.as_ptr() as *const c_void,
            PCWSTR(sub.as_ptr()),
            &mut ptr,
            &mut len,
        )
    };
    if !ok.as_bool() || ptr.is_null() || len == 0 {
        return None;
    }
    // SAFETY: 成功时 ptr 指向 block 内的数据，生命周期由调用方借用的 block 约束。
    Some((ptr as *const u8, len))
}

/// 按字节解释的查询（Translation / 根块）。
fn query<'a>(block: &'a [u8], sub: &[u16]) -> Option<&'a [u8]> {
    let (ptr, len) = query_raw(block, sub)?;
    // SAFETY: 这两类查询的 `pulLen` 就是字节数。
    Some(unsafe { std::slice::from_raw_parts(ptr, len as usize) })
}

fn wide_str(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::path::PathBuf;

    fn temp_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("deskneat-preview-exe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).ok();
        dir.join(name)
    }

    #[test]
    fn pe_arch_reads_machine_from_synthetic_pe() {
        let path = temp_path("synthetic.exe");
        let mut bytes = vec![0u8; 0x80];
        bytes[0] = b'M';
        bytes[1] = b'Z';
        bytes[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        bytes.extend_from_slice(b"PE\0\0");
        bytes.extend_from_slice(&0x8664u16.to_le_bytes());
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(pe_arch(&path), Some("PE32+ x64"));

        let plain = temp_path("plain.exe");
        std::fs::write(&plain, b"not a pe file at all").unwrap();
        assert_eq!(pe_arch(&plain), None);
        std::fs::remove_file(path).ok();
        std::fs::remove_file(plain).ok();
    }

    #[test]
    fn build_without_version_resource_still_lists_arch_and_location() {
        let path = temp_path("no-version.exe");
        let mut bytes = vec![0u8; 0x80];
        bytes[0] = b'M';
        bytes[1] = b'Z';
        bytes[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        bytes.extend_from_slice(b"PE\0\0");
        bytes.extend_from_slice(&0x014Cu16.to_le_bytes());
        {
            let mut f = File::create(&path).unwrap();
            f.write_all(&bytes).unwrap();
        }
        let preview = build(&path);
        let text = preview.text.unwrap_or_default();
        assert!(text.contains("架构：PE32 x86"), "实际: {text}");
        assert!(text.contains("位置："), "实际: {text}");
        assert_eq!(preview.encoding, "EXE");
        assert!(preview.note.as_deref().unwrap_or("").contains("版本信息"));
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn current_exe_is_recognized_as_pe() {
        let path = std::env::current_exe().unwrap();
        let preview = build(&path);
        let text = preview.text.unwrap_or_default();
        assert!(text.contains("架构："), "实际: {text}");
    }
}
