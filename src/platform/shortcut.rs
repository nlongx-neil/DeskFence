//! 快捷方式解析：`.lnk` 走 Windows Shell 的 `IShellLinkW`（展开环境变量），
//! `.url` 是 INI 文本。启动台扫描与快速预览共用同一份实现，避免两套解析行为分叉。

use std::path::{Path, PathBuf};

use windows::core::{Interface, PCWSTR};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED, STGM_READ,
};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

/// 快捷方式类型。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShortcutKind {
    #[default]
    Lnk,
    Url,
}

impl ShortcutKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Lnk => "LNK",
            Self::Url => "URL",
        }
    }
}

/// 一份快捷方式的解析结果。
#[derive(Clone, Debug, Default)]
pub struct ShortcutInfo {
    pub kind: ShortcutKind,
    /// `.lnk` 的文件系统目标；UWP / Shell 项或解析失败时为 `None`。
    pub target: Option<PathBuf>,
    pub args: String,
    pub work_dir: Option<PathBuf>,
    pub description: String,
    /// `.lnk` 的图标覆盖，或 `.url` 的 IconFile/IconIndex。
    pub icon: Option<(PathBuf, i32)>,
    /// `.url` 的网址。
    pub url: Option<String>,
    /// 非空表示解析失败的原因（调用方据此给出可读提示）。
    pub error: Option<String>,
}

/// 扫描线程的 COM 套间：解析 `.lnk` 需要 `IShellLinkW`。
pub(crate) struct ComGuard(bool);

impl ComGuard {
    pub(crate) fn new() -> Self {
        // RPC_E_CHANGED_MODE（线程已按其它套间初始化）不影响 CoCreateInstance，只是不需要反初始化。
        Self(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok())
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// 解析一个快捷方式；返回 `None` 只表示 `.lnk` 无法通过 Shell 打开（文件损坏/权限不足）。
pub fn resolve(path: &Path) -> Option<ShortcutInfo> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("url") => Some(url_info(path)),
        Some("lnk") => read_lnk(path),
        _ => read_lnk(path),
    }
}

fn read_lnk(path: &Path) -> Option<ShortcutInfo> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let _com = ComGuard::new();
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = link.cast().ok()?;
        persist.Load(PCWSTR(wide.as_ptr()), STGM_READ).ok()?;

        let mut buf = [0u16; 1024];
        // dwFlags = 0：展开环境变量（SLGP_RAWPATH 会返回 `%ProgramFiles%` 原样路径，
        // 导致大量正常快捷方式被误判为「目标不存在」）。
        let target = if link.GetPath(&mut buf, std::ptr::null_mut(), 0).is_ok() {
            let text = wide_string(&buf);
            (!text.is_empty()).then(|| PathBuf::from(text))
        } else {
            None
        };
        let mut args_buf = [0u16; 2048];
        let args = if link.GetArguments(&mut args_buf).is_ok() {
            wide_string(&args_buf)
        } else {
            String::new()
        };
        let mut work_buf = [0u16; 1024];
        let work_dir = if link.GetWorkingDirectory(&mut work_buf).is_ok() {
            let text = wide_string(&work_buf);
            (!text.is_empty()).then(|| PathBuf::from(text))
        } else {
            None
        };
        let mut desc_buf = [0u16; 1024];
        let description = if link.GetDescription(&mut desc_buf).is_ok() {
            wide_string(&desc_buf)
        } else {
            String::new()
        };
        let mut icon_buf = [0u16; 1024];
        let mut icon_index = 0i32;
        let icon = if link.GetIconLocation(&mut icon_buf, &mut icon_index).is_ok() {
            let text = wide_string(&icon_buf);
            (!text.is_empty()).then(|| (PathBuf::from(text), icon_index))
        } else {
            None
        };
        Some(ShortcutInfo {
            kind: ShortcutKind::Lnk,
            target,
            args,
            work_dir,
            description,
            icon,
            url: None,
            error: None,
        })
    }
}

fn wide_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

fn url_info(path: &Path) -> ShortcutInfo {
    let mut info = ShortcutInfo {
        kind: ShortcutKind::Url,
        ..ShortcutInfo::default()
    };
    let Some(text) = read_url_text(path) else {
        info.error = Some(crate::i18n::trf(
            "无法读取网址快捷方式：{}",
            &[&path.display()],
        ));
        return info;
    };
    let mut icon_file: Option<PathBuf> = None;
    let mut icon_index = 0i32;
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        if key.eq_ignore_ascii_case("URL") {
            if info.url.is_none() && !value.is_empty() {
                info.url = Some(value.to_string());
            }
        } else if key.eq_ignore_ascii_case("IconFile") {
            if !value.is_empty() {
                icon_file = Some(PathBuf::from(value));
            }
        } else if key.eq_ignore_ascii_case("IconIndex") {
            icon_index = value.parse().unwrap_or(0);
        }
    }
    if info.url.is_none() {
        info.error = Some(crate::i18n::tr("网址快捷方式里没有 URL 字段").into());
    }
    info.icon = icon_file.map(|file| (file, icon_index));
    info
}

/// 读取 `.url` 文本（兼容 UTF-16 BOM 与 UTF-8/ANSI）。
pub fn read_url_text(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        Some(String::from_utf16_lossy(&units))
    } else {
        Some(
            String::from_utf8_lossy(bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes))
                .into_owned(),
        )
    }
}

/// 读取 `.url` 里的 `URL=` 字段。
pub fn url_of(path: &Path) -> Option<String> {
    read_url_text(path)?
        .lines()
        .find_map(|line| {
            let (key, value) = line.split_once('=')?;
            key.trim()
                .eq_ignore_ascii_case("URL")
                .then(|| value.trim().to_string())
        })
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("deskneat-shortcut-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).ok();
        dir.join(name)
    }

    #[test]
    fn parses_utf8_url_shortcut() {
        let path = temp_path("web.url");
        std::fs::write(
            &path,
            "[InternetShortcut]\r\nURL=https://example.com/a?b=1\r\nIconFile=C:\\icons\\a.ico\r\nIconIndex=3\r\n",
        )
        .unwrap();
        let info = resolve(&path).unwrap();
        assert_eq!(info.kind, ShortcutKind::Url);
        assert_eq!(info.url.as_deref(), Some("https://example.com/a?b=1"));
        assert_eq!(info.icon, Some((PathBuf::from("C:\\icons\\a.ico"), 3)));
        assert!(info.error.is_none());
        assert_eq!(url_of(&path).as_deref(), Some("https://example.com/a?b=1"));
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn resolves_created_lnk() {
        let path = temp_path("created.lnk");
        let target = temp_path("lnk-target.txt");
        std::fs::write(&target, b"x").unwrap();
        {
            let _com = ComGuard::new();
            let target_w = wide(&target.to_string_lossy());
            let args_w = wide("--flag");
            let desc_w = wide("测试备注");
            let work_w = wide("C:\\Windows");
            let save_w = wide(&path.to_string_lossy());
            unsafe {
                let link: IShellLinkW =
                    CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
                link.SetPath(PCWSTR(target_w.as_ptr())).unwrap();
                link.SetArguments(PCWSTR(args_w.as_ptr())).unwrap();
                link.SetDescription(PCWSTR(desc_w.as_ptr())).unwrap();
                link.SetWorkingDirectory(PCWSTR(work_w.as_ptr())).unwrap();
                let persist: IPersistFile = link.cast().unwrap();
                persist.Save(PCWSTR(save_w.as_ptr()), true).unwrap();
            }
        }
        let info = resolve(&path).unwrap();
        assert_eq!(info.kind, ShortcutKind::Lnk);
        assert_eq!(info.target.as_deref(), Some(target.as_path()));
        assert_eq!(info.args, "--flag");
        assert_eq!(info.description, "测试备注");
        assert_eq!(info.work_dir.as_deref(), Some(Path::new("C:\\Windows")));
        assert!(info.error.is_none());
        std::fs::remove_file(path).ok();
        std::fs::remove_file(target).ok();
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    #[test]
    fn parses_utf16_url_shortcut_and_reports_missing_url() {
        let path = temp_path("utf16.url");
        let mut bytes = vec![0xFF, 0xFE];
        for unit in "URL=https://例子.测试/".encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        std::fs::write(&path, &bytes).unwrap();
        let info = resolve(&path).unwrap();
        assert_eq!(info.url.as_deref(), Some("https://例子.测试/"));

        let broken = temp_path("broken.url");
        std::fs::write(&broken, "[InternetShortcut]\r\nIconFile=x.ico\r\n").unwrap();
        let info = resolve(&broken).unwrap();
        assert!(info.error.as_deref().unwrap_or("").contains("URL"));
        std::fs::remove_file(path).ok();
        std::fs::remove_file(broken).ok();
    }
}
