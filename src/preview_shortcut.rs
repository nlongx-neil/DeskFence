//! 快捷方式快速预览：把 `.lnk` / `.url` 解析成目标、参数、起始位置与失效状态。
//!
//! 解析复用 `platform::shortcut`（与启动台同一套 `IShellLinkW` 逻辑），
//! 这里只负责把结果整理成面板可读的文本。

use std::path::Path;

use crate::platform::shortcut::{self, ShortcutInfo, ShortcutKind};
use crate::util;

/// 快捷方式预览的整理结果。
pub struct ShortcutPreview {
    /// 可复制的正文；解析失败时为 `None`。
    pub text: Option<String>,
    /// 失败原因（只在失败时出现，避免正文和底部重复同一句）。
    pub note: Option<String>,
    /// 元数据行里显示的格式：LNK / URL。
    pub encoding: &'static str,
    /// 快捷方式链接的文件系统目标（供「打开文件所在位置」直接定位）。
    pub target: Option<std::path::PathBuf>,
}

pub fn build(path: &Path) -> ShortcutPreview {
    let Some(info) = shortcut::resolve(path) else {
        return ShortcutPreview {
            text: None,
            note: Some(
                crate::i18n::tr("无法读取快捷方式：Shell 链接解析失败（文件可能损坏或被占用）")
                    .into(),
            ),
            encoding: info_label(path),
            target: None,
        };
    };
    if let Some(err) = info.error {
        return ShortcutPreview {
            text: None,
            note: Some(err),
            encoding: info.kind.label(),
            target: info.target.clone(),
        };
    }
    ShortcutPreview {
        text: Some(render(&info)),
        note: None,
        encoding: info.kind.label(),
        target: info.target.clone(),
    }
}

fn render(info: &ShortcutInfo) -> String {
    let mut lines: Vec<String> = Vec::new();
    // 图标与目标完全相同时不重复展示（Shell 默认就是取目标图标）。
    let icon = info.icon.as_ref().filter(|(icon_path, index)| {
        !(*index == 0 && info.target.as_deref() == Some(icon_path.as_path()))
    });
    match info.kind {
        ShortcutKind::Lnk => {
            match &info.target {
                Some(target) => {
                    lines.push(crate::i18n::trf("目标：{}", &[&target.display()]));
                    lines.push(crate::i18n::trf("状态：{}", &[&target_state(target)]));
                }
                None => lines.push(
                    crate::i18n::tr("目标：没有文件系统目标（指向 UWP / Shell 命名空间项）")
                        .to_string(),
                ),
            }
            if !info.args.trim().is_empty() {
                lines.push(crate::i18n::trf("参数：{}", &[&info.args]));
            }
            if let Some(dir) = &info.work_dir {
                lines.push(crate::i18n::trf("起始位置：{}", &[&dir.display()]));
            }
            if !info.description.trim().is_empty() {
                lines.push(crate::i18n::trf("备注：{}", &[&info.description]));
            }
            if let Some((icon, index)) = icon {
                lines.push(crate::i18n::trf(
                    "图标：{} (索引 {})",
                    &[&icon.display(), &index],
                ));
            }
        }
        ShortcutKind::Url => {
            if let Some(url) = &info.url {
                lines.push(crate::i18n::trf("网址：{}", &[&url]));
            }
            if let Some((icon, index)) = icon {
                lines.push(crate::i18n::trf(
                    "图标：{} (索引 {})",
                    &[&icon.display(), &index],
                ));
            }
        }
    }
    lines.join("\n")
}

fn info_label(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    if ext.eq_ignore_ascii_case("url") {
        "URL"
    } else {
        "LNK"
    }
}

fn target_state(target: &Path) -> String {
    match std::fs::metadata(target) {
        Ok(meta) => {
            if meta.is_dir() {
                crate::i18n::tr("目标存在（目录）").to_string()
            } else {
                crate::i18n::trf("目标存在（文件，{}）", &[&util::format_size(meta.len())])
            }
        }
        Err(_) => crate::i18n::tr("目标不存在（快捷方式已失效）").to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn missing_target_is_explicit() {
        let info = ShortcutInfo {
            kind: ShortcutKind::Lnk,
            target: Some(PathBuf::from("Z:\\definitely\\missing\\app.exe")),
            args: "--flag".into(),
            work_dir: Some(PathBuf::from("C:\\Windows")),
            ..ShortcutInfo::default()
        };
        let text = render(&info);
        assert!(text.contains("目标：Z:\\definitely\\missing\\app.exe"));
        assert!(text.contains("目标不存在（快捷方式已失效）"));
        assert!(text.contains("参数：--flag"));
        assert!(text.contains("起始位置：C:\\Windows"));
    }

    #[test]
    fn url_renders_url_only() {
        let info = ShortcutInfo {
            kind: ShortcutKind::Url,
            url: Some("https://example.com/a".into()),
            ..ShortcutInfo::default()
        };
        assert_eq!(render(&info), "网址：https://example.com/a");
    }
}
